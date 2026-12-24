//! Runs the test server from `examples/spike_server` and connects to it like a phone would.

#[path = "../examples/spike_server/server.rs"]
mod server;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use jack_pilot_proto::tls::client_config;
use jack_pilot_proto::{Fingerprint, Identity, MAX_CLIENT_FRAME};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::client::TlsStream;
use tokio_rustls::rustls::pki_types::ServerName;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::protocol::frame::coding::{CloseCode, Data, OpCode};
use tokio_tungstenite::tungstenite::protocol::frame::Frame;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{client_async, WebSocketStream};

type Socket = WebSocketStream<TlsStream<TcpStream>>;

/// Only reached when something is broken.
const PATIENCE: Duration = Duration::from_secs(20);
const NEVER: Duration = Duration::from_secs(3600);

struct TestServer {
    addr: SocketAddr,
    fingerprint: Fingerprint,
    said: Arc<Mutex<Vec<String>>>,
    log: tempfile::NamedTempFile,
}

impl TestServer {
    async fn start(allow: &Identity, change: impl FnOnce(&mut server::Options)) -> Self {
        let id = Identity::generate().unwrap();
        let fingerprint = id.fingerprint;
        let said = Arc::new(Mutex::new(Vec::new()));
        let log = tempfile::NamedTempFile::new().unwrap();
        let lines = said.clone();
        let mut options = server::Options {
            allow: vec![allow.fingerprint],
            notify_after: None,
            handshake_limit: NEVER,
            gap_after: NEVER,
            log: Some(log.reopen().unwrap()),
            say: Box::new(move |line| lines.lock().unwrap().push(line.into())),
        };
        change(&mut options);
        let listeners = server::bind(&[Ipv4Addr::LOCALHOST.into()], 0)
            .await
            .unwrap();
        let addr = listeners[0].local_addr().unwrap();
        tokio::spawn(async move { server::serve(listeners, &id, options).await });
        Self {
            addr,
            fingerprint,
            said,
            log,
        }
    }

    async fn tls(&self, phone: &Identity) -> TlsStream<TcpStream> {
        let config = client_config(phone, self.fingerprint).unwrap();
        let tcp = TcpStream::connect(self.addr).await.unwrap();
        let name = ServerName::try_from("jack-pilot").unwrap();
        let connecting = TlsConnector::from(config).connect(name, tcp);
        timeout(PATIENCE, connecting).await.unwrap().unwrap()
    }

    async fn connect(&self, phone: &Identity) -> Result<Socket, WsError> {
        let opening = client_async("ws://jack-pilot/", self.tls(phone).await);
        let (ws, _) = timeout(PATIENCE, opening).await.unwrap()?;
        Ok(ws)
    }

    fn log(&self) -> String {
        std::fs::read_to_string(self.log.path()).unwrap()
    }

    /// The log, once it contains `event`.
    async fn log_with(&self, event: &str) -> String {
        let wait = async {
            while !self.log().contains(event) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        };
        if timeout(PATIENCE, wait).await.is_err() {
            panic!("no {event:?} in the log:\n{}", self.log());
        }
        self.log()
    }
}

async fn next(ws: &mut Socket) -> Message {
    let message = timeout(PATIENCE, ws.next()).await.unwrap();
    message.unwrap().unwrap()
}

async fn next_json(ws: &mut Socket) -> Value {
    serde_json::from_str(next(ws).await.to_text().unwrap()).unwrap()
}

async fn assert_echo(ws: &mut Socket, text: &str) {
    ws.send(text.into()).await.unwrap();
    assert_eq!(next_json(ws).await["msg"], text);
}

async fn assert_closed_as_too_large(ws: &mut Socket) {
    match next(ws).await {
        Message::Close(Some(frame)) => assert_eq!(frame.code, CloseCode::Size),
        other => panic!("expected a close, got {} bytes", other.len()),
    }
}

fn identity() -> Identity {
    Identity::generate().unwrap()
}

fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    now.as_millis() as u64
}

