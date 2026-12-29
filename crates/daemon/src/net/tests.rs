//! A real client against a real entrance, on this machine's loopback addresses.

use std::net::IpAddr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use futures_util::future::BoxFuture;
use futures_util::{SinkExt, StreamExt};
use jack_pilot_proto::tls::client_config;
use jack_pilot_proto::wire::{ControlEvent, ControlMessage};
use jack_pilot_proto::{Fingerprint, Identity, MAX_CLIENT_FRAME, MAX_DAEMON_FRAME};
use rustls::pki_types::ServerName;
use rustls::AlertDescription;
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::sleep;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::ORIGIN;
use tokio_tungstenite::tungstenite::protocol::frame::coding::{CloseCode, Data, OpCode};
use tokio_tungstenite::tungstenite::protocol::frame::Frame;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{client_async, client_async_with_config, WebSocketStream};

use super::conn::Server;
use super::listen::Door;
use super::*;
use crate::audit::Who;
use crate::control::{handle, Tests};
use crate::devices::{Device, Revoked};
use crate::session::{Manager, Settings, Times};
use crate::state::tests::{chmod, open, private_tempdir};

type Socket = WebSocketStream<TlsStream<TcpStream>>;

/// Only reached when something is broken.
const PATIENCE: Duration = Duration::from_secs(20);
const V4: &str = "127.0.0.1";
const V6: &str = "::1";

type Addresses = Arc<Mutex<std::io::Result<Vec<Present>>>>;

fn on_lan(addrs: &[&str]) -> Vec<Present> {
    let present = |addr: &&str| Present {
        interface: "lan0".into(),
        addr: addr.parse().unwrap(),
    };
    addrs.iter().map(present).collect()
}

struct Setup {
    dir: tempfile::TempDir,
    state: State,
    daemon: Fingerprint,
    phone: Identity,
    entrance: Entrance,
    /// What the fake source says.
    addresses: Addresses,
    log: Arc<Mutex<Vec<String>>>,
    /// How often a handler was started, and how many messages the echo got.
    calls: Arc<AtomicUsize>,
    messages: Arc<AtomicUsize>,
}

impl Setup {
    /// With a handler that sends everything back.
    async fn echo(change: impl FnOnce(&mut Options)) -> Self {
        let messages = Arc::new(AtomicUsize::new(0));
        let count = messages.clone();
        let echo = move |mut c: Connection| {
            let count = count.clone();
            async move {
                while let Some(text) = c.incoming.next().await {
                    count.fetch_add(1, Ordering::SeqCst);
                    if c.outgoing.send(text.to_string()).await.is_err() {
                        return;
                    }
                }
            }
        };
        let mut setup = Self::new(echo, change).await;
        setup.messages = messages;
        setup
    }

    async fn new<F, Fut>(handler: F, change: impl FnOnce(&mut Options)) -> Self
    where
        F: Fn(Connection) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        let dir = private_tempdir();
        let state = open(dir.path()).unwrap();
        let phone = Identity::generate().unwrap();
        let device = Device::new(phone.fingerprint, "Phone".into(), "alex".into());
        state.devices().add(device).unwrap();

        let calls = Arc::new(AtomicUsize::new(0));
        let count = calls.clone();
        let mut options = Options::new(state.config(), move |c| {
            count.fetch_add(1, Ordering::SeqCst);
            handler(c)
        });
        let addresses: Addresses = Arc::new(Mutex::new(Ok(on_lan(&[V4]))));
        let source = addresses.clone();
        options.source = Box::new(move || match &*source.lock().unwrap() {
            Ok(present) => Ok(present.clone()),
            Err(e) => Err(e.kind().into()),
        });
        options.listen.interfaces = vec!["lan0".into()];
        options.port = 0;
        options.limits.check_every = Duration::from_millis(20);
        let log = Arc::new(Mutex::new(Vec::new()));
        let lines = log.clone();
        options.log = Arc::new(move |line| lines.lock().unwrap().push(line.into()));
        change(&mut options);

        Self {
            daemon: state.identity().unwrap().fingerprint,
            entrance: Entrance::open(&state, options).await.unwrap(),
            dir,
            state,
            phone,
            addresses,
            log,
            calls,
            messages: Arc::default(),
        }
    }

    /// The first address the daemon listens on.
    fn addr(&self) -> SocketAddr {
        self.entrance.listening().borrow()[0]
    }

    /// Waits until it listens on exactly these.
    async fn listens_on(&self, addrs: &[&str]) -> Vec<SocketAddr> {
        let wanted: Vec<IpAddr> = addrs.iter().map(|a| a.parse().unwrap()).collect();
        let mut listening = self.entrance.listening();
        let there = listening.wait_for(|now| now.iter().map(SocketAddr::ip).eq(wanted.clone()));
        let there = timeout(PATIENCE, there).await.unwrap().unwrap();
        there.clone()
    }

    async fn tls(&self, key: &Identity) -> std::io::Result<TlsStream<TcpStream>> {
        self.tls_at(self.addr(), key).await
    }

    async fn tls_at(
        &self,
        addr: SocketAddr,
        key: &Identity,
    ) -> std::io::Result<TlsStream<TcpStream>> {
        let config = client_config(key, self.daemon).unwrap();
        let tcp = TcpStream::connect(addr).await?;
        let name = ServerName::try_from("jack-pilot").unwrap();
        let connecting = TlsConnector::from(config).connect(name, tcp);
        timeout(PATIENCE, connecting).await.unwrap()
    }

    /// That a connection fails would be too much to ask. While another test starts a process, that one has a
    /// copy of every open file for a moment, and a copy of a closed listener still takes connections. But
    /// nobody answers them with the daemon's key, and they end when the copy is gone.
    async fn does_not_serve(&self, addr: SocketAddr) {
        let opened = self.tls_at(addr, &self.phone).await;
        assert!(opened.is_err(), "the daemon still serves {addr}");
    }

    async fn connect_with(
        &self,
        key: &Identity,
        request: impl IntoClientRequest + Unpin,
    ) -> Result<Socket, WsError> {
        let tls = self.tls(key).await?;
        // As much as the protocol lets the daemon send.
        let config = WebSocketConfig::default().max_message_size(Some(MAX_DAEMON_FRAME));
        let opening = client_async_with_config(request, tls, Some(config));
        Ok(timeout(PATIENCE, opening).await.unwrap()?.0)
    }

    async fn control(&self) -> Socket {
        let request = "ws://jack-pilot/control";
        self.connect_with(&self.phone, request).await.unwrap()
    }

    fn log(&self) -> String {
        self.log.lock().unwrap().join("\n")
    }

    fn audit(&self) -> Vec<Value> {
        let log = std::fs::read_to_string(self.dir.path().join("audit.log")).unwrap();
        let parse = |line| serde_json::from_str(line).unwrap();
        log.lines().map(parse).collect()
    }

    fn calls(&self) -> usize {
        self.calls.load(Ordering::SeqCst)
    }
}

