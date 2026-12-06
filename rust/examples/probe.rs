//! Connect to a gamehub and print what happens, for checking a server and a key by hand.
//!
//!   cargo run --example probe -- <app> <key> lobby
//!   cargo run --example probe -- <app> <key> create "Room name"
//!   cargo run --example probe -- <app> <key> join K7Q2ZP
//!
//! GAMEHUB_URL picks another server (default https://games.futuremagic.de).
//! Runs until the connection closes or 60 s have passed.

use std::time::{Duration, Instant};

use gamehub::{Client, Config, Event, RoomSpec};

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 3 {
        eprintln!("usage: probe <app> <key> lobby | create <name> | join <code>");
        std::process::exit(2);
    }
    let url = std::env::var("GAMEHUB_URL").unwrap_or_else(|_| Config::DEFAULT_URL.into());
    let mut hub = Client::connect(&Config::new(&args[0]).url(url).key(&args[1]).name("probe"));
    let (welcome, _) = hub.wait_for(Duration::from_secs(10), |e| {
        matches!(e, Event::Welcome { .. } | Event::Closed { .. })
    });
    println!("{welcome:?}");
    if !hub.is_open() {
        std::process::exit(1);
    }
    match (args[2].as_str(), args.get(3)) {
        ("lobby", _) => hub.watch_lobby(true),
        ("create", name) => {
            hub.create(RoomSpec::new(name.map(String::as_str).unwrap_or("probe")));
        }
        ("join", Some(code)) => {
            hub.join(code);
        }
        _ => {
            eprintln!("unknown command");
            std::process::exit(2);
        }
    }
    let end = Instant::now() + Duration::from_secs(60);
    while Instant::now() < end && hub.closed().is_none() {
        let (_, events) = hub.wait_for(Duration::from_millis(500), |_| false);
        for e in events {
            println!("{e:?}");
        }
    }
}