#[tokio::test]
async fn allowed_key_gets_its_echo_with_a_timestamp() {
    let phone = identity();
    let server = TestServer::start(&phone, |_| {}).await;
    let mut ws = server.connect(&phone).await.unwrap();

    let before = now_ms();
    ws.send("hello \"Mac\"".into()).await.unwrap();
    let echo = next_json(&mut ws).await;
    let ts = echo["ts"].as_u64().unwrap();
    assert!((before..=now_ms()).contains(&ts));
    assert_eq!(
        echo,
        json!({"type": "frame", "seq": 1, "ts": ts, "msg": "hello \"Mac\""})
    );
}

#[tokio::test]
async fn unknown_key_is_refused_and_reported() {
    let (phone, stranger) = (identity(), identity());
    let server = TestServer::start(&phone, |_| {}).await;
    assert!(server.connect(&stranger).await.is_err());

    let log = server.log_with("refused").await;
    let fingerprint = stranger.fingerprint;
    assert!(log.contains(&fingerprint.short()));
    assert!(!log.contains("connect"));
    // In full for the person, who needs it for --allow, but not in the file.
    assert!(!log.contains(&fingerprint.to_string()));
    let said = server.said.lock().unwrap().join("\n");
    let hint = said.lines().find(|l| l.contains("--allow")).unwrap();
    assert!(hint.ends_with(&format!("--allow {fingerprint}")));
    assert!(hint.contains("first compare"));
    assert!(said.contains(&fingerprint.short()));

    // One refusal changes nothing for the phone that is allowed.
    drop(said);
    assert_echo(&mut server.connect(&phone).await.unwrap(), "still here").await;
}

