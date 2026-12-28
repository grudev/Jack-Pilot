//! Clients on the control connection: the real program, real devices on this machine's loopback address
//! and a stand-in for Jack.

use std::fs::Permissions;
use std::io::{BufRead, BufReader, Read};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStderr, Command, Stdio};
use std::sync::mpsc;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use jack_pilot::devices::Device;
use jack_pilot::state::{State, NO_BACKUP_MARK};
use jack_pilot_proto::tls::client_config;
use jack_pilot_proto::{Fingerprint, Identity};
use rustls::pki_types::ServerName;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{client_async, WebSocketStream};

const FAKE_JACK: &str = include_str!("fake_jack/jack.py");
const DEVICE: &str = "My Android";
/// Only reached when something is broken.
const PATIENCE: Duration = Duration::from_secs(60);

/// Folders, a paired phone and the daemon that runs with them.
struct Setup {
    root: PathBuf,
    phone: Identity,
    daemon: Fingerprint,
    running: Option<Daemon>,
    _dir: tempfile::TempDir,
}

struct Daemon {
    child: Child,
    addr: SocketAddr,
    errors: ChildStderr,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // The stand-ins end by themselves when their input closes.
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Only its log has the reason why a start failed: the answer to the phone leaves it out.
        if std::thread::panicking() {
            let mut log = Vec::new();
            // SAFETY: it only changes a flag of a descriptor that is open. Another process may still
            // hold the other end, so this cannot wait for its end.
            unsafe { libc::fcntl(self.errors.as_raw_fd(), libc::F_SETFL, libc::O_NONBLOCK) };
            let _ = self.errors.read_to_end(&mut log);
            eprintln!("the daemon's log: {}", String::from_utf8_lossy(&log));
        }
    }
}

