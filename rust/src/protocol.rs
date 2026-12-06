//! The gamehub wire protocol (see the repository README, "Wire protocol"): what a client
//! sends ([`Command`]), what it hears back ([`Event`]) and the room and player records.
//!
//! Text frames are JSON objects with a `t` field. Binary frames go to every other player in
//! the room; the server puts the sender's id in front as a big-endian `u32`.

use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

/// A connection's id on the server. A new connection gets a new id, also after a reconnect.
pub type PlayerId = u32;

/// The id a client gives a request (`create`, `join`, `leave`), echoed by the reply or error.
pub type ReqId = u64;

/// A player in a room.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Player {
    pub id: PlayerId,
    pub name: String,
}

/// A room as the server describes it (lobby lists, `joined`, `room`).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RoomInfo {
    /// Six-letter code, also what `join` takes (case does not matter).
    pub id: String,
    pub name: String,
    pub public: bool,
    pub players: u32,
    pub max_players: u32,
    /// Free JSON the host sets (mode, version, map ...). `null` when unset.
    #[serde(default)]
    pub meta: Value,
    pub host: PlayerId,
    /// Server time in ms since the Unix epoch.
    #[serde(default)]
    pub created_at: u64,
}

/// A room to create.
#[derive(Debug, Clone, PartialEq)]
pub struct RoomSpec {
    pub name: String,
    /// Public rooms show in the lobby; private ones are joined by code.
    pub public: bool,
    /// At most the app's `maxPlayersPerRoom` (16 by default); `None` takes that cap.
    pub max_players: Option<u32>,
    pub meta: Value,
}

impl RoomSpec {
    pub fn new(name: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            public: true,
            max_players: None,
            meta: Value::Null,
        }
    }
    pub fn private(mut self) -> Self {
        self.public = false;
        self
    }
    pub fn max_players(mut self, n: u32) -> Self {
        self.max_players = Some(n);
        self
    }
    pub fn meta(mut self, meta: Value) -> Self {
        self.meta = meta;
        self
    }
}

/// Host only: changes to the room. `None` leaves a field as it is.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct RoomChanges {
    pub name: Option<String>,
    pub public: Option<bool>,
    pub meta: Option<Value>,
}

/// Everything a client can ask of the server.
#[derive(Debug, Clone, PartialEq)]
pub enum Command {
    /// Set the name others see (sent on connect when the config has one).
    Hello { name: String },
    /// Watch the public rooms of this app ([`Event::Lobby`] on every change) or stop.
    Lobby { on: bool },
    /// Create a room and join it as its host.
    Create { room: RoomSpec, req: ReqId },
    /// Join a room by its code.
    Join { id: String, req: ReqId },
    /// Leave the room.
    Leave { req: ReqId },
    /// Host only: replace the room's state. Late joiners start from the latest one.
    State(Value),
    /// Host only: a change, applied in order after the latest state.
    Delta(Value),
    /// Host only: rename, show or hide, change the room's meta.
    Meta(RoomChanges),
    /// To one player, or to everyone else in the room when `to` is `None`.
    Msg { data: Value, to: Option<PlayerId> },
    /// Raw bytes to everyone else in the room.
    Binary(Vec<u8>),
    /// Close the connection.
    Close,
}

impl Command {
    /// The JSON text frame for this command, or `None` for `Binary` and `Close`.
    pub fn to_json(&self) -> Option<String> {
        let v = match self {
            Command::Hello { name } => json!({ "t": "hello", "name": name }),
            Command::Lobby { on } => json!({ "t": "lobby", "on": on }),
            Command::Create { room, req } => {
                let mut r = Map::new();
                r.insert("name".into(), json!(room.name));
                r.insert("public".into(), json!(room.public));
                if let Some(n) = room.max_players {
                    r.insert("maxPlayers".into(), json!(n));
                }
                r.insert("meta".into(), room.meta.clone());
                json!({ "t": "create", "room": r, "req": req })
            }
            Command::Join { id, req } => json!({ "t": "join", "id": id, "req": req }),
            Command::Leave { req } => json!({ "t": "leave", "req": req }),
            Command::State(data) => json!({ "t": "state", "data": data }),
            Command::Delta(data) => json!({ "t": "delta", "data": data }),
            Command::Meta(c) => {
                let mut m = Map::new();
                m.insert("t".into(), json!("meta"));
                if let Some(n) = &c.name {
                    m.insert("name".into(), json!(n));
                }
                if let Some(p) = c.public {
                    m.insert("public".into(), json!(p));
                }
                if let Some(meta) = &c.meta {
                    m.insert("meta".into(), meta.clone());
                }
                Value::Object(m)
            }
            Command::Msg { data, to } => match to {
                Some(to) => json!({ "t": "msg", "data": data, "to": to }),
                None => json!({ "t": "msg", "data": data }),
            },
            Command::Binary(_) | Command::Close => return None,
        };
        Some(v.to_string())
    }
}