/// The handler of the real daemon, with sessions of its own. None can start, because it has no Jack.
fn daemon() -> impl Fn(Connection) -> BoxFuture<'static, ()> + Clone + Send + Sync + 'static {
    let dir = Arc::new(private_tempdir());
    let settings = Settings {
        jack: dir.path().join("jack"),
        guard: dir.path().join("guard"),
        times: Times::default(),
    };
    let manager = Manager::open(settings, &open(dir.path()).unwrap()).unwrap();
    move |connection| {
        let (manager, dir) = (manager.clone(), dir.clone());
        Box::pin(async move {
            handle(connection, manager, Tests::default(), None).await;
            drop(dir);
        })
    }
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    let wait = async {
        while !done() {
            sleep(Duration::from_millis(5)).await;
        }
    };
    if timeout(PATIENCE, wait).await.is_err() {
        panic!("never happened: {what}");
    }
}

/// The next message that is not a ping.
async fn next(ws: &mut Socket) -> Option<Result<Message, WsError>> {
    loop {
        match timeout(PATIENCE, ws.next()).await.unwrap() {
            Some(Ok(Message::Ping(_))) => {}
            other => return other,
        }
    }
}

async fn next_text(ws: &mut Socket) -> String {
    match next(ws).await {
        Some(Ok(Message::Text(text))) => text.to_string(),
        other => panic!("expected a text, got {other:?}"),
    }
}

async fn next_json(ws: &mut Socket) -> Value {
    serde_json::from_str(&next_text(ws).await).unwrap()
}

async fn assert_echo(ws: &mut Socket, text: &str) {
    ws.send(text.into()).await.unwrap();
    assert!(next_text(ws).await == text);
}

/// Reads up to the close frame.
async fn closed(ws: &mut Socket) -> (CloseCode, String) {
    loop {
        match next(ws).await {
            Some(Ok(Message::Close(Some(frame)))) => return (frame.code, frame.reason.to_string()),
            Some(Ok(_)) => {}
            other => panic!("expected a close frame, got {other:?}"),
        }
    }
}

/// Whether the other side ends this connection.
async fn is_ended(stream: &mut (impl AsyncReadExt + Unpin)) -> bool {
    let read = timeout(PATIENCE, stream.read(&mut [0; 16])).await;
    matches!(read.unwrap(), Ok(0) | Err(_))
}

#[tokio::test]
async fn a_paired_key_connects() {
    let setup = Setup::echo(|_| {}).await;
    let mut ws = setup.control().await;
    assert_echo(&mut ws, "hello").await;
    let session = "ws://jack-pilot/session/s-1";
    let mut session = setup.connect_with(&setup.phone, session).await.unwrap();
    assert_echo(&mut session, "hello again").await;

    assert_eq!(setup.calls(), 2);
    assert_eq!(setup.entrance.live().count(&setup.phone.fingerprint), 2);
    let audit = setup.audit();
    assert_eq!(audit.len(), 3);
    assert_eq!(audit[0]["action"], "log_created");
    assert_eq!(audit[1]["action"], "connected");
    assert_eq!(audit[1]["who"]["device"]["name"], "Phone");
    assert!(setup.state.devices().list()[0].last_seen.is_some());

    ws.close(None).await.unwrap();
    // The reply, which has no code because the client gave none.
    let reply = next(&mut ws).await.unwrap().unwrap();
    assert_eq!(reply, Message::Close(None));
    let live = setup.entrance.live();
    until("one is gone", || live.count(&setup.phone.fingerprint) == 1).await;
}

#[tokio::test]
async fn an_unknown_key_fails_and_no_handler_runs() {
    let setup = Setup::echo(|_| {}).await;
    let stranger = Identity::generate().unwrap();
    let request = "ws://jack-pilot/control";
    assert!(setup.connect_with(&stranger, request).await.is_err());

    until("an audit entry", || setup.audit().len() > 1).await;
    assert_eq!(setup.calls(), 0);
    let audit = setup.audit();
    assert_eq!(audit.len(), 2);
    assert_eq!(audit[0]["action"], "log_created");
    assert_eq!(audit[1]["action"], "refused_key");
    let log = setup.log();
    assert!(log.contains(&stranger.fingerprint.short()), "{log}");
    assert!(!log.contains(&stranger.fingerprint.to_string()), "{log}");

    // It changes nothing for the phone.
    assert_echo(&mut setup.control().await, "still here").await;
}

#[tokio::test]
async fn exposed_addresses_are_refused_at_start() {
    let dir = private_tempdir();
    let state = open(dir.path()).unwrap();
    for addr in ["0.0.0.0", "::", "::ffff:0.0.0.0", "203.0.113.9"] {
        let mut options = Options::new(state.config(), |_| async {});
        options.port = 0;
        options.listen.addresses = vec![V4.parse().unwrap(), addr.parse().unwrap()];
        let refused = Entrance::open(&state, options).await.err().unwrap();
        assert!(refused.to_string().contains("public"), "{refused}");
    }
}

