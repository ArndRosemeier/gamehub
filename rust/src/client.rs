//! [`Client`]: the API a game uses, the same over a real socket and over the in-memory relay.

use std::time::{Duration, Instant};

use serde::Serialize;
use serde_json::Value;

use crate::protocol::{Command, Event, Player, PlayerId, ReqId, RoomChanges, RoomInfo, RoomSpec};
use crate::socket::{Config, Socket};

/// Carries commands to a gamehub and brings its events back. [`Socket`] is the real one,
/// [`crate::memory::MemoryLink`] the in-memory one for tests and verify runs.
pub trait Transport {
    /// Queue a command. Never blocks.
    fn send(&mut self, command: Command);
    /// The events that arrived since the last call. With `wait`, blocks up to that long for
    /// the first one when none is there yet.
    fn poll(&mut self, wait: Option<Duration>) -> Vec<Event>;
}

/// A boxed transport is a transport: a game picks the real socket or the in-memory relay at
/// run time ([`Client::boxed`]).
impl<T: Transport + ?Sized> Transport for Box<T> {
    fn send(&mut self, command: Command) {
        (**self).send(command)
    }

    fn poll(&mut self, wait: Option<Duration>) -> Vec<Event> {
        (**self).poll(wait)
    }
}

/// A connection to a gamehub, with what it knows so far: our id, the room, its host and
/// players, the lobby. Call [`Client::poll`] once a frame; it never blocks.
pub struct Client<T: Transport = Socket> {
    transport: T,
    next_req: ReqId,
    you: Option<PlayerId>,
    name: String,
    host: Option<PlayerId>,
    room: Option<RoomInfo>,
    players: Vec<Player>,
    lobby: Vec<RoomInfo>,
    closed: Option<String>,
}

impl Client<Socket> {
    /// Connect to a real server on a background thread. Returns at once:
    /// [`Event::Welcome`] (or [`Event::Closed`]) arrives through `poll`.
    pub fn connect(config: &Config) -> Self {
        Client::over(Socket::open(config))
    }
}

impl<T: Transport> Client<T> {
    /// The same client over a boxed transport, so one type serves a real socket and the
    /// in-memory relay alike (a game that tests itself over [`crate::MemoryRelay`]).
    pub fn boxed(self) -> Client<Box<dyn Transport>>
    where
        T: 'static,
    {
        Client {
            transport: Box::new(self.transport),
            next_req: self.next_req,
            you: self.you,
            name: self.name,
            host: self.host,
            room: self.room,
            players: self.players,
            lobby: self.lobby,
            closed: self.closed,
        }
    }

    /// A client over any transport.
    pub fn over(transport: T) -> Self {
        Client {
            transport,
            next_req: 0,
            you: None,
            name: String::new(),
            host: None,
            room: None,
            players: Vec::new(),
            lobby: Vec::new(),
            closed: None,
        }
    }

    /// Our player id, once welcomed.
    pub fn you(&self) -> Option<PlayerId> {
        self.you
    }
    /// The name the server gave us (ours, or `player-<id>`).
    pub fn name(&self) -> &str {
        &self.name
    }
    /// The room we are in.
    pub fn room(&self) -> Option<&RoomInfo> {
        self.room.as_ref()
    }
    /// The room's host.
    pub fn host(&self) -> Option<PlayerId> {
        self.host
    }
    /// Whether we host the room we are in.
    pub fn is_host(&self) -> bool {
        self.you.is_some() && self.you == self.host && self.room.is_some()
    }
    /// Everyone in the room, us included.
    pub fn players(&self) -> &[Player] {
        &self.players
    }
    /// The public rooms, while watching the lobby.
    pub fn lobby(&self) -> &[RoomInfo] {
        &self.lobby
    }
    /// Whether we are connected (welcomed and not closed).
    pub fn is_open(&self) -> bool {
        self.you.is_some() && self.closed.is_none()
    }
    /// Why the connection ended, once it has.
    pub fn closed(&self) -> Option<&str> {
        self.closed.as_deref()
    }

    /// The events since the last call, in order. Updates what the client knows first.
    pub fn poll(&mut self) -> Vec<Event> {
        let events = self.transport.poll(None);
        self.learn(&events);
        events
    }