fn private(path: &Path, mode: u32) {
    std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

impl Setup {
    /// With projects below the home folder, all of which Jack trusts except `secrets`.
    fn new(script: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let projects = [
            "alex/shop-api",
            "alex/work/docs",
            "alex/old/docs",
            "alex/secrets",
            "alex",
        ];
        let projects = projects.map(|project| root.join(project));
        for folder in projects.iter().chain(&[
            root.join("bin"),
            root.join("state"),
            root.join("alex/.jack"),
        ]) {
            std::fs::create_dir_all(folder).unwrap();
        }
        private(&root.join("state"), 0o700);
        std::fs::write(root.join("bin/jack"), FAKE_JACK).unwrap();
        private(&root.join("bin/jack"), 0o700);
        std::fs::write(root.join("bin/script.json"), script.to_string()).unwrap();
        let trusted: Vec<_> = projects
            .iter()
            .filter(|p| !p.ends_with("secrets"))
            .collect();
        let list = root.join("alex/.jack/trusted-workspaces.json");
        std::fs::write(list, json!(trusted).to_string()).unwrap();
        // The mark that `tmutil` would leave, so that nothing starts it here.
        let mut mark = Command::new("/usr/bin/xattr");
        mark.args(["-w", NO_BACKUP_MARK.to_str().unwrap(), "test"]);
        assert!(mark.arg(root.join("state")).status().unwrap().success());

        let mut state = State::open(&root.join("state")).unwrap();
        let phone = Identity::generate().unwrap();
        let device = Device::new(phone.fingerprint, DEVICE.into(), "alex".into());
        state.devices().add(device).unwrap();
        let mut config = state.config().clone();
        config.listen.interfaces.clear();
        config.listen.addresses = vec![Ipv4Addr::LOCALHOST.into()];
        config.projects = projects.into();
        state.set_config(config).unwrap();
        let daemon = state.identity().unwrap().fingerprint;
        let mut setup = Self {
            root,
            phone,
            daemon,
            running: None,
            _dir: dir,
        };
        drop(state);
        setup.start(&["bin"]);
        setup
    }

    /// Starts the daemon, again if it runs. `path` are folders in `root` that go into `PATH`.
    fn start(&mut self, path: &[&str]) {
        self.running = None;
        // The system may give a free port to anybody at any time. So this takes one from below those that
        // it gives away, and what counts is that the daemon says that it got it.
        for _ in 0..20 {
            let [a, b, ..] = *uuid::Uuid::new_v4().as_bytes();
            let port = 20_000 + u16::from_be_bytes([a, b]) % 25_000;
            if let Some(daemon) = self.try_start(port, path) {
                self.running = Some(daemon);
                return;
            }
        }
        panic!("no port is free");
    }

    fn try_start(&self, port: u16, path: &[&str]) -> Option<Daemon> {
        let dir = self.root.join("state");
        let file = dir.join("config.json");
        let mut config: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        config["port"] = port.into();
        std::fs::write(&file, config.to_string()).unwrap();
        let path = path.iter().map(|dir| self.root.join(dir));
        let path = path.chain(["/usr/bin".into(), "/bin".into()]);
        let mut child = Command::new(env!("CARGO_BIN_EXE_jack-pilot"))
            .args(["run", "--state"])
            .arg(&dir)
            .env("HOME", self.root.join("alex"))
            .env("PATH", std::env::join_paths(path).unwrap())
            .env_remove("JACK_CONFIG_DIR")
            .env("JACK_BASE_URL", "http://192.0.2.10")
            .env("JACK_MODEL", "example")
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let out = child.stdout.take().unwrap();
        let daemon = Daemon {
            errors: child.stderr.take().unwrap(),
            child,
            addr: (Ipv4Addr::LOCALHOST, port).into(),
        };
        let (tell, said) = mpsc::channel();
        std::thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(out).read_line(&mut line).unwrap();
            let _ = tell.send(line);
        });
        let said = said.recv_timeout(PATIENCE).unwrap();
        (said == format!("listening on {}\n", daemon.addr)).then_some(daemon)
    }

    /// Ends the daemon and returns what it wrote to its log.
    fn stop(&mut self) -> String {
        let mut daemon = self.running.take().unwrap();
        // SAFETY: it only sends a signal, to a child that has not been waited for.
        unsafe { libc::kill(daemon.child.id() as i32, libc::SIGTERM) };
        let deadline = Instant::now() + PATIENCE;
        let status = loop {
            if let Some(status) = daemon.child.try_wait().unwrap() {
                break status;
            }
            assert!(Instant::now() < deadline, "it does not end");
            std::thread::sleep(Duration::from_millis(10));
        };
        let mut errors = String::new();
        daemon.errors.read_to_string(&mut errors).unwrap();
        assert!(status.success(), "{errors}");
        errors
    }

    async fn open(&self, path: &str) -> Client {
        let addr = self.running.as_ref().unwrap().addr;
        let connect = async {
            let config = client_config(&self.phone, self.daemon).unwrap();
            let tcp = TcpStream::connect(addr).await.unwrap();
            let name = ServerName::try_from("jack-pilot").unwrap();
            let tls = TlsConnector::from(config).connect(name, tcp).await.unwrap();
            let request = format!("ws://jack-pilot{path}");
            Client(client_async(request, tls).await.unwrap().0, 0)
        };
        let mut client = timeout(PATIENCE, connect).await.unwrap();
        let hello = json!({ "type": "hello", "proto": 1, "client": DEVICE });
        client.send(&hello).await;
        assert_eq!(client.next().await["type"], "ready");
        client
    }

    async fn control(&self) -> Client {
        let mut client = self.open("/control").await;
        let addresses = json!({ "event": "addresses", "addrs": ["127.0.0.1"] });
        assert_eq!(client.next().await, addresses);
        client
    }

    /// The entries about sessions in the audit log.
    fn audited(&self) -> Vec<Value> {
        let log = std::fs::read_to_string(self.root.join("state/audit.log")).unwrap();
        let entries = log.lines().map(|line| serde_json::from_str(line).unwrap());
        entries
            .filter(|e: &Value| e.get("session").is_some())
            .collect()
    }
}