#[tokio::test]
async fn an_exposed_address_on_an_interface_is_ignored() {
    let setup = Setup::echo(|_| {}).await;
    let all = on_lan(&["0.0.0.0", "::", "203.0.113.9", V4]);
    *setup.addresses.lock().unwrap() = Ok(all);
    sleep(Duration::from_millis(100)).await;
    setup.listens_on(&[V4]).await;
    assert!(!setup.log().contains("cannot listen"), "{}", setup.log());
}

#[tokio::test]
async fn a_later_address_gets_a_listener_without_a_restart() {
    let setup = Setup::echo(|o| {
        o.listen.interfaces.clear();
        o.listen.addresses = vec![V4.parse().unwrap(), V6.parse().unwrap()];
    })
    .await;
    let first = setup.listens_on(&[V4]).await[0];
    *setup.addresses.lock().unwrap() = Ok(on_lan(&[V4, V6]));
    let both = setup.listens_on(&[V4, V6]).await;
    assert_eq!(both[0], first, "the old listener stays");
    setup.tls_at(both[1], &setup.phone).await.unwrap();

    // It goes away and comes back.
    *setup.addresses.lock().unwrap() = Ok(on_lan(&[V4]));
    setup.listens_on(&[V4]).await;
    setup.does_not_serve(both[1]).await;
    *setup.addresses.lock().unwrap() = Ok(on_lan(&[V4, V6]));
    let again = setup.listens_on(&[V4, V6]).await;
    setup.tls_at(again[1], &setup.phone).await.unwrap();
}

#[tokio::test]
async fn no_address_yet_is_not_an_error() {
    let setup = Setup::echo(|o| {
        o.source = Box::new(|| Ok(Vec::new()));
    })
    .await;
    assert!(setup.entrance.listening().borrow().is_empty());
}

#[tokio::test]
async fn one_bad_address_does_not_stop_the_others() {
    let setup = Setup::echo(|_| {}).await;
    // Private, but not on this machine, whatever the source says.
    *setup.addresses.lock().unwrap() = Ok(on_lan(&["10.255.255.254", V6]));
    setup.listens_on(&[V6]).await;
    sleep(Duration::from_millis(200)).await;
    let log = setup.log();
    let failed = log.matches("cannot listen on 10.255.255.254").count();
    assert_eq!(failed, 1, "logged once and not in each round: {log}");

    // An error of the source is no reason to stop listening.
    *setup.addresses.lock().unwrap() = Err(std::io::ErrorKind::Other.into());
    until("the error is logged", || {
        setup.log().contains("cannot list")
    })
    .await;
    setup.listens_on(&[V6]).await;
    assert_echo(&mut setup.control().await, "hello").await;
}

#[tokio::test]
async fn a_changed_address_reaches_connected_devices() {
    let setup = Setup::new(daemon(), |_| {}).await;
    let old = setup.addr();
    let mut ws = setup.control().await;
    let hello = json!({"type": "hello", "proto": 1, "client": "test"});
    ws.send(hello.to_string().into()).await.unwrap();
    assert_eq!(
        next_json(&mut ws).await,
        json!({"type": "ready", "proto": 1})
    );
    let addresses = |addr: &str| {
        let addrs = vec![addr.parse().unwrap()];
        ControlMessage::Event(ControlEvent::Addresses { addrs })
    };
    let first: ControlMessage = serde_json::from_str(&next_text(&mut ws).await).unwrap();
    assert_eq!(first, addresses(V4));

    *setup.addresses.lock().unwrap() = Ok(on_lan(&[V6]));
    let second: ControlMessage = serde_json::from_str(&next_text(&mut ws).await).unwrap();
    assert_eq!(second, addresses(V6));
    setup.listens_on(&[V6]).await;
    setup.does_not_serve(old).await;
    setup.control().await;

    // Stopping is not a change of the addresses.
    setup.entrance.close().await;
    match next(&mut ws).await {
        Some(Ok(Message::Close(Some(frame)))) => assert_eq!(frame.code, CloseCode::Away),
        other => panic!("expected a close frame, got {other:?}"),
    }
}

