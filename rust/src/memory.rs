//! An in-memory gamehub: the server's room rules (src/server.ts) in one process, no network.
//! For tests and verify runs: a host and its guests in one program, same API as the real
//! server, every event delivered at the next `poll`. The test `tests/scenario.rs` runs the
//! same scenario against this relay and a real server, so the two stay alike.
//!
//! Left out: app keys, rate limits, the 60 s expiry of empty rooms (they stay until
//! [`MemoryRelay::expire_empty_rooms`]), payload size limits.

use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::Value;

use crate::client::{Client, Transport};
use crate::protocol::{Command, Event, Player, PlayerId, ReqId, RoomInfo};

const ROOM_ALPHABET: &[u8] = b"ABCDEFGHJKLMNPQRSTUVWXYZ23456789";
const NAME_MAX: usize = 32;
const ROOM_NAME_MAX: usize = 64;
const MAX_PLAYERS_PER_ROOM: u32 = 16;
const MAX_DELTAS: usize = 1000;
const MAX_DELTA_BYTES: usize = 4 << 20;

/// A shared in-memory relay. Clone it to hand it around; every clone is the same relay.
#[derive(Clone)]
pub struct MemoryRelay {
    inner: Arc<Mutex<Relay>>,
}

/// One client's end of a [`MemoryRelay`].
pub struct MemoryLink {
    relay: Arc<Mutex<Relay>>,
    id: PlayerId,
}

struct Conn {
    name: String,
    room: Option<String>,
    inbox: VecDeque<Event>,
    lobby: bool,
    /// Closed by its client: keeps its last events readable, takes no commands.
    closed: bool,
}

struct Room {
    info: RoomInfo,
    players: Vec<PlayerId>,
    seq: u64,
    snapshot: Value,
    snapshot_seq: u64,
    deltas: Vec<(u64, Value)>,
    delta_bytes: usize,
    history_broken: bool,
    snapshot_requested: bool,
}

struct Relay {
    next_player: PlayerId,
    next_room: u64,
    clock: u64,
    conns: BTreeMap<PlayerId, Conn>,
    rooms: BTreeMap<String, Room>,
    max_deltas: usize,
    max_delta_bytes: usize,
}

impl Default for MemoryRelay {
    fn default() -> Self {
        Self::new()
    }
}

impl MemoryRelay {
    /// A relay with the server's history limits (1000 deltas or 4 MiB, then a new snapshot).
    pub fn new() -> Self {
        Self::with_history_limit(MAX_DELTAS, MAX_DELTA_BYTES)
    }

    /// A relay that asks the host for a snapshot sooner (half of either limit), to test that path.
    pub fn with_history_limit(max_deltas: usize, max_delta_bytes: usize) -> Self {
        MemoryRelay {
            inner: Arc::new(Mutex::new(Relay {
                next_player: 1,
                next_room: 0,
                clock: 0,
                conns: BTreeMap::new(),
                rooms: BTreeMap::new(),
                max_deltas,
                max_delta_bytes,
            })),
        }
    }

    /// A new connection, welcomed at once (and again with its name, as the real server does
    /// after `hello`).
    pub fn connect(&self, name: Option<&str>) -> Client<MemoryLink> {
        let id = {
            let mut r = lock(&self.inner);
            let id = r.next_player;
            r.next_player += 1;
            let name0 = format!("player-{id}");
            r.conns.insert(
                id,
                Conn {
                    name: name0.clone(),
                    room: None,
                    inbox: VecDeque::new(),
                    lobby: false,
                    closed: false,
                },
            );
            r.push(
                id,
                Event::Welcome {
                    you: id,
                    name: name0,
                },
            );
            id
        };
        let mut client = Client::over(MemoryLink {
            relay: self.inner.clone(),
            id,
        });
        if let Some(name) = name {
            client.hello(name);
        }
        client
    }

    /// Drop rooms nobody is in (the real server does this 60 s after the last one left).
    pub fn expire_empty_rooms(&self) {
        lock(&self.inner).rooms.retain(|_, r| !r.players.is_empty());
    }

    /// The codes of the rooms that exist, public or not.
    pub fn room_codes(&self) -> Vec<String> {
        lock(&self.inner).rooms.keys().cloned().collect()
    }
}