struct Client(WebSocketStream<TlsStream<TcpStream>>, u64);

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

    /// Sends a request with a new `id`, which it returns.
    async fn request(&mut self, mut request: Value) -> u64 {
        self.1 += 1;
        request["id"] = self.1.into();
        self.send(&request).await;
        self.1
    }

    /// The next message that is not about a turn which ended meanwhile.
    async fn reply(&mut self) -> Value {
        loop {
            let message = self.next().await;
            if message["event"] != "attention" {
                return message;
            }
        }
    }

    async fn ask(&mut self, request: Value) -> Value {
        let id = self.request(request).await;
        let reply = self.reply().await;
        assert_eq!(reply["id"], id, "{reply}");
        reply
    }

    /// Starts a session and returns what the daemon says about it.
    async fn start(&mut self, project: &str, name: Option<&str>) -> Value {
        let mut request = json!({ "op": "start_session", "project": project });
        if let Some(name) = name {
            request["name"] = name.into();
        }
        let mut reply = self.ask(request).await;
        assert_eq!(reply["result"], "started", "{reply}");
        reply["session"].take()
    }

    async fn sessions(&mut self) -> Vec<Value> {
        let mut reply = self.ask(json!({ "op": "list_sessions" })).await;
        assert_eq!(reply["result"], "sessions", "{reply}");
        serde_json::from_value(reply["sessions"].take()).unwrap()
    }

    /// Asks for something that has to fail. Returns the text for the person.
    async fn refused(&mut self, request: Value, code: &str) -> String {
        let reply = self.ask(request.clone()).await;
        let got = (&reply["result"], &reply["code"]);
        assert_eq!(got, (&"error".into(), &code.into()), "{request}: {reply}");
        reply["message"].as_str().unwrap().into()
    }

    /// On a session connection: messages up to the first one of this type.
    async fn until(&mut self, kind: &str) -> Vec<Value> {
        let mut all = Vec::new();
        loop {
            all.push(self.next().await);
            if all.last().unwrap()["msg"]["type"] == kind {
                return all;
            }
        }
    }
}

