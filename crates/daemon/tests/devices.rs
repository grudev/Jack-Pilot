//! Devices that list and revoke devices: the real program and several phones, each with a key of its own,
//! over mutual TLS on this machine's loopback address.

use std::fs::Permissions;
use std::io::{BufRead, BufReader};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use jack_pilot::devices::Device;
use jack_pilot::state::{State, NO_BACKUP_MARK};
use jack_pilot_proto::tls::client_config;
use jack_pilot_proto::{Fingerprint, Identity};
use rustls::pki_types::ServerName;
use rustls::AlertDescription;
use serde_json::{json, Value};
use tokio::io::AsyncReadExt;
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{client_async, WebSocketStream};

const FAKE_JACK: &str = include_str!("fake_jack/jack.py");
/// Only reached when something is broken.
const PATIENCE: Duration = Duration::from_secs(60);

struct Phone {
    key: Identity,
    about: Device,
}

impl Phone {
    fn id(&self) -> String {
        self.key.fingerprint.to_string()
    }

    /// As the audit log has it.
    fn audited(&self) -> Value {
        json!({ "name": self.about.name, "fingerprint": self.id() })
    }
}

struct Daemon(Child);

impl Drop for Daemon {
    fn drop(&mut self) {
        // The stand-ins for Jack end by themselves when their input closes.
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Setup {
    root: PathBuf,
    phones: Vec<Phone>,
    daemon: Fingerprint,
    addr: SocketAddr,
    _running: Daemon,
    _dir: tempfile::TempDir,
}

fn private(path: &Path, mode: u32) {
    std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

/// A daemon that knows a phone for each name, in this order.
fn setup(names: &[&str]) -> Setup {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let project = root.join("alex/shop-api");
    for folder in ["alex/shop-api", "alex/.jack", "bin", "state"] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    private(&root.join("state"), 0o700);
    std::fs::write(root.join("bin/jack"), FAKE_JACK).unwrap();
    private(&root.join("bin/jack"), 0o700);
    std::fs::write(root.join("bin/script.json"), "[]").unwrap();
    let trusted = root.join("alex/.jack/trusted-workspaces.json");
    std::fs::write(trusted, json!([project]).to_string()).unwrap();
    // The mark that `tmutil` would leave, so that nothing starts it here.
    let mut mark = Command::new("/usr/bin/xattr");
    mark.args(["-w", NO_BACKUP_MARK.to_str().unwrap(), "test"]);
    assert!(mark.arg(root.join("state")).status().unwrap().success());

    let mut state = State::open(&root.join("state")).unwrap();
    let phones: Vec<_> = (0..)
        .zip(names)
        .map(|(n, name)| {
            let key = Identity::generate().unwrap();
            let mut about = Device::new(key.fingerprint, (*name).into(), "alex".into());
            // Not all in the same millisecond, because the list goes by it.
            about.paired_at = 1_700_000_000_000 + n;
            state.devices().add(about.clone()).unwrap();
            Phone { key, about }
        })
        .collect();
    let mut config = state.config().clone();
    config.listen.interfaces.clear();
    config.listen.addresses = vec![Ipv4Addr::LOCALHOST.into()];
    config.projects = vec![project];
    state.set_config(config).unwrap();
    let daemon = state.identity().unwrap().fingerprint;
    drop(state);

    // The system may give a free port to anybody at any time. So this takes one from below those that it
    // gives away, and what counts is that the daemon says that it got it.
    let started = (0..20).find_map(|_| {
        let [a, b, ..] = *uuid::Uuid::new_v4().as_bytes();
        try_start(&root, 20_000 + u16::from_be_bytes([a, b]) % 25_000)
    });
    let (running, addr) = started.expect("no port is free");
    Setup {
        root,
        phones,
        daemon,
        addr,
        _running: running,
        _dir: dir,
    }
}

fn try_start(root: &Path, port: u16) -> Option<(Daemon, SocketAddr)> {
    let file = root.join("state/config.json");
    let mut config: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    config["port"] = port.into();
    std::fs::write(&file, config.to_string()).unwrap();
    let path = [root.join("bin"), "/usr/bin".into(), "/bin".into()];
    let mut child = Command::new(env!("CARGO_BIN_EXE_jack-pilot"))
        .args(["run", "--state"])
        .arg(root.join("state"))
        .env("HOME", root.join("alex"))
        .env("PATH", std::env::join_paths(path).unwrap())
        .env_remove("JACK_CONFIG_DIR")
        .env("JACK_BASE_URL", "http://192.0.2.10")
        .env("JACK_MODEL", "example")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let out = child.stdout.take().unwrap();
    let daemon = Daemon(child);
    let addr = (Ipv4Addr::LOCALHOST, port).into();
    let (tell, said) = mpsc::channel();
    std::thread::spawn(move || {
        let mut line = String::new();
        BufReader::new(out).read_line(&mut line).unwrap();
        let _ = tell.send(line);
    });
    let said = said.recv_timeout(PATIENCE).unwrap();
    (said == format!("listening on {addr}\n")).then_some((daemon, addr))
}

impl Setup {
    async fn tls(&self, phone: usize) -> std::io::Result<TlsStream<TcpStream>> {
        let config = client_config(&self.phones[phone].key, self.daemon).unwrap();
        let tcp = TcpStream::connect(self.addr).await.unwrap();
        let name = ServerName::try_from("jack-pilot").unwrap();
        let connecting = TlsConnector::from(config).connect(name, tcp);
        timeout(PATIENCE, connecting).await.unwrap()
    }

    async fn open(&self, phone: usize, path: &str) -> Client {
        let tls = self.tls(phone).await.unwrap();
        let opening = client_async(format!("ws://jack-pilot{path}"), tls);
        let mut client = Client(timeout(PATIENCE, opening).await.unwrap().unwrap().0, 0);
        let hello = json!({ "type": "hello", "proto": 1, "client": "test" });
        client.send(&hello).await;
        assert_eq!(client.next().await["type"], "ready");
        client
    }

    async fn control(&self, phone: usize) -> Client {
        let mut client = self.open(phone, "/control").await;
        assert_eq!(client.next().await["event"], "addresses");
        client
    }

    /// That the daemon does not let this phone in, and says that it is not paired.
    async fn assert_removed(&self, phone: usize) {
        // With TLS 1.3 the client can finish its side first.
        let refused = match self.tls(phone).await {
            Ok(mut tls) => timeout(PATIENCE, tls.read(&mut [0; 16])).await.unwrap(),
            Err(e) => Err(e),
        };
        let e = refused.expect_err("it is let in");
        let e = e.get_ref().and_then(|e| e.downcast_ref());
        let removed = rustls::Error::AlertReceived(AlertDescription::AccessDenied);
        assert_eq!(e, Some(&removed));
    }

    fn revoke(&self, phone: usize) -> Value {
        json!({ "op": "revoke_device", "fingerprint": self.phones[phone].id() })
    }

    /// The entries about revoked devices in the audit log: who asked, and which device.
    fn revoked(&self) -> Vec<(Value, Value)> {
        let log = std::fs::read_to_string(self.root.join("state/audit.log")).unwrap();
        let entries = log.lines().map(|line| serde_json::from_str(line).unwrap());
        let revoked = entries.filter(|e: &Value| e["action"] == "revoked");
        revoked
            .map(|e| (e["who"]["device"].clone(), e["device"].clone()))
            .collect()
    }
}

struct Client(WebSocketStream<TlsStream<TcpStream>>, u64);

impl Client {
    async fn send(&mut self, message: &Value) {
        self.0.send(message.to_string().into()).await.unwrap();
    }

    /// The next message, or how the connection was closed.
    async fn heard(&mut self) -> Result<Value, (CloseCode, String)> {
        let next = async {
            loop {
                match self.0.next().await {
                    Some(Ok(Message::Text(text))) => {
                        return Ok(serde_json::from_str(&text).unwrap())
                    }
                    Some(Ok(Message::Ping(_))) => {}
                    Some(Ok(Message::Close(Some(frame)))) => {
                        return Err((frame.code, frame.reason.to_string()))
                    }
                    other => panic!("expected a message or a close frame, got {other:?}"),
                }
            }
        };
        timeout(PATIENCE, next).await.expect("no message came")
    }

    async fn next(&mut self) -> Value {
        self.heard().await.expect("the connection was closed")
    }

    /// Reads up to the end, which has to be that of a revoked device. Returns when it came.
    async fn cut_off(&mut self) -> Instant {
        loop {
            if let Err(end) = self.heard().await {
                assert_eq!(end, (CloseCode::Policy, "not paired".into()));
                return Instant::now();
            }
        }
    }

    async fn request(&mut self, mut request: Value) -> u64 {
        self.1 += 1;
        request["id"] = self.1.into();
        self.send(&request).await;
        self.1
    }

    async fn ask(&mut self, request: Value) -> Value {
        let id = self.request(request).await;
        let reply = self.next().await;
        assert_eq!(reply["id"], id, "{reply}");
        reply
    }

    /// Asks for something that has to fail. Returns the text for the person.
    async fn refused(&mut self, request: Value, code: &str) -> String {
        let reply = self.ask(request.clone()).await;
        let got = (&reply["result"], &reply["code"]);
        assert_eq!(got, (&"error".into(), &code.into()), "{request}: {reply}");
        reply["message"].as_str().unwrap().into()
    }

    async fn devices(&mut self) -> Vec<Value> {
        let mut reply = self.ask(json!({ "op": "list_devices" })).await;
        assert_eq!(reply["result"], "devices", "{reply}");
        serde_json::from_value(reply["devices"].take()).unwrap()
    }

    /// The names in the list, each with `connected`.
    async fn names(&mut self) -> Vec<(String, bool)> {
        let about = |d: &Value| {
            let name = d["name"].as_str().unwrap().to_string();
            (name, d["connected"].as_bool().unwrap())
        };
        self.devices().await.iter().map(about).collect()
    }

    /// Starts a session and returns its path.
    async fn start_session(&mut self) -> String {
        let start = json!({ "op": "start_session", "project": "shop-api" });
        let reply = self.ask(start).await;
        assert_eq!(reply["result"], "started", "{reply}");
        format!("/session/{}", reply["session"]["session"].as_str().unwrap())
    }

    async fn assert_session_runs(&mut self) {
        let reply = self.ask(json!({ "op": "list_sessions" })).await;
        assert_eq!(reply["sessions"][0]["running"], true, "{reply}");
    }
}

fn now() -> u64 {
    let since = std::time::UNIX_EPOCH.elapsed().unwrap();
    since.as_millis() as u64
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_are_listed_over_control() {
    let begin = now();
    // A name goes out as it is stored, whatever is in it.
    let setup = setup(&["Phone", "Tab\u{202e}let", "Phone"]);
    let mut phone = setup.control(0).await;
    let mut tablet = setup.control(1).await;

    for (asking, client) in [(0, &mut phone), (1, &mut tablet)] {
        let mut list = client.devices().await;
        for seen in &mut list[..2] {
            let seen = seen.as_object_mut().unwrap().remove("last_seen");
            let seen = seen.unwrap().as_u64().unwrap();
            assert!((begin..=now()).contains(&seen), "{seen}");
        }
        let expected = setup.phones.iter().enumerate().map(|(n, phone)| {
            json!({
                "fingerprint": phone.id(),
                "name": phone.about.name,
                "paired_at": phone.about.paired_at,
                "connected": n != 2,
                "this_device": n == asking,
            })
        });
        // The last one never connected, so it has no `last_seen` at all.
        assert_eq!(list, expected.collect::<Vec<_>>());
    }

    drop(tablet);
    let gone = async {
        while phone.devices().await[1]["connected"] == true {
            sleep(Duration::from_millis(5)).await;
        }
    };
    timeout(PATIENCE, gone).await.expect("it stays connected");
    assert!(phone.devices().await[1]["last_seen"].is_u64());
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_revoke_another_closes_it_within_a_second() {
    let setup = setup(&["Phone", "Tablet"]);
    let mut phone = setup.control(0).await;
    let mut tablet = setup.control(1).await;
    let session = tablet.start_session().await;
    let mut following = setup.open(1, &session).await;
    let ends = tokio::spawn(async move { [tablet.cut_off().await, following.cut_off().await] });

    let reply = phone.ask(setup.revoke(1)).await;
    let replied = Instant::now();
    assert_eq!(reply, json!({ "id": 1, "result": "revoked" }));
    for end in timeout(PATIENCE, ends).await.unwrap().unwrap() {
        // It may even come before the reply.
        let took = end.saturating_duration_since(replied);
        assert!(took < Duration::from_secs(1), "{took:?}");
    }

    let [phone_id, tablet_id] = [0, 1].map(|n| setup.phones[n].audited());
    assert_eq!(setup.revoked(), [(phone_id, tablet_id)]);
    assert_eq!(phone.names().await, [("Phone".into(), true)]);
    setup.assert_removed(1).await;
    // The session belongs to the daemon and not to the device that started it.
    phone.assert_session_runs().await;
    setup.open(0, &session).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_revoke_yourself() {
    let setup = setup(&["Phone", "Tablet"]);
    let mut phone = setup.control(0).await;
    let session = phone.start_session().await;
    let mut others = [
        setup.control(0).await,
        setup.open(0, &session).await,
        setup.open(0, &session).await,
    ];
    let mut tablet = setup.control(1).await;

    // The reply comes first, and then the end.
    let reply = phone.ask(setup.revoke(0)).await;
    assert_eq!(reply, json!({ "id": 2, "result": "revoked" }));
    let end = phone.heard().await.unwrap_err();
    assert_eq!(end, (CloseCode::Policy, "not paired".into()));
    for other in &mut others {
        other.cut_off().await;
    }

    setup.assert_removed(0).await;
    let this = setup.phones[0].audited();
    assert_eq!(setup.revoked(), [(this.clone(), this)]);
    assert_eq!(tablet.names().await, [("Tablet".into(), true)]);
    tablet.assert_session_runs().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_revoke_an_unknown_one() {
    let setup = setup(&["Phone", "Tablet"]);
    let mut phone = setup.control(0).await;
    let revoke = |device: Value| json!({ "op": "revoke_device", "fingerprint": device });
    let stranger = Fingerprint([9; 32]).to_string();
    phone
        .refused(revoke(stranger.into()), "no_such_device")
        .await;

    // Neither a name nor the short form means a device, and nothing else that is not a full one.
    let tablet = &setup.phones[1];
    let id = tablet.id();
    for bad in [
        json!("Tablet"),
        json!(tablet.key.fingerprint.short()),
        json!(id[..42]),
        json!(format!("{id}=")),
        json!(format!(" {id}")),
        json!(""),
        json!(7),
        json!(null),
        json!([id]),
    ] {
        phone.refused(revoke(bad), "bad_frame").await;
    }
    phone
        .refused(json!({ "op": "revoke_device" }), "bad_frame")
        .await;
    assert_eq!(phone.devices().await.len(), 2);
    assert_eq!(setup.revoked(), []);

    // One that was there a moment ago.
    assert_eq!(phone.ask(setup.revoke(1)).await["result"], "revoked");
    phone.refused(setup.revoke(1), "no_such_device").await;
    assert_eq!(setup.revoked().len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_two_that_revoke_each_other() {
    const PAIRS: usize = 5;
    let names: Vec<String> = (0..=2 * PAIRS).map(|n| format!("Phone {n}")).collect();
    let names: Vec<&str> = names.iter().map(String::as_str).collect();
    let setup = setup(&names);
    let watching = 2 * PAIRS;
    let mut watcher = setup.control(watching).await;
    for pair in 0..PAIRS {
        let (a, b) = (2 * pair, 2 * pair + 1);
        let mut clients = [setup.control(a).await, setup.control(b).await];
        let [first, second] = &mut clients;
        let (revoke_a, revoke_b) = (setup.revoke(a), setup.revoke(b));
        tokio::join!(first.request(revoke_b), second.request(revoke_a));
        let heard = [first.heard().await, second.heard().await];

        // One of them wins, and the other one hears nothing but the end.
        let won = heard.iter().position(Result::is_ok);
        let won = won.unwrap_or_else(|| panic!("both are gone: {heard:?}"));
        assert_eq!(heard[won], Ok(json!({ "id": 1, "result": "revoked" })));
        let end = Err((CloseCode::Policy, "not paired".into()));
        assert_eq!(heard[1 - won], end);
        let (winner, loser) = if won == 0 { (a, b) } else { (b, a) };
        assert_eq!(clients[won].devices().await.len(), names.len() - 1 - pair);
        setup.assert_removed(loser).await;
        let list = watcher.names().await;
        assert!(list.contains(&(names[winner].into(), true)), "{list:?}");
        assert!(list.iter().all(|(name, _)| name != names[loser]));
        let by = setup.phones[winner].audited();
        let entry = (by, setup.phones[loser].audited());
        let revoked = setup.revoked();
        assert_eq!(revoked.len(), pair + 1);
        assert_eq!(revoked.last(), Some(&entry));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_nothing_is_revoked_without_a_record() {
    let setup = setup(&["Phone", "Tablet"]);
    let mut phone = setup.control(0).await;
    let mut tablet = setup.control(1).await;
    let log = setup.root.join("state/audit.log");
    // Open to others, so the daemon refuses to use it.
    private(&log, 0o644);
    for device in [0, 1] {
        let message = phone.refused(setup.revoke(device), "busy").await;
        assert!(message.contains("not done"), "{message}");
    }
    private(&log, 0o600);
    let both = [("Phone".into(), true), ("Tablet".into(), true)];
    assert_eq!(phone.names().await, both);
    assert_eq!(tablet.names().await, both);
    assert_eq!(setup.revoked(), []);
}

#[tokio::test(flavor = "multi_thread")]
async fn devices_a_revocation_that_is_not_saved_can_be_repeated() {
    let setup = setup(&["Phone", "Tablet"]);
    let mut phone = setup.control(0).await;
    let mut tablet = setup.control(1).await;
    let state = setup.root.join("state");
    let saved = || std::fs::read_to_string(state.join("devices.json")).unwrap();
    let id = setup.phones[1].id();

    private(&state, 0o500);
    let first = phone.refused(setup.revoke(1), "busy").await;
    // It is cut off all the same.
    tablet.cut_off().await;
    setup.assert_removed(1).await;
    let second = phone.refused(setup.revoke(1), "busy").await;
    private(&state, 0o700);
    for message in [first, second] {
        assert!(message.contains("is refused now"), "{message}");
        assert!(!message.contains('/'), "{message}");
    }
    assert!(saved().contains(&id));

    phone.refused(setup.revoke(1), "no_such_device").await;
    assert!(!saved().contains(&id));
    assert_eq!(setup.revoked().len(), 1);
}