fn lock(m: &Mutex<Relay>) -> MutexGuard<'_, Relay> {
    // A panic in one test client must not poison the others' view of the relay.
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl Transport for MemoryLink {
    fn send(&mut self, command: Command) {
        lock(&self.relay).handle(self.id, command);
    }

    fn poll(&mut self, wait: Option<Duration>) -> Vec<Event> {
        let events: Vec<Event> = match lock(&self.relay).conns.get_mut(&self.id) {
            Some(c) => c.inbox.drain(..).collect(),
            None => Vec::new(),
        };
        // Everything is delivered at once, so waiting only matters to a test that waits for
        // something that never comes: don't spin.
        if events.is_empty() {
            if let Some(wait) = wait {
                std::thread::sleep(wait.min(Duration::from_millis(1)));
            }
        }
        events
    }
}

impl Drop for MemoryLink {
    fn drop(&mut self) {
        let mut r = lock(&self.relay);
        if r.conns.contains_key(&self.id) {
            r.disconnect(self.id);
        }
    }
}

impl Relay {
    fn push(&mut self, to: PlayerId, e: Event) {
        if let Some(c) = self.conns.get_mut(&to) {
            c.inbox.push_back(e);
        }
    }

    fn broadcast(&mut self, room: &str, e: Event, except: Option<PlayerId>) {
        let ids = self
            .rooms
            .get(room)
            .map(|r| r.players.clone())
            .unwrap_or_default();
        for id in ids {
            if Some(id) != except {
                self.push(id, e.clone());
            }
        }
    }

    fn error(&mut self, to: PlayerId, code: &str, req: Option<ReqId>) {
        self.push(
            to,
            Event::Error {
                code: code.into(),
                req,
            },
        );
    }

    fn summary(&self, room: &str) -> Option<RoomInfo> {
        let r = self.rooms.get(room)?;
        let mut info = r.info.clone();
        info.players = r.players.len() as u32;
        Some(info)
    }

    fn list_rooms(&self) -> Vec<RoomInfo> {
        let mut rooms: Vec<RoomInfo> = self
            .rooms
            .iter()
            .filter(|(_, r)| r.info.public && !r.players.is_empty())
            .filter_map(|(id, _)| self.summary(id))
            .collect();
        rooms.sort_by_key(|r| std::cmp::Reverse(r.created_at));
        rooms
    }

    fn lobby_notify(&mut self) {
        let rooms = self.list_rooms();
        let watchers: Vec<PlayerId> = self
            .conns
            .iter()
            .filter(|(_, c)| c.lobby)
            .map(|(id, _)| *id)
            .collect();
        for id in watchers {
            // The server sends the one room that changed; a client always hears the whole list.
            self.push(id, Event::Lobby(rooms.clone()));
        }
    }

    fn new_room_code(&mut self) -> String {
        loop {
            // Deterministic: the n-th room gets the same code in every run.
            self.next_room += 1;
            let mut n = self.next_room.wrapping_mul(0x9E37_79B9_7F4A_7C15) >> 20;
            let mut code = String::new();
            for _ in 0..6 {
                code.push(ROOM_ALPHABET[(n % ROOM_ALPHABET.len() as u64) as usize] as char);
                n /= ROOM_ALPHABET.len() as u64;
            }
            if !self.rooms.contains_key(&code) {
                return code;
            }
        }
    }

    fn players_of(&self, room: &str) -> Vec<Player> {
        let ids = self
            .rooms
            .get(room)
            .map(|r| r.players.clone())
            .unwrap_or_default();
        ids.iter()
            .map(|id| Player {
                id: *id,
                name: self.conns[id].name.clone(),
            })
            .collect()
    }