#[tokio::test]
async fn event_is_sent_once_after_the_delay() {
    let phone = identity();
    let delay = Duration::from_millis(300);
    let server = TestServer::start(&phone, |o| o.notify_after = Some(delay)).await;
    let start = std::time::Instant::now();
    let mut ws = server.connect(&phone).await.unwrap();
    assert_eq!(next(&mut ws).await, r#"{"type":"spike_event"}"#.into());
    assert!(start.elapsed() >= delay);

    assert!(timeout(delay * 2, ws.next()).await.is_err());
    assert_echo(&mut ws, "after the event").await;
}

#[tokio::test]
async fn log_has_events_but_no_contents() {
    let phone = identity();
    let gap = Duration::from_millis(200);
    let server = TestServer::start(&phone, |o| o.gap_after = gap).await;
    let mut ws = server.connect(&phone).await.unwrap();
    server.log_with("gap_start").await;
    ws.send(Message::Ping("ping-data".into())).await.unwrap();
    assert_eq!(next(&mut ws).await, Message::Pong("ping-data".into()));
    assert_echo(&mut ws, "private-words").await;
    ws.close(None).await.unwrap();
    while timeout(PATIENCE, ws.next()).await.unwrap().is_some() {}

    let log = server.log_with("reason=closed").await;
    let short = phone.fingerprint.short();
    let mut from = 0;
    for event in ["connect", "gap_start", "gap_end", "ping", "disconnect"] {
        let line = format!(" {event} client={short}");
        from += log[from..].find(&line).expect(event) + line.len();
    }
    for line in log.lines() {
        let time = line.split(' ').next().unwrap();
        assert!(time.parse::<u64>().unwrap() <= now_ms());
    }
    for hidden in ["private-words", "ping-data", "127.0.0.1"] {
        assert!(!log.contains(hidden));
    }
    assert!(!log.contains(&phone.fingerprint.to_string()));
}

#[tokio::test]
async fn message_of_exactly_the_limit_is_echoed() {
    let phone = identity();
    let server = TestServer::start(&phone, |_| {}).await;
    let mut ws = server.connect(&phone).await.unwrap();
    assert_echo(&mut ws, &"x".repeat(MAX_CLIENT_FRAME)).await;
}

#[tokio::test]
async fn too_large_message_is_refused_before_its_data_arrives() {
    let phone = identity();
    let server = TestServer::start(&phone, |_| {}).await;
    let mut ws = server.connect(&phone).await.unwrap();
    // Only the header of a text message, so a server that waits for the data would never answer.
    let mut header = vec![0x81, 0xff];
    header.extend((MAX_CLIENT_FRAME as u64 + 1).to_be_bytes());
    header.extend([0; 4]);
    ws.get_mut().write_all(&header).await.unwrap();
    ws.get_mut().flush().await.unwrap();
    assert_closed_as_too_large(&mut ws).await;
    server.log_with("reason=too_large").await;
}

#[tokio::test]
async fn too_large_message_in_small_parts_is_refused() {
    let phone = identity();
    let server = TestServer::start(&phone, |_| {}).await;
    let mut ws = server.connect(&phone).await.unwrap();
    let part = "x".repeat(MAX_CLIENT_FRAME / 2 + 1);
    for (kind, last) in [(Data::Text, false), (Data::Continue, true)] {
        let frame = Frame::message(part.clone(), OpCode::Data(kind), last);
        ws.send(Message::Frame(frame)).await.unwrap();
    }
    assert_closed_as_too_large(&mut ws).await;
}

#[tokio::test]
async fn unfinished_handshakes_do_not_block_others() {
    let phone = identity();
    let server = TestServer::start(&phone, |_| {}).await;
    let mut silent = Vec::new();
    for _ in 0..20 {
        silent.push(TcpStream::connect(server.addr).await.unwrap());
    }
    let _no_websocket = server.tls(&phone).await;
    assert_echo(&mut server.connect(&phone).await.unwrap(), "hello").await;
}

#[tokio::test]
async fn unfinished_handshakes_are_dropped() {
    let phone = identity();
    let limit = Duration::from_secs(1);
    let server = TestServer::start(&phone, |o| o.handshake_limit = limit).await;
    let mut no_tls = TcpStream::connect(server.addr).await.unwrap();
    let mut no_websocket = server.tls(&phone).await;

    let ended = timeout(PATIENCE, no_tls.read(&mut [0; 16])).await;
    assert!(matches!(ended.unwrap(), Ok(0) | Err(_)));
    let ended = timeout(PATIENCE, no_websocket.read(&mut [0; 16])).await;
    assert!(matches!(ended.unwrap(), Ok(0) | Err(_)));
    server.log_with("tls_timeout").await;
    server.log_with("ws_timeout").await;
}

#[tokio::test]
async fn all_interfaces_are_refused() {
    for all in ["0.0.0.0", "::", "::ffff:0.0.0.0"] {
        let refusal = server::listen_addr(all).unwrap_err().to_string();
        assert!(refusal.contains("every network interface"), "{refusal}");
        // One good address must not get a bad one through.
        let addrs = [Ipv4Addr::LOCALHOST.into(), all.parse::<IpAddr>().unwrap()];
        assert!(server::bind(&addrs, 0).await.is_err());
    }
    assert!(server::listen_addr("localhost").is_err());
}

#[tokio::test]
async fn public_addresses_are_refused() {
    let public = [
        "192.0.2.10",
        "203.0.113.9",
        "100.63.255.255",
        "100.128.0.1",
        "172.32.0.1",
        "2001:db8::1",
        "::ffff:203.0.113.9",
        // Old or special forms that nobody needs here.
        "0.0.0.1",
        "255.255.255.255",
        "::10.0.0.1",
        "64:ff9b::a00:1",
        "fec0::1",
        "ff02::1",
    ];
    for ip in public {
        let refusal = server::listen_addr(ip).unwrap_err().to_string();
        assert!(refusal.contains("is a public address"), "{refusal}");
        // The same message, so it was refused and not just impossible to bind on this machine.
        let addrs = [Ipv4Addr::LOCALHOST.into(), ip.parse::<IpAddr>().unwrap()];
        let refusal = server::bind(&addrs, 0).await.unwrap_err().to_string();
        assert!(refusal.contains("is a public address"), "{refusal}");
    }
}

#[test]
fn private_addresses_are_allowed() {
    for ip in [
        "127.0.0.1",
        "10.0.0.1",
        "172.16.0.1",
        "192.168.77.1",
        "169.254.0.1",
        "100.64.0.1",
        "100.127.255.255",
        "::1",
        "fd00::1",
        "fe80::1",
        "::ffff:10.0.0.1",
    ] {
        let allowed = server::listen_addr(ip).unwrap();
        assert_eq!(allowed, ip.parse::<IpAddr>().unwrap());
    }
}
