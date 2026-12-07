//! One scenario (the parts of tests/smoke.mjs that a client sees), run against the in-memory
//! relay and against a real server started from this repository, so the two stay alike.
//!
//! The real-server run needs Node 22.18+ and `npm install` in the repository root:
//!   cargo test -- --include-ignored

use std::io::{BufRead, BufReader};
use std::net::TcpListener;
use std::path::PathBuf;
use std::process::{Child, Command as Process, Stdio};
use std::time::Duration;

use gamehub::{Client, Config, Event, MemoryRelay, RoomChanges, RoomSpec, Transport};
use serde_json::json;

const WAIT: Duration = Duration::from_secs(3);

/// Wait for the first event that `want` picks; fail the test with what was seen instead.
fn expect<T: Transport>(c: &mut Client<T>, what: &str, want: impl FnMut(&Event) -> bool) -> Event {
    let (found, seen) = c.wait_for(WAIT, want);
    found.unwrap_or_else(|| panic!("timed out waiting for {what}; saw {seen:?}"))
}

fn welcomed<T: Transport>(mut c: Client<T>, name: &str) -> Client<T> {
    expect(
        &mut c,
        "welcome with name",
        |e| matches!(e, Event::Welcome { name: n, .. } if n == name),
    );
    c
}

fn scenario<T: Transport>(connect: &dyn Fn(&str) -> Client<T>) {
    // A host creates a public room.
    let mut a = welcomed(connect("Alice"), "Alice");
    let req = a.create(
        RoomSpec::new("Smoke duel")
            .max_players(3)
            .meta(json!({ "mode": "duel" })),
    );
    let joined = expect(&mut a, "joined", |e| matches!(e, Event::Joined { .. }));
    let Event::Joined { room, req: r, .. } = joined else {
        unreachable!()
    };
    assert_eq!(r, Some(req), "the reply carries the request id");
    assert!(
        room.id.len() == 6
            && room
                .id
                .chars()
                .all(|c| "ABCDEFGHJKLMNPQRSTUVWXYZ23456789".contains(c))
    );
    assert!(a.is_host(), "the creator hosts the room");
    assert_eq!(room.meta["mode"], "duel");
    let code = room.id.clone();

    // The live lobby lists it.
    let mut l = welcomed(connect("Lurker"), "Lurker");
    l.watch_lobby(true);
    expect(
        &mut l,
        "lobby with the room",
        |e| matches!(e, Event::Lobby(rs) if rs.iter().any(|r| r.id == code)),
    );

    // State and deltas, then a late joiner gets them in order.
    a.set_state(json!({ "tick": 0 }));
    a.send_delta(json!({ "tick": 1 }));
    a.send_delta(json!({ "tick": 2 }));
    // Make sure the server has them before Carol joins (a round trip through the host).
    a.send(json!("sync"), a.you());
    expect(
        &mut a,
        "own message back",
        |e| matches!(e, Event::Msg { data, .. } if data == "sync"),
    );
    let mut c = welcomed(connect("Carol"), "Carol");
    c.join(&code.to_lowercase());
    let (_, seen) = c.wait_for(
        WAIT,
        |e| matches!(e, Event::Delta { data, .. } if data["tick"] == 2),
    );
    let history: Vec<(String, u64, i64)> = seen
        .iter()
        .filter_map(|e| match e {
            Event::State { seq, data } => Some(("state".into(), *seq, data["tick"].as_i64()?)),
            Event::Delta { seq, data } => Some(("delta".into(), *seq, data["tick"].as_i64()?)),
            _ => None,
        })
        .collect();
    assert_eq!(
        history,
        vec![
            ("state".into(), 1, 0),
            ("delta".into(), 2, 1),
            ("delta".into(), 3, 2)
        ]
    );
    assert_eq!(c.players().len(), 2);
    assert!(!c.is_host());
    expect(
        &mut a,
        "player+ Carol",
        |e| matches!(e, Event::PlayerJoined(p) if p.name == "Carol"),
    );
    expect(
        &mut l,
        "lobby shows 2 players",
        |e| matches!(e, Event::Lobby(rs) if rs.iter().any(|r| r.id == code && r.players == 2)),
    );
    l.watch_lobby(false);

    // A live delta.
    a.send_delta(json!({ "tick": 3 }));
    let d = expect(&mut c, "live delta", |e| matches!(e, Event::Delta { .. }));
    assert_eq!(
        d,
        Event::Delta {
            seq: 4,
            data: json!({ "tick": 3 })
        }
    );

    // An input from a player to the host, with the sender's id.
    c.send(json!({ "input": "fire" }), a.you());
    let m = expect(&mut a, "intent", |e| matches!(e, Event::Msg { .. }));
    assert_eq!(
        m,
        Event::Msg {
            from: c.you().unwrap(),
            data: json!({ "input": "fire" })
        }
    );

    // Binary frames carry the sender's id.
    a.send_binary(vec![7, 8, 9]);
    let b = expect(&mut c, "binary", |e| matches!(e, Event::Binary { .. }));
    assert_eq!(
        b,
        Event::Binary {
            from: a.you().unwrap(),
            bytes: vec![7, 8, 9]
        }
    );

    // Only the host publishes state.
    c.send_delta(json!({ "cheat": true }));
    expect(
        &mut c,
        "not_host",
        |e| matches!(e, Event::Error { code, .. } if code == "not_host"),
    );

    // Room meta.
    a.set_room(RoomChanges {
        name: Some("Renamed".into()),
        ..Default::default()
    });
    expect(
        &mut c,
        "room renamed",
        |e| matches!(e, Event::Room(r) if r.name == "Renamed"),
    );

    // Capacity.
    let mut d = welcomed(connect("Dave"), "Dave");
    d.join(&code);
    expect(&mut d, "Dave joined", |e| matches!(e, Event::Joined { .. }));
    let mut e = welcomed(connect("Eve"), "Eve");
    let req = e.join(&code);
    let err = expect(&mut e, "room_full", |e| matches!(e, Event::Error { .. }));
    assert_eq!(
        err,
        Event::Error {
            code: "room_full".into(),
            req: Some(req)
        }
    );
    let req = e.join("ZZZZZZ");
    let err = expect(&mut e, "no_such_room", |e| matches!(e, Event::Error { .. }));
    assert_eq!(
        err,
        Event::Error {
            code: "no_such_room".into(),
            req: Some(req)
        }
    );

    // Leaving.
    let req = d.leave();
    expect(&mut d, "left", |e| *e == Event::Left { req: Some(req) });
    assert!(d.room().is_none());
    let dave = d.you().unwrap();
    expect(&mut a, "player- Dave", |e| *e == Event::PlayerLeft(dave));

    // The host leaves: the server makes the lowest remaining id the host.
    a.close();
    expect(&mut a, "closed", |e| matches!(e, Event::Closed { .. }));
    let carol = c.you().unwrap();
    expect(&mut c, "host moves to Carol", |e| *e == Event::Host(carol));
    assert!(c.is_host());
    c.send_delta(json!({ "tick": 4 }));
    // The new host's delta is part of the history the next joiner gets.
    l.join(&code);
    expect(
        &mut l,
        "tick 4 from the new host",
        |e| matches!(e, Event::Delta { data, .. } if data["tick"] == 4),
    );
    assert_eq!(l.host(), Some(carol));
}

