//! What a phone and the log on this Mac say about the logs that the daemon deletes: the real program, a real
//! device on this machine's loopback address and logs from long ago. The tests with a clock of their own are
//! beside the code.

mod common;

use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use futures_util::{SinkExt, StreamExt};
use jack_pilot::devices::Device;
use jack_pilot::state::State;
use jack_pilot_proto::identity::{create_private_dir, write_private};
use jack_pilot_proto::tls::client_config;
use jack_pilot_proto::{Fingerprint, Identity};
use rustls::pki_types::ServerName;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{client_async, WebSocketStream};
use uuid::Uuid;

use common::{Setup, DEVICE, PATIENCE};

/// Of every session here. Nothing in the daemon's log may have it.
const NAME: &str = "login-fix";

/// A daemon that finds logs at its start, and a phone.
struct Place {
    setup: Setup,
    phone: Identity,
    daemon: Fingerprint,
}

impl Place {
    /// The daemon does not run yet.
    async fn new(keep_days: u32, keep_mb: u64) -> Self {
        let mut setup = Setup::new(json!([])).await;
        setup.kill_daemon();
        let phone = Identity::generate().unwrap();
        let mut state = State::open(&setup.root.join("state")).unwrap();
        let device = Device::new(phone.fingerprint, DEVICE.into(), "alex".into());
        state.devices().add(device).unwrap();
        let mut config = state.config().clone();
        config.keep_logs_days = keep_days;
        config.keep_logs_mb = keep_mb;
        state.set_config(config).unwrap();
        let daemon = state.identity().unwrap().fingerprint;
        Self {
            setup,
            phone,
            daemon,
        }
    }

    fn folder(&self, id: &str) -> PathBuf {
        self.setup.root.join("state/sessions").join(id)
    }

    /// Writes the log of a session that ended so many days ago, with a message of this length.
    fn put(&self, days: u64, long: usize) -> String {
        let id = Uuid::new_v4().to_string();
        let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
        let at = now - Duration::from_secs(days * 24 * 60 * 60);
        write_session(&self.folder(&id), at.as_millis() as u64, long);
        id
    }

    /// Waits until the daemon has written this to its log.
    async fn logged(&self, text: &str) {
        let found = async {
            while !self.setup.daemon_log().contains(text) {
                sleep(Duration::from_millis(5)).await;
            }
        };
        let found = timeout(PATIENCE, found).await;
        assert!(found.is_ok(), "{text:?} is not in the log");
    }

    /// The connection, and the first message on it.
    async fn open(&self, path: &str) -> (Client, Value) {
        let connect = async {
            let config = client_config(&self.phone, self.daemon).unwrap();
            let tcp = TcpStream::connect(self.setup.daemon_addr()).await.unwrap();
            let name = ServerName::try_from("jack-pilot").unwrap();
            let tls = TlsConnector::from(config).connect(name, tcp).await.unwrap();
            let request = format!("ws://jack-pilot{path}");
            Client(client_async(request, tls).await.unwrap().0)
        };
        let mut client = timeout(PATIENCE, connect).await.unwrap();
        let hello = json!({ "type": "hello", "proto": 1, "client": DEVICE });
        client.send(&hello).await;
        let first = client.next().await;
        (client, first)
    }
}

fn write_session(dir: &Path, at: u64, long: usize) {
    create_private_dir(dir).unwrap();
    let write = |name: &str, text: String| {
        write_private(&dir.join(name), text.as_bytes()).unwrap();
    };
    let about = json!({
        "version": 1,
        "name": NAME,
        "folder": "/work/shop-api",
        "started_at": at,
        "jack_version": "jack 1.2.3",
    });
    write("session.json", about.to_string());
    // The number of this process, but from another time: that Jack is gone.
    let note = json!({
        "version": 1,
        "pid": std::process::id(),
        "started": [1, 1],
        "program": "jack",
        "jack_config": "/work/.jack",
        "stopping": true,
    });
    write("jack.json", note.to_string());
    let turns = json!({ "prompts": 0, "begun": 0, "answered": 0, "stopped": false });
    let mut log = json!({ "version": 1, "first": 1, "turns": turns, "ids": [] }).to_string();
    let messages = [
        json!({ "type": "pilot_session_started", "resumed": false }),
        json!({ "type": "assistant", "text": "x".repeat(long) }),
        json!({ "type": "pilot_session_stopped", "requested": true }),
    ];
    for (seq, msg) in (1..).zip(messages) {
        let frame = json!({ "type": "frame", "seq": seq, "ts": at, "msg": msg });
        log += &format!("\n{seq} {frame}");
    }
    write("0000000000000001.log", log + "\n");
}