#[tokio::test]
async fn the_greeting_refuses_what_the_protocol_says() {
    let setup = Setup::new(daemon(), |_| {}).await;
    let hello = |proto| json!({"type": "hello", "proto": proto, "client": "test"}).to_string();
    // In another version the last event can be named in another way.
    let odd = |proto| hello(proto).replace('}', r#","last_event":"e-1"}"#);
    for (path, first, code) in [
        ("control", hello(2), "proto_mismatch"),
        ("control", odd(2), "proto_mismatch"),
        ("control", odd(1), "bad_frame"),
        ("control", "{}".into(), "bad_frame"),
        ("control", "not JSON".into(), "bad_frame"),
        ("session/s-1", hello(2), "proto_mismatch"),
        ("session/s-1", "[]".into(), "bad_frame"),
        ("session/s-1", hello(1), "no_such_session"),
    ] {
        let request = format!("ws://jack-pilot/{path}");
        let mut ws = setup.connect_with(&setup.phone, request).await.unwrap();
        ws.send(first.into()).await.unwrap();
        let error = next_json(&mut ws).await;
        assert_eq!(
            (&error["type"], &error["code"]),
            (&json!("error"), &json!(code))
        );
        assert_eq!(closed(&mut ws).await.0, CloseCode::Normal);
    }
    // A binary message is a bad one, too.
    let mut ws = setup.control().await;
    ws.send(Message::Binary(hello(1).into())).await.unwrap();
    assert_eq!(next_json(&mut ws).await["code"], "bad_frame");
}

async fn assert_too_large(ws: &mut Socket) {
    assert_eq!(next_json(ws).await["code"], "too_large");
    assert_eq!(closed(ws).await, (CloseCode::Size, "too_large".into()));
}

#[tokio::test]
async fn a_message_over_the_limit_closes_with_too_large() {
    let setup = Setup::echo(|_| {}).await;
    let mut ws = setup.control().await;
    assert_echo(&mut ws, &"x".repeat(MAX_CLIENT_FRAME)).await;
    // More than the buffers on the way can hold, so the client is still sending when it is refused.
    let (mut sink, stream) = ws.split();
    let big = "x".repeat(8 * MAX_CLIENT_FRAME);
    let sending = tokio::spawn(async move {
        let _ = sink.send(big.into()).await;
        sink
    });
    let mut stream = stream;
    let mut got = Vec::new();
    while let Some(Ok(message)) = timeout(PATIENCE, stream.next()).await.unwrap() {
        got.push(message);
    }
    drop(sending);
    assert!(
        matches!(&got[..], [Message::Text(e), Message::Close(Some(c))]
            if e.contains("too_large") && c.code == CloseCode::Size && c.reason == "too_large"),
        "{got:?}"
    );
    assert_eq!(setup.messages.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn the_limit_counts_before_the_data_arrives_and_for_fragments() {
    let setup = Setup::echo(|_| {}).await;
    let mut ws = setup.control().await;
    // Only the header of a text message, so a daemon that waits for the data would never answer.
    let mut header = vec![0x81, 0xff];
    header.extend((MAX_CLIENT_FRAME as u64 + 1).to_be_bytes());
    header.extend([0; 4]);
    ws.get_mut().write_all(&header).await.unwrap();
    ws.get_mut().flush().await.unwrap();
    assert_too_large(&mut ws).await;

    let mut ws = setup.control().await;
    let part = "x".repeat(MAX_CLIENT_FRAME / 16);
    for n in 0..17 {
        let kind = if n == 0 { Data::Text } else { Data::Continue };
        let frame = Frame::message(part.clone(), OpCode::Data(kind), false);
        ws.send(Message::Frame(frame)).await.unwrap();
    }
    assert_too_large(&mut ws).await;
    assert_eq!(setup.messages.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn other_paths_and_browsers_are_refused() {
    let setup = Setup::echo(|_| {}).await;
    let long = format!("/session/{}", "a".repeat(65));
    for path in [
        "/",
        "/pair",
        "/control/",
        "/control?x=1",
        "/Control",
        "/session/",
        "/session/a/b",
        "/session/a%2Fb",
        "/session/..",
        &long,
    ] {
        let request = format!("ws://jack-pilot{path}");
        match setup.connect_with(&setup.phone, request).await {
            Err(WsError::Http(response)) => assert_eq!(response.status(), 404, "{path}"),
            other => panic!("{path}: {:?}", other.map(drop)),
        }
    }
    let mut request = "ws://jack-pilot/control".into_client_request().unwrap();
    let origin = "https://shop-api.example".parse().unwrap();
    request.headers_mut().insert(ORIGIN, origin);
    match setup.connect_with(&setup.phone, request).await {
        Err(WsError::Http(response)) => assert_eq!(response.status(), 403),
        other => panic!("{:?}", other.map(drop)),
    }
    assert_eq!(setup.calls(), 0);

    let longest = format!("ws://jack-pilot/session/{}", "a".repeat(64));
    setup.connect_with(&setup.phone, longest).await.unwrap();
}

#[tokio::test]
async fn one_stranger_cannot_take_all_places() {
    let setup = Setup::echo(|o| {
        o.limits.unfinished_per_address = 2;
        // Longer than this test takes.
        o.limits.handshake = Duration::from_secs(600);
    })
    .await;
    *setup.addresses.lock().unwrap() = Ok(on_lan(&[V4, V6]));
    let addrs = setup.listens_on(&[V4, V6]).await;
    let mut silent = [
        TcpStream::connect(addrs[0]).await.unwrap(),
        TcpStream::connect(addrs[0]).await.unwrap(),
    ];
    let mut third = TcpStream::connect(addrs[0]).await.unwrap();
    assert!(is_ended(&mut third).await);
    // From another address there is still room.
    setup.tls_at(addrs[1], &setup.phone).await.unwrap();

    // A place that gets free can be used again.
    silent[0].shutdown().await.unwrap();
    assert!(is_ended(&mut silent[0]).await);
    assert_echo(&mut setup.control().await, "hello").await;
}

#[tokio::test]
async fn the_places_have_a_limit_in_all() {
    let setup = Setup::echo(|o| {
        o.limits.unfinished = 3;
        o.limits.unfinished_per_address = 2;
        o.limits.handshake = Duration::from_secs(600);
    })
    .await;
    *setup.addresses.lock().unwrap() = Ok(on_lan(&[V4, V6]));
    let addrs = setup.listens_on(&[V4, V6]).await;
    let mut silent = Vec::new();
    for addr in [addrs[0], addrs[0], addrs[1]] {
        silent.push(TcpStream::connect(addr).await.unwrap());
        // Two listeners do not accept in the order of the connects.
        sleep(Duration::from_millis(50)).await;
    }
    let mut fourth = TcpStream::connect(addrs[1]).await.unwrap();
    assert!(is_ended(&mut fourth).await);
}

#[tokio::test]
async fn tls_and_upgrade_share_one_time_limit() {
    let limit = Duration::from_millis(600);
    let setup = Setup::echo(|o| o.limits.handshake = limit).await;
    let mut no_tls = TcpStream::connect(setup.addr()).await.unwrap();
    assert!(is_ended(&mut no_tls).await);

    // TLS takes most of the time, and what is left is all there is for the upgrade.
    let start = Instant::now();
    let tcp = TcpStream::connect(setup.addr()).await.unwrap();
    sleep(limit * 2 / 3).await;
    let config = client_config(&setup.phone, setup.daemon).unwrap();
    let name = ServerName::try_from("jack-pilot").unwrap();
    let mut no_upgrade = TlsConnector::from(config).connect(name, tcp).await.unwrap();
    assert!(is_ended(&mut no_upgrade).await);
    let took = start.elapsed();
    assert!(took < limit * 3 / 2, "{took:?}");
    assert_eq!(setup.calls(), 0);
}

#[tokio::test]
async fn a_device_removed_during_its_handshake_does_not_stay() {
    let setup = Setup::echo(|_| {}).await;
    let tls = setup.tls(&setup.phone).await.unwrap();
    // The daemon has let the key in when it has answered something.
    sleep(Duration::from_millis(200)).await;
    setup
        .state
        .devices()
        .remove(&setup.phone.fingerprint)
        .unwrap();
    let (mut ws, _) = client_async("ws://jack-pilot/control", tls).await.unwrap();
    assert_eq!(closed(&mut ws).await.0, CloseCode::Policy);
    assert_eq!(setup.calls(), 0);
    let audit = setup.audit();
    assert_eq!(audit.len(), 1);
    assert_eq!(audit[0]["action"], "log_created");
}

#[tokio::test]
async fn revoking_closes_all_connections_of_a_device() {
    // A handler that is slower than the client, so that messages wait.
    let handled = Arc::new(AtomicUsize::new(0));
    let count = handled.clone();
    let slow = move |mut c: Connection| {
        let count = count.clone();
        async move {
            while c.incoming.next().await.is_some() {
                count.fetch_add(1, Ordering::SeqCst);
                sleep(Duration::from_millis(300)).await;
            }
        }
    };
    let setup = Setup::new(slow, |_| {}).await;
    let other = Identity::generate().unwrap();
    let device = Device::new(other.fingerprint, "Tablet".into(), "alex".into());
    setup.state.devices().add(device).unwrap();
    let request = "ws://jack-pilot/control";
    let mut other = setup.connect_with(&other, request).await.unwrap();

    let mut connections = [setup.control().await, setup.control().await];
    for ws in &mut connections {
        for _ in 0..5 {
            ws.send("work".into()).await.unwrap();
        }
    }
    until("both have started", || handled.load(Ordering::SeqCst) == 2).await;

    let phone = setup.phone.fingerprint;
    setup.state.devices().remove(&phone).unwrap();
    assert_eq!(setup.entrance.live().close(&phone), 2);
    assert_eq!(setup.entrance.live().count(&phone), 0);
    for ws in &mut connections {
        assert_eq!(closed(ws).await.0, CloseCode::Policy);
    }
    sleep(Duration::from_millis(500)).await;
    let handled = handled.load(Ordering::SeqCst);
    assert_eq!(handled, 2, "what was waiting is not handled any more");
    assert!(setup.connect_with(&setup.phone, request).await.is_err());

    other
        .send(Message::Ping("still here".into()))
        .await
        .unwrap();
    let pong = next(&mut other).await.unwrap().unwrap();
    assert_eq!(pong, Message::Pong("still here".into()));
}

#[tokio::test]
async fn a_revoked_device_that_does_not_answer_is_cut_off_too() {
    let setup = Setup::echo(|_| {}).await;
    // It never reads again, so it never sees that it should close its side.
    let _ws = setup.control().await;
    until("it is connected", || setup.log().contains(" connected")).await;
    let phone = setup.phone.fingerprint;
    setup.state.devices().remove(&phone).unwrap();
    let begin = Instant::now();
    assert_eq!(setup.entrance.live().close(&phone), 1);
    until("it is gone", || setup.log().contains("disconnected")).await;
    assert!(begin.elapsed() < Duration::from_secs(1));
}

#[tokio::test]
async fn devices_are_recorded_and_refused_before_their_connections_close() {
    let setup = Setup::echo(|_| {}).await;
    let mut ws = setup.control().await;
    assert_echo(&mut ws, "hello").await;
    let (devices, audit) = (setup.state.devices(), setup.state.audit());
    let (live, phone) = (setup.entrance.live(), setup.phone.fingerprint);
    let mut asked = false;
    let revoked = devices.revoke(&phone, Who::ThisMachine, &audit, Some(&live), |saved| {
        asked = true;
        assert!(saved.is_ok());
        assert_eq!(setup.audit().last().unwrap()["action"], "revoked");
        assert!(!devices.allows(&phone));
        assert_eq!(live.count(&phone), 1, "it is still open");
    });
    assert!(asked);
    assert!(matches!(
        revoked,
        Revoked::Done {
            closed: 1,
            saved: Ok(())
        }
    ));
    assert_eq!(closed(&mut ws).await.0, CloseCode::Policy);

    // What it asked for before that and what only now has its turn.
    let other = Fingerprint([7; 32]);
    let device = Device::new(other, "Tablet".into(), "alex".into());
    devices.add(device).unwrap();
    let gone = Device::new(phone, "Phone".into(), "alex".into());
    let revoked = devices.revoke(&other, Who::device(&gone), &audit, Some(&live), |_| {});
    assert!(matches!(revoked, Revoked::AskerNotPaired));
    assert!(devices.allows(&other));
}

#[tokio::test]
async fn a_handler_that_notices_the_removal_first_closes_it_as_revoked() {
    let once = |mut c: Connection| async move { drop(c.incoming.next().await) };
    let setup = Setup::new(once, |_| {}).await;
    let mut ws = setup.control().await;
    let phone = setup.phone.fingerprint;
    setup.state.devices().remove(&phone).unwrap();
    ws.send("work".into()).await.unwrap();
    let end = (CloseCode::Policy, "not paired".to_string());
    assert_eq!(closed(&mut ws).await, end);
}

/// The alert in place of the daemon's first word.
async fn alert(setup: &Setup, key: &Identity) -> AlertDescription {
    // With TLS 1.3 the client can finish its side first.
    let refused = match setup.tls(key).await {
        Ok(mut tls) => timeout(PATIENCE, tls.read(&mut [0; 16])).await.unwrap(),
        Err(e) => Err(e),
    };
    let e = refused.expect_err("nobody gets in");
    match e.get_ref().and_then(|e| e.downcast_ref()) {
        Some(rustls::Error::AlertReceived(alert)) => *alert,
        _ => panic!("no alert: {e:?}"),
    }
}

#[tokio::test]
async fn devices_an_internal_error_is_no_removal() {
    let setup = Setup::echo(|_| {}).await;
    let removed = Identity::generate().unwrap();
    let device = Device::new(removed.fingerprint, "Tablet".into(), "alex".into());
    setup.state.devices().add(device).unwrap();
    setup.state.devices().remove(&removed.fingerprint).unwrap();
    assert_eq!(
        alert(&setup, &removed).await,
        AlertDescription::AccessDenied
    );
    until("the removed one is recorded", || setup.audit().len() == 2).await;
    assert_eq!(setup.audit()[1]["action"], "refused_key");

    setup.state.devices().poison();
    let told = alert(&setup, &setup.phone).await;
    assert_eq!(told, AlertDescription::HandshakeFailure);
    let cannot = "the list of devices cannot be used";
    until("the Mac's log says it", || setup.log().contains(cannot)).await;

    // A connection whose handshake was over just before the error.
    let log = setup.log.clone();
    let log: Log = Arc::new(move |line| log.lock().unwrap().push(line.into()));
    let (strangers, clerk) = Strangers::new(5, setup.state.audit(), log.clone());
    let calls = setup.calls.clone();
    let server = Arc::new(Server {
        tls: server_config(&setup.state.identity().unwrap(), |_| true)
            .unwrap()
            .into(),
        devices: setup.state.devices(),
        audit: setup.state.audit(),
        handler: Arc::new(move |_| {
            calls.fetch_add(1, Ordering::SeqCst);
            Box::pin(async {})
        }),
        limits: Limits::default(),
        log,
        live: Live::default(),
        slots: Slots::new(1, 1),
        strangers: strangers.clone(),
        listening: setup.entrance.listening(),
        running: watch::Sender::new(0),
    });
    let listener = TcpListener::bind((V4, 0)).await.unwrap();
    let addr = listener.local_addr().unwrap();
    let serving = tokio::spawn(async move {
        let (tcp, from) = listener.accept().await.unwrap();
        let slot = server.slots.take(from.ip()).unwrap();
        server.client(tcp, slot).await;
    });
    let tls = setup.tls_at(addr, &setup.phone).await.unwrap();
    let opening = client_async("ws://jack-pilot/control", tls);
    let mut ws = timeout(PATIENCE, opening).await.unwrap().unwrap().0;
    assert_eq!(closed(&mut ws).await, (CloseCode::Error, String::new()));
    timeout(PATIENCE, serving).await.unwrap().unwrap();
    strangers.stop();
    clerk.run(Duration::from_secs(3600)).await;

    assert_eq!(setup.calls(), 0);
    let log = setup.log();
    assert_eq!(log.matches(cannot).count(), 2, "{log}");
    assert!(!log.contains("Revoked"), "{log}");
    assert!(!log.contains("refused a connection"), "{log}");
    assert_eq!(log.matches("refused an unknown key").count(), 1, "{log}");
    assert_eq!(setup.audit().len(), 2, "it is no attempt of a stranger");
}

#[tokio::test]
async fn too_many_connections_of_one_device_close_the_oldest() {
    let setup = Setup::echo(|o| o.limits.per_device = 2).await;
    let mut first = setup.control().await;
    let mut second = setup.control().await;
    assert_echo(&mut second, "hello").await;
    let mut third = setup.control().await;
    assert_eq!(closed(&mut first).await.0, CloseCode::Policy);
    assert_echo(&mut second, "hello").await;
    assert_echo(&mut third, "hello").await;
}

#[tokio::test]
async fn a_client_that_answers_no_pings_is_dropped() {
    let every = Duration::from_millis(200);
    let setup = Setup::echo(|o| o.limits.ping_every = every).await;
    let (live, phone) = (setup.entrance.live(), setup.phone.fingerprint);

    // The test client answers pings only while it reads.
    let mut reading = setup.control().await;
    let reader = tokio::spawn(async move { while reading.next().await.is_some() {} });
    let start = Instant::now();
    let mut silent = setup.control().await;
    until("both are there", || live.count(&phone) == 2).await;
    until("one is dropped", || live.count(&phone) == 1).await;
    let took = start.elapsed();
    assert!(
        took >= every * 5 / 2,
        "two missed replies, not one: {took:?}"
    );
    assert!(!reader.is_finished());

    let mut pings = 0;
    while let Some(Ok(message)) = timeout(PATIENCE, silent.next()).await.unwrap() {
        assert!(message.is_ping());
        pings += 1;
    }
    assert_eq!(pings, 2);
}

#[tokio::test]
async fn a_full_queue_closes_only_that_connection() {
    let sent = Arc::new(AtomicUsize::new(0));
    let count = sent.clone();
    let flood = move |mut c: Connection| {
        let count = count.clone();
        async move {
            if c.path == Path::Control {
                while let Some(text) = c.incoming.next().await {
                    let _ = c.outgoing.send(text.to_string()).await;
                }
                return;
            }
            // The session "wait" waits for room, any other does not.
            let wait = c.path == Path::Session("wait".into());
            loop {
                let text = "x".repeat(1 << 20);
                let queued = if wait {
                    c.outgoing.send(text).await
                } else {
                    c.outgoing.try_send(text)
                };
                if queued.is_err() {
                    return;
                }
                count.fetch_add(1, Ordering::SeqCst);
                tokio::task::yield_now().await;
            }
        }
    };
    let setup = Setup::new(flood, |o| {
        o.limits.queue = 4 << 20;
        o.limits.stall = Duration::from_millis(500);
        o.limits.linger = Duration::from_millis(200);
    })
    .await;
    let mut good = setup.control().await;
    let (live, phone) = (setup.entrance.live(), setup.phone.fingerprint);
    for session in ["wait", "no-wait"] {
        sent.store(0, Ordering::SeqCst);
        let request = format!("ws://jack-pilot/session/{session}");
        // It never reads.
        let _slow = setup.connect_with(&setup.phone, request).await.unwrap();
        assert_echo(&mut good, "hello").await;
        until("the slow one is dropped", || live.count(&phone) == 1).await;
        // The buffers of the system on the way take a few more.
        let sent = sent.load(Ordering::SeqCst);
        assert!(sent < 32, "{session}: {sent} MiB");
        assert_echo(&mut good, "still here").await;
    }
}

/// One frame from a client, with a mask of zeros, which leaves the data as it is.
fn raw_frame(first_byte: u8, data: &[u8]) -> Vec<u8> {
    let mut frame = vec![first_byte, 0x80 | data.len() as u8, 0, 0, 0, 0];
    frame.extend(data);
    frame
}

/// About 64 KiB of the longest pings there are.
fn many_pings() -> Vec<u8> {
    raw_frame(0x89, &[b'p'; 125]).repeat(500)
}

/// Sends the same bytes again and again, without ever reading, until the daemon closes.
async fn flood(mut ws: Socket, bytes: Vec<u8>) {
    while ws.get_mut().write_all(&bytes).await.is_ok() {}
}

#[tokio::test]
async fn a_client_that_floods_pings_and_takes_nothing_is_closed() {
    let stall = Duration::from_millis(500);
    // The pings of the daemon come much too late to end this.
    let setup = Setup::echo(|o| o.limits.stall = stall).await;
    let (live, phone) = (setup.entrance.live(), setup.phone.fingerprint);
    let mut good = setup.control().await;
    let start = Instant::now();
    let flooding = tokio::spawn(flood(setup.control().await, many_pings()));
    assert_echo(&mut good, "hello").await;
    assert_eq!(live.count(&phone), 2);
    let closed = timeout(Duration::from_secs(5), flooding).await;
    assert!(
        closed.is_ok(),
        "it still floods after {:?}",
        start.elapsed()
    );
    assert!(start.elapsed() >= stall);
    until("it is gone from the list", || live.count(&phone) == 1).await;
    assert_echo(&mut good, "still here").await;
}

#[tokio::test]
async fn replies_to_pings_do_not_pile_up() {
    // It must not be closed here, so that what has piled up can be counted.
    let setup = Setup::echo(|o| o.limits.stall = Duration::from_secs(600)).await;
    let mut ws = setup.control().await;
    let pings = many_pings();
    let mut sent = 0;
    while sent < 48 << 20 {
        let writing = ws.get_mut().write_all(&pings);
        timeout(PATIENCE, writing).await.unwrap().unwrap();
        sent += pings.len();
    }
    // Now read everything that was kept.
    let mut kept = 0;
    while let Ok(message) = timeout(Duration::from_secs(1), ws.next()).await {
        kept += message.unwrap().unwrap().len();
    }
    // The client has caught up, and nothing is wrong with the connection. The last replies can still
    // come before the echo.
    ws.send("hello".into()).await.unwrap();
    loop {
        match next(&mut ws).await {
            Some(Ok(Message::Pong(data))) => kept += data.len(),
            Some(Ok(Message::Text(text))) => break assert_eq!(text, "hello"),
            other => panic!("expected the echo, got {other:?}"),
        }
    }
    // Most of this was in the buffers of the system.
    assert!(kept < 16 << 20, "{kept} bytes of replies to {sent} bytes");
}

#[tokio::test]
async fn a_message_without_an_end_does_not_hold_up_the_pings() {
    let every = Duration::from_millis(100);
    let setup = Setup::echo(|o| o.limits.ping_every = every).await;
    let mut ws = setup.control().await;
    let start = raw_frame(0x01, b"");
    ws.get_mut().write_all(&start).await.unwrap();
    let endless = raw_frame(0x00, b"").repeat(10_000);
    // Below the WebSocket library, which would answer the pings.
    let (mut from, mut to) = tokio::io::split(ws.into_inner());
    let flooding = async { while to.write_all(&endless).await.is_ok() {} };
    let mut got = Vec::new();
    let reading = async { while matches!(from.read_buf(&mut got).await, Ok(1..)) {} };
    let both = async { tokio::join!(flooding, reading) };
    assert!(timeout(PATIENCE, both).await.is_ok(), "it still floods");
    // Two pings without an answer, and then the end without a goodbye. The system may drop the second one
    // when the connection breaks off.
    let ping = [0x89, 0];
    assert!(got == ping || got == ping.repeat(2), "{got:x?}");
}

#[tokio::test]
async fn a_client_that_floods_a_busy_handler_is_stopped() {
    let stuck = |c: Connection| async move {
        let _keep = c;
        std::future::pending::<()>().await;
    };
    let setup = Setup::new(stuck, |o| {
        o.limits.stall = Duration::from_millis(300);
        o.limits.stop = Duration::from_millis(300);
    })
    .await;
    let mut ws = setup.control().await;
    for _ in 0..100 {
        if ws.send("work".into()).await.is_err() {
            break;
        }
    }
    let end = closed(&mut ws).await;
    assert_eq!(end, (CloseCode::Again, "too slow".into()));
    // A handler that never ends does not keep the daemon from stopping.
    timeout(PATIENCE, setup.entrance.close()).await.unwrap();
}

#[tokio::test]
async fn long_messages_arrive_whole() {
    let send = |c: Connection| async move {
        let max = "ü".repeat(MAX_DAEMON_FRAME / 2);
        assert_eq!(
            c.outgoing.send(format!("{max}x")).await,
            Err(SendError::TooLarge)
        );
        c.outgoing.send(max).await.unwrap();
        c.outgoing.send(String::new()).await.unwrap();
        c.outgoing.send("last".into()).await.unwrap();
    };
    // Pings have to fit in between.
    let setup = Setup::new(send, |o| o.limits.ping_every = Duration::from_millis(5)).await;
    let mut ws = setup.control().await;
    let max = next_text(&mut ws).await;
    assert!(max.len() == MAX_DAEMON_FRAME && max.chars().all(|c| c == 'ü'));
    assert_eq!(next_text(&mut ws).await, "");
    assert_eq!(next_text(&mut ws).await, "last");
    assert_eq!(closed(&mut ws).await.0, CloseCode::Normal);
}

#[tokio::test]
async fn refused_keys_are_recorded_only_a_few_times() {
    let setup = Setup::echo(|_| {}).await;
    let mut last = None;
    for _ in 0..20 {
        let stranger = Identity::generate().unwrap();
        let mut tls = setup.tls(&stranger).await.unwrap();
        assert!(is_ended(&mut tls).await);
        last = Some(stranger.fingerprint);
        // And something that is not even TLS.
        let mut tcp = TcpStream::connect(setup.addr()).await.unwrap();
        tcp.write_all(b"GET / HTTP/1.1\r\n\r\n").await.unwrap();
        while tcp.read(&mut [0; 64]).await.is_ok_and(|n| n > 0) {}
    }
    let (dir, log) = (setup.dir, setup.log);
    setup.entrance.close().await;

    let audit = std::fs::read_to_string(dir.path().join("audit.log")).unwrap();
    let audit: Vec<Value> = audit
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert_eq!(audit.len(), 7);
    assert_eq!(audit[0]["action"], "log_created");
    let refused = &audit[1..6];
    assert!(refused.iter().all(|entry| entry["action"] == "refused_key"));
    let left_out = json!({
        "ts": audit[6]["ts"],
        "who": "this machine",
        "action": "refused_keys_left_out",
        "count": 15,
        "last": last.unwrap().short(),
    });
    assert_eq!(audit[6], left_out);

    let log = log.lock().unwrap().join("\n");
    assert_eq!(log.matches("refused an unknown key").count(), 5, "{log}");
    assert_eq!(log.matches("TLS handshake failed").count(), 5, "{log}");
    assert!(log.contains("refused 15 more connections"), "{log}");
    let mut refused = log.lines().filter(|line| line.starts_with("refused"));
    assert!(refused.all(|line| !line.contains(V4)), "{log}");
}

#[tokio::test]
async fn refusals_are_recorded_again_after_a_while() {
    let setup = Setup::echo(|o| {
        o.limits.refusals = 1;
        o.limits.refusals_window = Duration::from_millis(300);
    })
    .await;
    let stranger = Identity::generate().unwrap();
    let count = |action: &str| {
        let audit = setup.audit();
        let same = |entry: &&Value| entry["action"] == action;
        audit.iter().filter(same).count()
    };
    let deadline = Instant::now() + PATIENCE;
    while count("refused_key") < 3 || count("refused_keys_left_out") < 2 {
        assert!(Instant::now() < deadline, "{:?}", setup.audit());
        let mut tls = setup.tls(&stranger).await.unwrap();
        assert!(is_ended(&mut tls).await);
    }
}

#[tokio::test]
async fn a_connection_that_cannot_be_recorded_is_closed() {
    let setup = Setup::echo(|_| {}).await;
    let path = setup.dir.path().join("audit.log");
    // The log refuses to work when others may read it.
    chmod(&path, 0o644);
    let mut ws = setup.control().await;
    match next(&mut ws).await {
        Some(Ok(Message::Close(Some(frame)))) => {
            assert_eq!(frame.code, CloseCode::Error);
            assert_eq!(frame.reason, "", "no path or reason goes to the client");
        }
        other => panic!("expected a close frame, got {other:?}"),
    }
    assert_eq!(setup.calls(), 0);
    assert!(setup.log().contains("cannot record it"), "{}", setup.log());

    chmod(&path, 0o600);
    assert_echo(&mut setup.control().await, "hello").await;
}

#[tokio::test]
async fn last_seen_is_saved_in_between_and_at_the_end() {
    let saved = |setup: &Setup| {
        let list = std::fs::read(setup.dir.path().join("devices.json")).unwrap();
        let list: Value = serde_json::from_slice(&list).unwrap();
        list["devices"][0]["last_seen"].is_u64()
    };
    let often = Duration::from_millis(50);
    let setup = Setup::echo(|o| o.limits.flush_every = often).await;
    let _ws = setup.control().await;
    until("it is saved", || saved(&setup)).await;

    let mut setup = Setup::echo(|_| {}).await;
    let mut ws = setup.control().await;
    assert_echo(&mut ws, "hello").await;
    assert!(!saved(&setup));
    let next = Setup::echo(|_| {}).await.entrance;
    std::mem::replace(&mut setup.entrance, next).close().await;
    assert!(saved(&setup));
    assert_eq!(closed(&mut ws).await.0, CloseCode::Away);
}

#[tokio::test]
async fn a_failing_handler_harms_nobody_else() {
    let daemon = daemon();
    let fail = move |c: Connection| {
        let daemon = daemon.clone();
        async move {
            assert!(c.path == Path::Control, "on purpose, in a test");
            daemon(c).await;
        }
    };
    let setup = Setup::new(fail, |_| {}).await;
    let request = "ws://jack-pilot/session/s-1";
    let mut ws = setup.connect_with(&setup.phone, request).await.unwrap();
    assert_eq!(closed(&mut ws).await.0, CloseCode::Normal);
    until("it is logged", || setup.log().contains("handler failed")).await;
    let mut ws = setup.control().await;
    ws.send("{}".into()).await.unwrap();
    assert_eq!(next_json(&mut ws).await["code"], "bad_frame");
}