/// Everything a client hears. A `joined` message from the server arrives as [`Event::Joined`]
/// followed by the room's history: [`Event::State`] (if the host ever set one), each
/// [`Event::Delta`] since, and [`Event::Incomplete`] when that history was cut short.
#[derive(Debug, Clone, PartialEq)]
pub enum Event {
    /// The connection is open; this is our id and name.
    Welcome {
        you: PlayerId,
        name: String,
    },
    /// We are in a room (after `create` or `join`).
    Joined {
        room: RoomInfo,
        you: PlayerId,
        host: PlayerId,
        players: Vec<Player>,
        req: Option<ReqId>,
    },
    /// We left the room (reply to `leave`).
    Left {
        req: Option<ReqId>,
    },
    /// The host replaced the state.
    State {
        seq: u64,
        data: Value,
    },
    /// The host sent a change.
    Delta {
        seq: u64,
        data: Value,
    },
    /// The history after joining is incomplete; wait for the next `State`.
    Incomplete,
    /// A message from another player.
    Msg {
        from: PlayerId,
        data: Value,
    },
    /// Raw bytes from another player.
    Binary {
        from: PlayerId,
        bytes: Vec<u8>,
    },
    PlayerJoined(Player),
    PlayerLeft(PlayerId),
    /// The host left and the server made this player the host (lowest id still in the room).
    Host(PlayerId),
    /// The room's name, visibility or meta changed.
    Room(RoomInfo),
    /// The public rooms, complete, after every change (while watching the lobby).
    Lobby(Vec<RoomInfo>),
    /// To the host: the history grew long, please send a fresh `State`.
    NeedSnapshot,
    /// The server refused something: `no_such_room`, `room_full`, `not_host`, `rate_limited` ...
    Error {
        code: String,
        req: Option<ReqId>,
    },
    /// The connection is gone (or never opened); `reason` says why. Nothing more follows.
    Closed {
        reason: String,
    },
}

fn req_of(m: &Value) -> Option<ReqId> {
    m.get("req").and_then(Value::as_u64)
}

fn de<T: for<'a> Deserialize<'a>>(v: Option<&Value>) -> Option<T> {
    serde_json::from_value(v?.clone()).ok()
}

/// Read one server text frame into events. Unknown or malformed messages give none.
/// `lobby` is the list of public rooms seen so far: the server sends changes, the client
/// hears the whole list after each one.
pub fn parse_server_text(text: &str, lobby: &mut Vec<RoomInfo>) -> Vec<Event> {
    let Ok(m) = serde_json::from_str::<Value>(text) else {
        return Vec::new();
    };
    let Some(t) = m.get("t").and_then(Value::as_str) else {
        return Vec::new();
    };
    let req = req_of(&m);
    let u32_of = |k: &str| m.get(k).and_then(Value::as_u64).map(|x| x as u32);
    let mut out = Vec::new();
    match t {
        "welcome" => {
            if let Some(you) = u32_of("you") {
                let name = m
                    .get("name")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                out.push(Event::Welcome { you, name });
            }
        }
        "joined" => {
            let (Some(room), Some(you), Some(host)) =
                (de::<RoomInfo>(m.get("room")), u32_of("you"), u32_of("host"))
            else {
                return out;
            };
            let players: Vec<Player> = de(m.get("players")).unwrap_or_default();
            out.push(Event::Joined {
                room,
                you,
                host,
                players,
                req,
            });
            if let Some(st) = m.get("state") {
                let snapshot = st.get("snapshot").cloned().unwrap_or(Value::Null);
                if !snapshot.is_null() {
                    let seq = st.get("snapshotSeq").and_then(Value::as_u64).unwrap_or(0);
                    out.push(Event::State {
                        seq,
                        data: snapshot,
                    });
                }
                for d in st
                    .get("deltas")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                {
                    let seq = d.get("seq").and_then(Value::as_u64).unwrap_or(0);
                    out.push(Event::Delta {
                        seq,
                        data: d.get("data").cloned().unwrap_or(Value::Null),
                    });
                }
                if st.get("complete") == Some(&Value::Bool(false)) {
                    out.push(Event::Incomplete);
                }
            }
        }
        "left" => out.push(Event::Left { req }),
        "state" | "delta" => {
            let seq = m.get("seq").and_then(Value::as_u64).unwrap_or(0);
            let data = m.get("data").cloned().unwrap_or(Value::Null);
            out.push(if t == "state" {
                Event::State { seq, data }
            } else {
                Event::Delta { seq, data }
            });
        }
        "msg" => {
            if let Some(from) = u32_of("from") {
                out.push(Event::Msg {
                    from,
                    data: m.get("data").cloned().unwrap_or(Value::Null),
                });
            }
        }
        "player+" => {
            if let Some(p) = de::<Player>(m.get("player")) {
                out.push(Event::PlayerJoined(p));
            }
        }
        "player-" => {
            if let Some(id) = u32_of("id") {
                out.push(Event::PlayerLeft(id));
            }
        }
        "host" => {
            if let Some(id) = u32_of("id") {
                out.push(Event::Host(id));
            }
        }
        "room" => {
            if let Some(r) = de::<RoomInfo>(m.get("room")) {
                out.push(Event::Room(r));
            }
        }
        "rooms" => {
            *lobby = de(m.get("rooms")).unwrap_or_default();
            out.push(Event::Lobby(lobby.clone()));
        }
        "room+" => {
            if let Some(r) = de::<RoomInfo>(m.get("room")) {
                match lobby.iter_mut().find(|x| x.id == r.id) {
                    Some(x) => *x = r,
                    None => lobby.insert(0, r),
                }
                out.push(Event::Lobby(lobby.clone()));
            }
        }
        "room-" => {
            if let Some(id) = m.get("id").and_then(Value::as_str) {
                lobby.retain(|x| x.id != id);
                out.push(Event::Lobby(lobby.clone()));
            }
        }
        "need-snapshot" => out.push(Event::NeedSnapshot),
        "error" => {
            let code = m
                .get("code")
                .and_then(Value::as_str)
                .unwrap_or("unknown")
                .to_string();
            out.push(Event::Error { code, req });
        }
        _ => {}
    }
    out
}

/// Split a relayed binary frame into the sender's id and the payload.
pub fn parse_server_binary(frame: &[u8]) -> Option<Event> {
    if frame.len() < 4 {
        return None;
    }
    let from = u32::from_be_bytes([frame[0], frame[1], frame[2], frame[3]]);
    Some(Event::Binary {
        from,
        bytes: frame[4..].to_vec(),
    })
}