struct Client(WebSocketStream<TlsStream<TcpStream>>);

impl Client {
    async fn send(&mut self, message: &Value) {
        self.0.send(message.to_string().into()).await.unwrap();
    }

    async fn next(&mut self) -> Value {
        let next = async {
            loop {
                match self.0.next().await {
                    Some(Ok(Message::Text(text))) => return serde_json::from_str(&text).unwrap(),
                    Some(Ok(Message::Ping(_))) => {}
                    other => panic!("expected a message, got {other:?}"),
                }
            }
        };
        timeout(PATIENCE, next).await.expect("no message came")
    }

    async fn ask(&mut self, mut request: Value) -> Value {
        request["id"] = 1.into();
        self.send(&request).await;
        loop {
            let reply = self.next().await;
            if reply["id"] == 1 {
                return reply;
            }
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn old_logs_a_removed_session_gets_a_clear_answer() {
    let mut place = Place::new(30, 1000).await;
    let (removed, kept) = (place.put(31, 10), place.put(29, 10));
    place.setup.start_daemon();
    let line = format!("the log of session {removed} is removed");
    place.logged(&line).await;
    assert!(!place.folder(&removed).exists());

    let (mut control, _) = place.open("/control").await;
    let list = control.ask(json!({ "op": "list_sessions" })).await;
    let listed = list["sessions"].as_array().unwrap().iter();
    let listed: Vec<_> = listed.map(|s| s["session"].as_str().unwrap()).collect();
    assert_eq!(listed, [&kept]);
    // The same as for one that never was.
    let unknown = Uuid::new_v4().to_string();
    for id in [&removed, &unknown] {
        for request in [
            json!({ "op": "resume_session", "session": id }),
            json!({ "op": "stop_session", "session": id }),
            json!({ "op": "rename_session", "session": id, "name": "tests" }),
        ] {
            let reply = control.ask(request).await;
            assert_eq!(reply["result"], "error", "{reply}");
            assert_eq!(reply["code"], "no_such_session", "{reply}");
            assert_eq!(reply["message"], "there is no such session");
        }
        let (_, first) = place.open(&format!("/session/{id}")).await;
        assert_eq!(first["type"], "error", "{first}");
        assert_eq!(first["code"], "no_such_session", "{first}");
        assert_eq!(first["message"], "there is no such session");
    }
    let (_, first) = place.open(&format!("/session/{kept}")).await;
    assert_eq!(
        (&first["type"], &first["seq"]),
        (&json!("ready"), &json!(3))
    );
    assert!(!place.folder(&removed).exists());
}

#[tokio::test(flavor = "multi_thread")]
async fn old_logs_each_removal_is_told_by_id_and_reason() {
    let mut place = Place::new(3, 1).await;
    let old = [place.put(4, 10), place.put(5, 10)];
    let too_much = place.put(2, 600_000);
    let kept = place.put(1, 600_000);
    place.setup.start_daemon();
    // The last one that goes.
    let line = format!("the log of session {too_much} is removed");
    place.logged(&line).await;
    place.logged(" MB\n").await;

    let log = place.setup.daemon_log();
    let of = |id: &String| {
        let lines = log.lines().filter(|line| line.contains(id.as_str()));
        lines.collect::<Vec<_>>()
    };
    for id in &old {
        let line = format!(
            "the log of session {id} is removed: its last activity was 3 days ago or earlier"
        );
        assert_eq!(of(id), [line]);
    }
    let line =
        format!("the log of session {too_much} is removed: all logs together took more than 1 MB");
    assert_eq!(of(&too_much), [line]);
    assert_eq!(of(&kept), [""; 0]);
    assert!(place.folder(&kept).exists());
    for private in [
        NAME,
        "shop-api",
        "sessions/",
        place.setup.root.to_str().unwrap(),
    ] {
        assert!(!log.contains(private), "{private} is in the log: {log}");
    }
}