fn is_random_name(name: &Value) -> bool {
    let digits = name.as_str().unwrap().strip_prefix("jack-");
    digits.is_some_and(|d| {
        d.len() == 4
            && d.bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

#[tokio::test(flavor = "multi_thread")]
async fn control_every_operation_over_mutual_tls() {
    let mut setup = Setup::new(json!([]));
    let (mut phone, mut other) = (setup.control().await, setup.control().await);
    // Without the one that Jack does not trust, and without the home folder.
    let projects = phone.ask(json!({ "op": "list_projects" })).await;
    let expected = json!(["shop-api", "work/docs", "old/docs"]);
    assert_eq!(
        projects,
        json!({ "id": 1, "result": "projects", "projects": expected })
    );
    assert_eq!(phone.sessions().await, [Value::Null; 0]);

    let first = phone.start("shop-api", Some("login-fix")).await;
    assert_eq!(first["name"], "login-fix");
    assert_eq!(first["project"], "shop-api");
    assert_eq!(first["running"], true);
    assert!(first["started_at"].as_u64().unwrap() > 1_700_000_000_000);
    assert!(first["seq"].as_u64().unwrap() >= 1);
    let second = phone.start("old/docs", None).await;
    assert!(is_random_name(&second["name"]), "{second}");
    assert_eq!(second["project"], "old/docs");
    let ids = [&first["session"], &second["session"]];

    let renamed = phone
        .ask(json!({ "op": "rename_session", "session": ids[0], "name": "Fix the tests" }))
        .await;
    assert_eq!(renamed["result"], "renamed");
    assert_eq!(renamed["session"]["name"], "Fix the tests");
    // Every client sees the same.
    let all = other.sessions().await;
    let found: Vec<_> = all.iter().map(|s| (&s["session"], &s["name"])).collect();
    let names = [&"Fix the tests".into(), &second["name"]];
    assert_eq!(found, [(ids[0], names[0]), (ids[1], names[1])]);

    // Jack got the name of the start.
    let path = format!("/session/{}", ids[0].as_str().unwrap());
    let messages = setup.open(&path).await.until("system").await;
    assert_eq!(messages.last().unwrap()["msg"]["name"], "login-fix");

    let stop = json!({ "op": "stop_session", "session": ids[0] });
    let stopped = phone.ask(stop.clone()).await;
    assert_eq!(stopped, json!({ "id": 6, "result": "stopped" }));
    phone.refused(stop, "not_running").await;
    let all = other.sessions().await;
    assert_eq!(
        (&all[0]["running"], &all[1]["running"]),
        (&json!(false), &json!(true))
    );
    assert!(all[0]["seq"].as_u64() > first["seq"].as_u64());

    phone
        .refused(
            json!({ "op": "make_coffee", "session": ids[0] }),
            "unknown_op",
        )
        .await;
    for unknown in ["s-0001", "../state", "00000000-0000-4000-8000-000000000000"] {
        for op in ["stop_session", "rename_session", "resume_session"] {
            let request = json!({ "op": op, "session": unknown, "name": "x" });
            phone.refused(request, "no_such_session").await;
        }
    }
    phone
        .refused(json!({ "op": "start_session" }), "bad_frame")
        .await;
    // Without an id, the error is the connection's own.
    for bad in [
        json!([]),
        json!({ "op": "list_projects" }),
        json!({ "op": "x", "id": "1" }),
    ] {
        phone.send(&bad).await;
        let error = phone.next().await;
        assert_eq!(
            (&error["type"], &error["code"]),
            (&"error".into(), &"bad_frame".into())
        );
    }

    let audited = setup.audited();
    let actions: Vec<_> = audited
        .iter()
        .map(|e| (&e["action"], &e["session"]["name"]))
        .collect();
    let expected = [
        ("started", "login-fix"),
        ("started", second["name"].as_str().unwrap()),
        ("renamed", "login-fix"),
        ("stopped", "Fix the tests"),
    ]
    .map(|(action, name)| (Value::from(action), Value::from(name)));
    assert!(
        actions.into_iter().eq(expected.iter().map(|(a, n)| (a, n))),
        "{audited:?}"
    );
    assert_eq!(audited[2]["new_name"], "Fix the tests");
    let key = setup.phone.fingerprint.to_string();
    for entry in &audited {
        let device = json!({ "name": DEVICE, "fingerprint": key });
        assert_eq!(entry["who"]["device"], device);
    }

    // The names are still there after a restart, and no session runs.
    drop((phone, other));
    setup.stop();
    setup.start(&["bin"]);
    let after = setup.control().await.sessions().await;
    let names: Vec<_> = after.iter().map(|s| (&s["name"], &s["running"])).collect();
    assert_eq!(
        names,
        [
            (&"Fix the tests".into(), &json!(false)),
            (&second["name"], &json!(false))
        ]
    );
    assert_eq!(after[0]["seq"], all[0]["seq"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn control_bad_names_are_refused() {
    let setup = Setup::new(json!([]));
    let mut phone = setup.control().await;
    let session = phone.start("shop-api", Some(&"x".repeat(32))).await;
    let other = phone.start("shop-api", Some("login-fix")).await;
    let before = setup.audited().len();
    let long = "x".repeat(33);
    for (bad, code, why) in [
        (long.as_str(), "bad_frame", "at most 32 characters"),
        ("two\nlines", "bad_frame", "one line"),
        ("lines\n", "bad_frame", "one line"),
        ("", "bad_frame", "cannot be empty"),
        ("a\u{202e}b", "bad_frame", "invisible"),
        ("-p", "bad_frame", "dash"),
        ("login-fix", "busy", "another open session has this name"),
    ] {
        let start = json!({ "op": "start_session", "project": "shop-api", "name": bad });
        let rename = json!({ "op": "rename_session", "session": session["session"], "name": bad });
        for request in [start, rename] {
            let message = phone.refused(request, code).await;
            assert!(message.contains(why), "{bad:?}: {message}");
        }
    }
    // Nothing has happened, and the log does not say so either.
    assert_eq!(setup.audited().len(), before);
    let all = phone.sessions().await;
    assert_eq!(all.len(), 2);
    assert_eq!(all[0]["name"], session["name"]);

    // Two starts at the same moment: one gets the name.
    let start = json!({ "op": "start_session", "project": "shop-api", "name": "tests" });
    phone.request(start.clone()).await;
    phone.request(start).await;
    let replies = [phone.next().await, phone.next().await];
    let mut results = replies.each_ref().map(|r| &r["result"]);
    results.sort_by_key(|r| r.to_string());
    assert_eq!(results, ["error", "started"], "{replies:?}");
    // The name of an ended session is free.
    let stop = json!({ "op": "stop_session", "session": other["session"] });
    assert_eq!(phone.ask(stop).await["result"], "stopped");
    phone.start("shop-api", Some("login-fix")).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn control_foreign_paths_are_refused() {
    let setup = Setup::new(json!([]));
    let mut phone = setup.control().await;
    let shop = setup.root.join("alex/shop-api");
    let start = |project: &str| json!({ "op": "start_session", "project": project });
    for project in [
        "../..",
        shop.to_str().unwrap(),
        "/",
        "/tmp",
        "~",
        "~/shop-api",
        "alex",
        "",
        ".",
        "shop-api/",
        "./shop-api",
        "shop-api/../work/docs",
        "SHOP-API",
        // The name of two, and one that Jack does not trust.
        "docs",
        "secrets",
        "shop-web",
    ] {
        let message = phone.refused(start(project), "no_such_project").await;
        assert!(!message.contains(['/', '~']), "{project}: {message}");
        assert!(!message.contains("alex"), "{project}: {message}");
    }

    // A link that takes the place of a project later, even to one that Jack trusts.
    std::fs::rename(&shop, setup.root.join("alex/moved")).unwrap();
    symlink(setup.root.join("alex/work/docs"), &shop).unwrap();
    phone.refused(start("shop-api"), "no_such_project").await;
    let projects = phone.ask(json!({ "op": "list_projects" })).await;
    assert_eq!(projects["projects"], json!(["work/docs", "old/docs"]));

    assert_eq!(phone.sessions().await, [Value::Null; 0]);
    assert_eq!(setup.audited(), [Value::Null; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn control_an_unnamed_session_says_nothing_of_its_prompt() {
    // Jack makes its title from the first prompt.
    let title = json!({ "type": "system", "subtype": "title", "title": "Delete customer Miller" });
    let setup = Setup::new(json!([[{ "raw": title.to_string() }, { "say": "Done." }]]));
    let mut phone = setup.control().await;
    let session = phone.start("shop-api", None).await;
    assert!(is_random_name(&session["name"]), "{session}");
    let id = session["session"].as_str().unwrap();
    let mut follower = setup.open(&format!("/session/{id}")).await;
    let say = json!({ "type": "say", "id": "p-1", "text": "Delete customer Miller" });
    follower.send(&say).await;
    let messages = follower.until("result").await;
    let titles = messages.iter().filter(|m| m["msg"]["subtype"] == "title");
    assert_eq!(titles.count(), 1);

    let all = phone.sessions().await;
    assert_eq!(all[0]["name"], session["name"]);
    let about = setup
        .root
        .join("state/sessions")
        .join(id)
        .join("session.json");
    for text in [
        json!(all).to_string(),
        std::fs::read_to_string(about).unwrap(),
    ] {
        for word in ["Delete", "customer", "Miller"] {
            assert!(!text.contains(word), "{text}");
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn control_the_program_runs_a_session_from_start_to_stop() {
    let mut setup = Setup::new(json!([]));
    let mut phone = setup.control().await;
    let session = phone.start("work/docs", Some("docs")).await;
    let id = session["session"].as_str().unwrap();
    let mut follower = setup.open(&format!("/session/{id}")).await;
    let say = json!({ "type": "say", "id": "p-1", "text": "Say hello" });
    follower.send(&say).await;
    let messages = follower.until("result").await;
    let said = messages.iter().find(|m| m["msg"]["type"] == "assistant");
    let said = &said.unwrap()["msg"]["message"]["content"][0]["text"];
    assert_eq!(said, "You said: Say hello");
    assert!(messages.contains(&json!({ "type": "accepted", "ref": "p-1" })));

    let stop = json!({ "op": "stop_session", "session": id });
    assert_eq!(phone.ask(stop).await["result"], "stopped");
    let last = follower.until("pilot_session_stopped").await;
    assert_eq!(last.last().unwrap()["msg"]["requested"], true);
    let actions: Vec<_> = setup
        .audited()
        .iter()
        .map(|e| e["action"].clone())
        .collect();
    assert_eq!(actions, ["started", "prompt", "stopped"]);
    setup.stop();
}

/// Makes the stand-in wait before its first answer until the returned file is gone.
fn hold(setup: &Setup) -> PathBuf {
    let (jack, file) = (setup.root.join("bin/jack"), setup.root.join("hold"));
    std::fs::rename(&jack, setup.root.join("bin/jack.py")).unwrap();
    std::fs::write(&file, "").unwrap();
    let script = format!(
        "#!/bin/sh\nwhile [ -e '{}' ]; do sleep 0.05; done\nexec /usr/bin/python3 '{}' \"$@\"\n",
        file.display(),
        setup.root.join("bin/jack.py").display()
    );
    std::fs::write(&jack, script).unwrap();
    private(&jack, 0o700);
    file
}

#[tokio::test(flavor = "multi_thread")]
async fn control_a_slow_start_holds_up_nobody() {
    let setup = Setup::new(json!([]));
    let held = hold(&setup);
    let mut phone = setup.control().await;
    let start = json!({ "op": "start_session", "project": "shop-api" });
    let slow = phone.request(start.clone()).await;
    // These have their answers while the start still waits.
    phone.sessions().await;
    phone.ask(json!({ "op": "list_projects" })).await;

    // With eight at a time, the ninth has to wait. In the end each has one answer.
    let mut open: Vec<u64> = vec![slow];
    for _ in 1..8 {
        open.push(phone.request(start.clone()).await);
    }
    open.push(phone.request(json!({ "op": "list_projects" })).await);
    let early = timeout(Duration::from_millis(500), phone.0.next()).await;
    assert!(early.is_err(), "{early:?}");
    std::fs::remove_file(held).unwrap();
    let mut answered = Vec::new();
    for _ in &open {
        let reply = phone.next().await;
        assert_ne!(reply["result"], "error", "{reply}");
        answered.push(reply["id"].as_u64().unwrap());
    }
    answered.sort_unstable();
    assert_eq!(answered, open);
    assert_eq!(phone.sessions().await.len(), 8);
}

#[tokio::test(flavor = "multi_thread")]
async fn control_a_failed_start_gives_its_name_back() {
    let mut setup = Setup::new(json!([]));
    let held = hold(&setup);
    let mut phone = setup.control().await;
    let start = json!({ "op": "start_session", "project": "shop-api", "name": "tests" });
    let ids = [
        phone.request(start.clone()).await,
        phone.request(start).await,
    ];
    // Either of them can be the first to get the name. The other is refused while Jack still waits.
    let refused = phone.next().await;
    let message = "another open session has this name";
    assert_eq!(refused["message"], message, "{refused}");

    // Now the one with the name fails too, for a reason of its own.
    let jack = setup.root.join("bin/jack.py");
    let works = setup.root.join("bin/works.py");
    std::fs::rename(&jack, &works).unwrap();
    std::fs::remove_file(held).unwrap();
    let failed = phone.next().await;
    let message = "Jack could not be started";
    assert_eq!(failed["message"], message, "{failed}");
    let mut answered = [&refused, &failed].map(|reply| reply["id"].as_u64().unwrap());
    answered.sort_unstable();
    assert_eq!(answered, ids);
    assert_eq!(phone.sessions().await, [Value::Null; 0]);

    std::fs::rename(&works, &jack).unwrap();
    phone.start("shop-api", Some("tests")).await;
    let errors = setup.stop();
    assert!(errors.contains("jack --version failed"), "{errors}");
}

#[tokio::test(flavor = "multi_thread")]
async fn control_nothing_happens_without_a_record() {
    let mut setup = Setup::new(json!([]));
    let mut phone = setup.control().await;
    let session = phone.start("shop-api", Some("login-fix")).await;
    let id = &session["session"];
    let log = setup.root.join("state/audit.log");
    // Open to others, so the daemon refuses to use it.
    private(&log, 0o644);
    for request in [
        json!({ "op": "start_session", "project": "shop-api" }),
        json!({ "op": "rename_session", "session": id, "name": "tests" }),
        json!({ "op": "stop_session", "session": id }),
    ] {
        let message = phone.refused(request, "busy").await;
        assert!(message.contains("cannot record"), "{message}");
    }
    private(&log, 0o600);
    let all = phone.sessions().await;
    assert_eq!(all.len(), 1);
    assert_eq!(
        (&all[0]["name"], &all[0]["running"]),
        (&"login-fix".into(), &json!(true))
    );
    assert_eq!(setup.audited().len(), 1);
    // The Mac's own log has the details.
    let errors = setup.stop();
    assert!(errors.contains("audit.log is open to others"), "{errors}");
}

#[tokio::test(flavor = "multi_thread")]
async fn control_without_jack_the_daemon_says_so() {
    let mut setup = Setup::new(json!([]));
    setup.start(&[]);
    let mut phone = setup.control().await;
    let start = json!({ "op": "start_session", "project": "shop-api" });
    let message = phone.refused(start, "busy").await;
    assert_eq!(message, "Jack could not be started");
    assert_eq!(phone.sessions().await, [Value::Null; 0]);
    let errors = setup.stop();
    assert!(
        errors.starts_with("error: there is no program `jack` in the PATH"),
        "{errors}"
    );
}
