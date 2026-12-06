//! The real connection: a WebSocket to a gamehub server, run on its own thread so a game's
//! frame never waits for the network. Commands go in through a channel, events come out
//! through another; [`crate::Client::poll`] drains them once a frame.

use std::io::ErrorKind;
use std::net::TcpStream;
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender, TryRecvError};
use std::thread;
use std::time::Duration;

use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use crate::protocol::{parse_server_binary, parse_server_text, Command, Event, RoomInfo};
use crate::Transport;

/// Where and as whom to connect.
#[derive(Debug, Clone, PartialEq)]
pub struct Config {
    /// The server: `https://games.futuremagic.de` (the default), `http://127.0.0.1:8490`,
    /// or the same with `ws://` / `wss://`.
    pub url: String,
    /// The app id the server knows (`solvane`, `tank` ...).
    pub app: String,
    /// The app key, for apps in `key` access mode.
    pub key: Option<String>,
    /// The name other players see.
    pub name: Option<String>,
}

impl Config {
    pub const DEFAULT_URL: &'static str = "https://games.futuremagic.de";

    pub fn new(app: impl Into<String>) -> Self {
        Self {
            url: Self::DEFAULT_URL.into(),
            app: app.into(),
            key: None,
            name: None,
        }
    }
    pub fn url(mut self, url: impl Into<String>) -> Self {
        self.url = url.into();
        self
    }
    pub fn key(mut self, key: impl Into<String>) -> Self {
        self.key = Some(key.into());
        self
    }
    pub fn name(mut self, name: impl Into<String>) -> Self {
        self.name = Some(name.into());
        self
    }

    /// The socket URL: `wss://host/v1/apps/<app>/ws?key=...`.
    pub fn socket_url(&self) -> String {
        let base = self.url.trim_end_matches('/');
        let base = if let Some(rest) = base.strip_prefix("https://") {
            format!("wss://{rest}")
        } else if let Some(rest) = base.strip_prefix("http://") {
            format!("ws://{rest}")
        } else {
            base.to_string()
        };
        let mut url = format!("{base}/v1/apps/{}/ws", percent_encode(&self.app));
        if let Some(key) = &self.key {
            url.push_str("?key=");
            url.push_str(&percent_encode(key));
        }
        url
    }
}

fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// How long the connection thread waits for a command before it looks at the socket again.
/// It is also the most a command waits before it is written.
const IDLE: Duration = Duration::from_millis(2);

/// A WebSocket connection running on its own thread.
pub struct Socket {
    commands: Sender<Command>,
    events: Receiver<Event>,
    closed: bool,
}

impl Socket {
    /// Start connecting. Returns at once; [`Event::Welcome`] or [`Event::Closed`] follows.
    pub fn open(config: &Config) -> Socket {
        let (commands, command_rx) = mpsc::channel();
        let (event_tx, events) = mpsc::channel();
        let url = config.socket_url();
        let name = config.name.clone();
        let spawned = thread::Builder::new()
            .name("gamehub".into())
            .spawn(move || run(&url, name, command_rx, event_tx.clone()));
        if let Err(e) = spawned {
            // The thread could not start: say so the same way as a refused connection.
            let (tx, rx) = mpsc::channel();
            let _ = tx.send(Event::Closed {
                reason: format!("could not start the network thread: {e}"),
            });
            return Socket {
                commands,
                events: rx,
                closed: false,
            };
        }
        Socket {
            commands,
            events,
            closed: false,
        }
    }
}

impl Transport for Socket {
    fn send(&mut self, command: Command) {
        // After the thread has ended the command has nowhere to go; Closed was already sent.
        let _ = self.commands.send(command);
    }

    fn poll(&mut self, wait: Option<Duration>) -> Vec<Event> {
        let mut out = Vec::new();
        if self.closed {
            return out;
        }
        if let Some(wait) = wait {
            match self.events.recv_timeout(wait) {
                Ok(e) => out.push(e),
                Err(RecvTimeoutError::Timeout) => return out,
                Err(RecvTimeoutError::Disconnected) => {}
            }
        }
        loop {
            match self.events.try_recv() {
                Ok(e) => out.push(e),
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    if !out.iter().any(|e| matches!(e, Event::Closed { .. })) {
                        out.push(Event::Closed {
                            reason: "network thread ended".into(),
                        });
                    }
                    break;
                }
            }
        }
        if out.iter().any(|e| matches!(e, Event::Closed { .. })) {
            self.closed = true;
        }
        out
    }
}

impl Drop for Socket {
    fn drop(&mut self) {
        let _ = self.commands.send(Command::Close);
    }
}

type Ws = WebSocket<MaybeTlsStream<TcpStream>>;

fn tcp(ws: &Ws) -> &TcpStream {
    match ws.get_ref() {
        MaybeTlsStream::Plain(s) => s,
        MaybeTlsStream::Rustls(s) => s.get_ref(),
        _ => unreachable!("only plain and rustls streams are built"),
    }
}

fn would_block(e: &tungstenite::Error) -> bool {
    matches!(e, tungstenite::Error::Io(io) if io.kind() == ErrorKind::WouldBlock)
}