#[test]
fn scenario_in_memory() {
    let relay = MemoryRelay::new();
    scenario(&|name| relay.connect(Some(name)));
}

#[test]
fn scenario_over_boxed_transports() {
    // A game that picks the socket or the relay at run time holds boxed clients.
    let relay = MemoryRelay::new();
    scenario(&|name| relay.connect(Some(name)).boxed());
}

#[test]
fn memory_asks_for_a_snapshot_when_history_grows() {
    let relay = MemoryRelay::with_history_limit(10, 1 << 20);
    let mut a = relay.connect(Some("Host"));
    a.create(RoomSpec::new("r"));
    a.set_state(json!(0));
    for i in 0..6 {
        a.send_delta(json!(i));
    }
    let events = a.poll();
    assert_eq!(
        events.iter().filter(|e| **e == Event::NeedSnapshot).count(),
        1
    );
    for i in 0..6 {
        a.send_delta(json!(i));
    }
    // Past the limit the history is cut: a joiner hears it is incomplete, the host is asked again.
    let code = a.room().unwrap().id.clone();
    let mut b = relay.connect(Some("Late"));
    b.join(&code);
    assert!(b.poll().contains(&Event::Incomplete));
    assert!(a.poll().contains(&Event::NeedSnapshot));
}

// ---- the real server ----

struct Server {
    child: Child,
    port: u16,
    _config: tempdir::Dir,
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

mod tempdir {
    pub struct Dir(pub std::path::PathBuf);
    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }
}

/// sha256("ghk_test_rustclient"), the key the test app takes.
const KEY: &str = "ghk_test_rustclient";
const KEY_HASH: &str = "9b793db83ca27b4991583f58d5c7a7c9d3434c2ddf1910dd09984bac68c2c20b";

fn start_server() -> Server {
    let repo = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..");
    assert!(
        repo.join("node_modules/ws").exists(),
        "the real-server test needs `npm install` in {}",
        repo.display()
    );
    let port = TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let dir = std::env::temp_dir().join(format!("gamehub-test-{port}"));
    std::fs::create_dir_all(&dir).unwrap();
    let config = dir.join("apps.json");
    std::fs::write(
        &config,
        json!({ "apps": { "demo": { "access": "key", "keyHashes": [KEY_HASH], "maxPlayersPerRoom": 8 } } }).to_string(),
    )
    .unwrap();
    let mut child = Process::new("node")
        .args([
            "--experimental-strip-types",
            "--no-warnings",
            "src/server.ts",
        ])
        .current_dir(&repo)
        .env("GAMEHUB_PORT", port.to_string())
        .env("GAMEHUB_CONFIG", &config)
        .stderr(Stdio::piped())
        .spawn()
        .expect("node must be on PATH for the real-server test");
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    loop {
        let line = lines
            .next()
            .expect("server exited before listening")
            .unwrap();
        if line.contains("listening") {
            break;
        }
    }
    // Keep draining the server's log so it never blocks on a full pipe.
    std::thread::spawn(move || for _ in lines {});
    Server {
        child,
        port,
        _config: tempdir::Dir(dir),
    }
}

#[test]
#[ignore = "needs node and `npm install` in the repository root; cargo test -- --include-ignored"]
fn scenario_against_the_real_server() {
    let server = start_server();
    let url = format!("http://127.0.0.1:{}", server.port);

    // A wrong key is refused before the socket opens.
    let mut bad = Client::connect(&Config::new("demo").url(&url).key("ghk_wrong"));
    let closed = expect(&mut bad, "refusal", |e| matches!(e, Event::Closed { .. }));
    assert!(
        matches!(&closed, Event::Closed { reason } if reason.contains("401")),
        "{closed:?}"
    );

    scenario(&|name| Client::connect(&Config::new("demo").url(&url).key(KEY).name(name)));
}