    /// Wait up to `timeout` for an event that `want` picks, and return it with every event
    /// seen on the way (the picked one last). For tools and tests; a game polls each frame.
    pub fn wait_for(
        &mut self,
        timeout: Duration,
        mut want: impl FnMut(&Event) -> bool,
    ) -> (Option<Event>, Vec<Event>) {
        let end = Instant::now() + timeout;
        let mut seen = Vec::new();
        loop {
            let left = end.saturating_duration_since(Instant::now());
            let events = self
                .transport
                .poll(Some(left.min(Duration::from_millis(50))));
            self.learn(&events);
            for e in events {
                if want(&e) {
                    let found = e.clone();
                    seen.push(e);
                    return (Some(found), seen);
                }
                seen.push(e);
            }
            if left.is_zero() || self.closed.is_some() {
                return (None, seen);
            }
        }
    }

    fn learn(&mut self, events: &[Event]) {
        for e in events {
            match e {
                Event::Welcome { you, name } => {
                    self.you = Some(*you);
                    self.name = name.clone();
                }
                Event::Joined {
                    room,
                    you,
                    host,
                    players,
                    ..
                } => {
                    self.room = Some(room.clone());
                    self.you = Some(*you);
                    self.host = Some(*host);
                    self.players = players.clone();
                }
                Event::Left { .. } => self.forget_room(),
                Event::PlayerJoined(p) => {
                    if !self.players.iter().any(|x| x.id == p.id) {
                        self.players.push(p.clone());
                    }
                }
                Event::PlayerLeft(id) => self.players.retain(|p| p.id != *id),
                Event::Host(id) => self.host = Some(*id),
                Event::Room(r) => self.room = Some(r.clone()),
                Event::Lobby(rooms) => self.lobby = rooms.clone(),
                Event::Closed { reason } => {
                    self.closed = Some(reason.clone());
                    self.forget_room();
                }
                _ => {}
            }
        }
    }

    fn forget_room(&mut self) {
        self.room = None;
        self.host = None;
        self.players.clear();
    }

    fn req(&mut self) -> ReqId {
        self.next_req += 1;
        self.next_req
    }

    /// Send any command (the methods below are shorthands).
    pub fn command(&mut self, command: Command) {
        self.transport.send(command);
    }

    /// Change the name others see.
    pub fn hello(&mut self, name: impl Into<String>) {
        self.command(Command::Hello { name: name.into() });
    }
    /// Watch the public rooms ([`Event::Lobby`] now and on every change), or stop.
    pub fn watch_lobby(&mut self, on: bool) {
        self.command(Command::Lobby { on });
    }
    /// Create a room and host it. The reply is [`Event::Joined`] (or [`Event::Error`]) with this id.
    pub fn create(&mut self, room: RoomSpec) -> ReqId {
        let req = self.req();
        self.command(Command::Create { room, req });
        req
    }
    /// Join a room by its code. The reply is [`Event::Joined`] (or [`Event::Error`]) with this id.
    pub fn join(&mut self, code: &str) -> ReqId {
        let req = self.req();
        self.command(Command::Join {
            id: code.to_string(),
            req,
        });
        req
    }
    /// Leave the room. The reply is [`Event::Left`] with this id.
    pub fn leave(&mut self) -> ReqId {
        let req = self.req();
        self.command(Command::Leave { req });
        req
    }
    /// Host only: replace the room's state.
    pub fn set_state(&mut self, data: Value) {
        self.command(Command::State(data));
    }
    /// Host only: send a change.
    pub fn send_delta(&mut self, data: Value) {
        self.command(Command::Delta(data));
    }
    /// Host only: change the room's name, visibility or meta.
    pub fn set_room(&mut self, changes: RoomChanges) {
        self.command(Command::Meta(changes));
    }
    /// A message to one player, or to everyone else when `to` is `None`.
    pub fn send(&mut self, data: Value, to: Option<PlayerId>) {
        self.command(Command::Msg { data, to });
    }
    /// A typed message (anything serde can write as JSON).
    pub fn send_as<M: Serialize>(
        &mut self,
        msg: &M,
        to: Option<PlayerId>,
    ) -> Result<(), serde_json::Error> {
        let data = serde_json::to_value(msg)?;
        self.send(data, to);
        Ok(())
    }
    /// Raw bytes to everyone else in the room.
    pub fn send_binary(&mut self, bytes: Vec<u8>) {
        self.command(Command::Binary(bytes));
    }
    /// Close the connection. [`Event::Closed`] follows.
    pub fn close(&mut self) {
        self.command(Command::Close);
    }
}