fn run(url: &str, name: Option<String>, commands: Receiver<Command>, events: Sender<Event>) {
    let reason = match connection(url, name, &commands, &events) {
        Ok(reason) => reason,
        Err(reason) => reason,
    };
    let _ = events.send(Event::Closed { reason });
}

/// Runs until the connection ends; the result is why.
fn connection(
    url: &str,
    name: Option<String>,
    commands: &Receiver<Command>,
    events: &Sender<Event>,
) -> Result<String, String> {
    let (mut ws, _) = tungstenite::connect(url).map_err(|e| match e {
        tungstenite::Error::Http(r) => format!("refused: HTTP {}", r.status()),
        e => format!("could not connect: {e}"),
    })?;
    // Non-blocking after the handshake: the thread alternates between the command channel and
    // the socket. (A read timeout would do on Linux, but on Windows a timed-out socket is
    // left in an undefined state.)
    tcp(&ws)
        .set_nonblocking(true)
        .map_err(|e| format!("socket setup: {e}"))?;
    let _ = tcp(&ws).set_nodelay(true);
    if let Some(name) = name {
        write(&mut ws, Command::Hello { name })?;
    }
    let mut lobby: Vec<RoomInfo> = Vec::new();
    loop {
        // Everything the game asked for since the last turn.
        let mut first = Some(commands.recv_timeout(IDLE));
        loop {
            let next = match first.take() {
                Some(Ok(c)) => Ok(c),
                Some(Err(RecvTimeoutError::Timeout)) => Err(TryRecvError::Empty),
                Some(Err(RecvTimeoutError::Disconnected)) => Err(TryRecvError::Disconnected),
                None => commands.try_recv(),
            };
            match next {
                Ok(Command::Close) => {
                    let _ = ws.close(None);
                    let _ = ws.flush();
                    return Ok("closed by this client".into());
                }
                Ok(c) => {
                    write(&mut ws, c)?;
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => {
                    let _ = ws.close(None);
                    let _ = ws.flush();
                    return Ok("client dropped".into());
                }
            }
        }
        // Also sends what an earlier flush could not, and the answers to pings.
        flush(&mut ws)?;
        // Everything the server sent.
        loop {
            match ws.read() {
                Ok(Message::Text(t)) => {
                    for e in parse_server_text(t.as_str(), &mut lobby) {
                        if events.send(e).is_err() {
                            return Ok("client dropped".into());
                        }
                    }
                }
                Ok(Message::Binary(b)) => {
                    if let Some(e) = parse_server_binary(&b) {
                        if events.send(e).is_err() {
                            return Ok("client dropped".into());
                        }
                    }
                }
                Ok(Message::Close(frame)) => {
                    let _ = ws.flush();
                    return Ok(match frame {
                        Some(f) if !f.reason.is_empty() => format!("server closed: {}", f.reason),
                        Some(f) => format!("server closed ({})", u16::from(f.code)),
                        None => "server closed".into(),
                    });
                }
                // Pings are answered by tungstenite; the answer goes out with the next flush.
                Ok(_) => flush(&mut ws)?,
                Err(e) if would_block(&e) => break,
                Err(tungstenite::Error::ConnectionClosed)
                | Err(tungstenite::Error::AlreadyClosed) => {
                    return Ok("connection closed".into());
                }
                Err(e) => return Err(format!("connection lost: {e}")),
            }
        }
    }
}

fn write(ws: &mut Ws, command: Command) -> Result<(), String> {
    let msg = match command {
        Command::Binary(bytes) => Message::Binary(bytes.into()),
        c => match c.to_json() {
            Some(text) => Message::Text(text.into()),
            None => return Ok(()),
        },
    };
    match ws.write(msg) {
        Ok(()) => Ok(()),
        // Queued: it goes out with a later flush.
        Err(e) if would_block(&e) => Ok(()),
        Err(e) => Err(format!("send failed: {e}")),
    }
}

fn flush(ws: &mut Ws) -> Result<(), String> {
    match ws.flush() {
        Ok(()) => Ok(()),
        Err(e) if would_block(&e) => Ok(()),
        Err(tungstenite::Error::ConnectionClosed) => Err("connection closed".into()),
        Err(e) => Err(format!("send failed: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn socket_urls() {
        let c = Config::new("solvane").key("ghk_a+b/c");
        assert_eq!(
            c.socket_url(),
            "wss://games.futuremagic.de/v1/apps/solvane/ws?key=ghk_a%2Bb%2Fc"
        );
        let c = Config::new("demo").url("http://127.0.0.1:8490/");
        assert_eq!(c.socket_url(), "ws://127.0.0.1:8490/v1/apps/demo/ws");
    }

    #[test]
    fn tls_has_a_crypto_provider() {
        // tungstenite builds its rustls config with `ClientConfig::builder()`, which panics at
        // connect time unless exactly one provider (here: ring) is compiled in.
        let roots = rustls::RootCertStore::empty();
        let _ = rustls::ClientConfig::builder()
            .with_root_certificates(roots)
            .with_no_client_auth();
    }
}
