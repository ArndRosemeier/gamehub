//! A Rust client for gamehub, the host-authoritative game-state relay
//! (https://games.futuremagic.de; this repository's `src/server.ts`).
//!
//! The same model as the JavaScript SDK (`src/sdk.js`): rooms with one host, the host
//! publishes the state (snapshot + deltas), everyone else receives it; players send
//! messages (inputs) to the host. The server reads only the envelope.
//!
//! ```no_run
//! use gamehub::{Client, Config, Event, RoomSpec};
//!
//! let mut hub = Client::connect(&Config::new("tank").key("ghk_tank_...").name("Arnd"));
//! hub.create(RoomSpec::new("Duel").max_players(2));
//! // once a frame:
//! for event in hub.poll() {
//!     match event {
//!         Event::Msg { from, data } if hub.is_host() => { /* an input from player `from` */ }
//!         Event::State { data, .. } => { /* the full state */ }
//!         Event::Delta { data, .. } => { /* a change */ }
//!         Event::Closed { reason } => eprintln!("gone: {reason}"),
//!         _ => {}
//!     }
//! }
//! ```
//!
//! [`Client::connect`] runs the socket on its own thread, so `poll` never blocks a frame.
//! [`MemoryRelay`] is the same server in memory, for tests and verify runs.

mod client;
pub mod memory;
pub mod protocol;
mod socket;

pub use client::{Client, Transport};
pub use memory::{MemoryLink, MemoryRelay};
pub use protocol::{Command, Event, Player, PlayerId, ReqId, RoomChanges, RoomInfo, RoomSpec};
pub use socket::{Config, Socket};