    fn join_room(&mut self, p: PlayerId, code: &str, req: Option<ReqId>) {
        self.leave_room(p);
        let Some(r) = self.rooms.get_mut(code) else {
            return;
        };
        r.players.push(p);
        if !r.players.contains(&r.info.host) {
            r.info.host = p; // first player back into an emptied room hosts it
        }
        let host = r.info.host;
        let history_broken = r.history_broken;
        let mut replay = Vec::new();
        if !r.snapshot.is_null() {
            replay.push(Event::State {
                seq: r.snapshot_seq,
                data: r.snapshot.clone(),
            });
        }
        for (seq, data) in &r.deltas {
            replay.push(Event::Delta {
                seq: *seq,
                data: data.clone(),
            });
        }
        if history_broken {
            replay.push(Event::Incomplete);
        }
        self.conns.get_mut(&p).expect("connected").room = Some(code.to_string());
        let room = self.summary(code).expect("room exists");
        let players = self.players_of(code);
        self.push(
            p,
            Event::Joined {
                room,
                you: p,
                host,
                players,
                req,
            },
        );
        for e in replay {
            self.push(p, e);
        }
        let me = Player {
            id: p,
            name: self.conns[&p].name.clone(),
        };
        self.broadcast(code, Event::PlayerJoined(me), Some(p));
        if history_broken && host != p {
            self.push(host, Event::NeedSnapshot);
        }
        self.lobby_notify();
    }

    fn leave_room(&mut self, p: PlayerId) {
        let Some(code) = self.conns.get_mut(&p).and_then(|c| c.room.take()) else {
            return;
        };
        let Some(r) = self.rooms.get_mut(&code) else {
            return;
        };
        r.players.retain(|x| *x != p);
        let new_host = if !r.players.is_empty() && r.info.host == p {
            let h = *r.players.iter().min().expect("not empty");
            r.info.host = h;
            Some(h)
        } else {
            None
        };
        self.broadcast(&code, Event::PlayerLeft(p), None);
        if let Some(h) = new_host {
            self.broadcast(&code, Event::Host(h), None);
        }
        self.lobby_notify();
    }

    fn disconnect(&mut self, p: PlayerId) {
        self.leave_room(p);
        self.conns.remove(&p);
    }

    fn handle(&mut self, p: PlayerId, command: Command) {
        if self.conns.get(&p).is_none_or(|c| c.closed) {
            return;
        }
        let room = self.conns[&p].room.clone();
        match command {
            Command::Hello { name } => {
                let name = name.trim();
                if !name.is_empty() {
                    self.conns.get_mut(&p).expect("connected").name =
                        name.chars().take(NAME_MAX).collect();
                }
                let name = self.conns[&p].name.clone();
                self.push(p, Event::Welcome { you: p, name });
            }
            Command::Lobby { on } => {
                self.conns.get_mut(&p).expect("connected").lobby = on;
                if on {
                    let rooms = self.list_rooms();
                    self.push(p, Event::Lobby(rooms));
                }
            }
            Command::Create { room: spec, req } => {
                let code = self.new_room_code();
                self.clock += 1;
                let name = spec.name.trim();
                let max = spec
                    .max_players
                    .unwrap_or(MAX_PLAYERS_PER_ROOM)
                    .clamp(1, MAX_PLAYERS_PER_ROOM);
                let info = RoomInfo {
                    id: code.clone(),
                    name: if name.is_empty() {
                        "Room".into()
                    } else {
                        name.chars().take(ROOM_NAME_MAX).collect()
                    },
                    public: spec.public,
                    players: 0,
                    max_players: max,
                    meta: spec.meta,
                    host: p,
                    created_at: self.clock,
                };
                self.rooms.insert(
                    code.clone(),
                    Room {
                        info,
                        players: Vec::new(),
                        seq: 0,
                        snapshot: Value::Null,
                        snapshot_seq: 0,
                        deltas: Vec::new(),
                        delta_bytes: 0,
                        history_broken: false,
                        snapshot_requested: false,
                    },
                );
                self.join_room(p, &code, Some(req));
            }
            Command::Join { id, req } => {
                let code = id.trim().to_uppercase();
                let Some(r) = self.rooms.get(&code) else {
                    return self.error(p, "no_such_room", Some(req));
                };
                if r.players.contains(&p) {
                    return self.error(p, "already_in_room", Some(req));
                }
                if r.players.len() as u32 >= r.info.max_players {
                    return self.error(p, "room_full", Some(req));
                }
                self.join_room(p, &code, Some(req));
            }
            Command::Leave { req } => {
                self.leave_room(p);
                self.push(p, Event::Left { req: Some(req) });
            }
            Command::State(_) | Command::Delta(_) | Command::Meta(_) => {
                let Some(code) = room else {
                    return self.error(p, "not_in_room", None);
                };
                if self.rooms[&code].info.host != p {
                    return self.error(p, "not_host", None);
                }
                let (max_deltas, max_bytes) = (self.max_deltas, self.max_delta_bytes);
                let r = self.rooms.get_mut(&code).expect("room exists");
                match command {
                    Command::State(data) => {
                        r.seq += 1;
                        r.snapshot = data.clone();
                        r.snapshot_seq = r.seq;
                        r.deltas.clear();
                        r.delta_bytes = 0;
                        r.history_broken = false;
                        r.snapshot_requested = false;
                        let seq = r.seq;
                        self.broadcast(&code, Event::State { seq, data }, Some(p));
                    }
                    Command::Delta(data) => {
                        r.seq += 1;
                        let seq = r.seq;
                        let mut ask = false;
                        if !r.history_broken {
                            r.delta_bytes += data.to_string().len() + 24;
                            r.deltas.push((seq, data.clone()));
                            if r.deltas.len() > max_deltas || r.delta_bytes > max_bytes {
                                r.history_broken = true;
                                r.deltas.clear();
                                r.delta_bytes = 0;
                                ask = true;
                            } else if !r.snapshot_requested
                                && (r.deltas.len() > max_deltas / 2
                                    || r.delta_bytes > max_bytes / 2)
                            {
                                r.snapshot_requested = true;
                                ask = true;
                            }
                        }
                        if ask {
                            self.push(p, Event::NeedSnapshot);
                        }
                        self.broadcast(&code, Event::Delta { seq, data }, Some(p));
                    }
                    Command::Meta(c) => {
                        if let Some(n) = c.name.as_deref().map(str::trim).filter(|n| !n.is_empty())
                        {
                            r.info.name = n.chars().take(ROOM_NAME_MAX).collect();
                        }
                        if let Some(public) = c.public {
                            r.info.public = public;
                        }
                        if let Some(meta) = c.meta {
                            r.info.meta = meta;
                        }
                        let info = self.summary(&code).expect("room exists");
                        self.broadcast(&code, Event::Room(info), None);
                        self.lobby_notify();
                    }
                    _ => unreachable!(),
                }
            }
            Command::Msg { data, to } => {
                let Some(code) = room else {
                    return self.error(p, "not_in_room", None);
                };
                let e = Event::Msg { from: p, data };
                match to {
                    Some(to) => {
                        if self.rooms[&code].players.contains(&to) {
                            self.push(to, e);
                        }
                    }
                    None => self.broadcast(&code, e, Some(p)),
                }
            }
            Command::Binary(bytes) => {
                if let Some(code) = room {
                    self.broadcast(&code, Event::Binary { from: p, bytes }, Some(p));
                }
            }
            Command::Close => {
                self.push(
                    p,
                    Event::Closed {
                        reason: "closed by this client".into(),
                    },
                );
                let inbox = std::mem::take(&mut self.conns.get_mut(&p).expect("connected").inbox);
                self.disconnect(p);
                // Keep the connection's last events readable: put it back as a closed husk.
                self.conns.insert(
                    p,
                    Conn {
                        name: String::new(),
                        room: None,
                        inbox,
                        lobby: false,
                        closed: true,
                    },
                );
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// This relay repeats the server's limits; a change to one without the other fails here.
    #[test]
    fn the_limits_are_the_servers() {
        let server = include_str!("../../src/server.ts");
        let alphabet = std::str::from_utf8(ROOM_ALPHABET).unwrap();
        for line in [
            format!("const ROOM_ALPHABET = \"{alphabet}\";"),
            format!("nameMax: {NAME_MAX},"),
            format!("roomNameMax: {ROOM_NAME_MAX},"),
            format!("maxPlayersPerRoom ?? {MAX_PLAYERS_PER_ROOM};"),
            format!("maxDeltas: {MAX_DELTAS},"),
            format!("maxDeltaBytes: {} << 20,", MAX_DELTA_BYTES >> 20),
        ] {
            assert!(server.contains(&line), "src/server.ts has no `{line}`");
        }
    }
}
