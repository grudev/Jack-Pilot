//! Sessions that go on after Jack or the daemon has died: the real daemon, killed and started again, a
//! real device on this machine's loopback address and a stand-in for Jack.

mod common;

use std::fs::Permissions;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{mpsc, Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use jack_pilot::devices::Device;
use jack_pilot::state::{State, NO_BACKUP_MARK};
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

const FAKE_JACK: &str = include_str!("fake_jack/jack.py");
const DEVICE: &str = "My Android";
/// Only reached when something is broken.
const PATIENCE: Duration = Duration::from_secs(60);

/// Folders, a paired phone and the daemon that runs with them.
struct Setup {
    root: PathBuf,
    phone: Identity,
    daemon: Fingerprint,
    port: u16,
    /// The address of the model, which the stand-in does not need.
    model: String,
    /// The daemon's program.
    program: PathBuf,
    running: Option<Daemon>,
    _dir: tempfile::TempDir,
}

struct Daemon {
    child: Child,
    /// What it wrote to its log.
    log: Arc<Mutex<String>>,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // This is SIGKILL: no code of the daemon runs any more.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if std::thread::panicking() {
            eprintln!("the daemon's log: {}", self.log());
        }
    }
}

impl Drop for Setup {
    /// A Jack outlives its daemon, and would go on to write in a folder that is being deleted.
    fn drop(&mut self) {
        self.running = None;
        // Every Jack has a path below this folder in its command, and nobody else knows the folder.
        let jacks = || {
            let mut jacks = Command::new("/usr/bin/pkill");
            jacks.args(["-KILL", "-f"]).arg(&self.root).status()
        };
        // It fails when there is none left.
        while jacks().is_ok_and(|found| found.success()) {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Daemon {
    fn log(&self) -> String {
        let log = self.log.lock();
        log.unwrap_or_else(|e| e.into_inner()).clone()
    }
}

fn private(path: &Path, mode: u32) {
    std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

fn lines(file: &Path) -> Vec<Value> {
    let text = std::fs::read_to_string(file).unwrap_or_default();
    text.lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect()
}

impl Setup {
    /// The script is for the stand-in; see there.
    fn new(script: Value) -> Self {
        Self::with(Some(script), "http://192.0.2.10".into())
    }

    /// With two projects. Without a script, it takes the real Jack.
    fn with(script: Option<Value>, model: String) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let projects = ["alex/shop-api", "alex/docs"].map(|project| root.join(project));
        let others = ["bin", "state", "alex/.jack"].map(|folder| root.join(folder));
        for folder in projects.iter().chain(&others) {
            std::fs::create_dir_all(folder).unwrap();
        }
        private(&root.join("state"), 0o700);
        let jack = root.join("bin/jack");
        if let Some(script) = script {
            std::fs::write(&jack, FAKE_JACK).unwrap();
            private(&jack, 0o700);
            std::fs::write(root.join("bin/script.json"), script.to_string()).unwrap();
        } else {
            let path = std::env::var_os("PATH").unwrap();
            let mut real = std::env::split_paths(&path).map(|dir| dir.join("jack"));
            let real = real.find(|p| p.is_file()).expect("jack is not installed");
            std::os::unix::fs::symlink(real.canonicalize().unwrap(), jack).unwrap();
        }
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
        // The system may give a free port to anybody at any time. So this takes one from below those that
        // it gives away. If another test has it, the daemon tries again until it is free.
        let [a, b, ..] = *uuid::Uuid::new_v4().as_bytes();
        config.port = 20_000 + u16::from_be_bytes([a, b]) % 25_000;
        let port = config.port;
        state.set_config(config).unwrap();
        let daemon = state.identity().unwrap().fingerprint;
        let mut setup = Self {
            program: common::patient_pilot(&root.join("bin")),
            root,
            phone,
            daemon,
            port,
            model,
            running: None,
            _dir: dir,
        };
        drop(state);
        setup.trust(&["shop-api", "docs"]);
        setup.start();
        setup
    }

    /// Makes these the projects that Jack trusts.
    fn trust(&self, projects: &[&str]) {
        let list = projects.iter().map(|p| self.root.join("alex").join(p));
        let list: Vec<_> = list.collect();
        let file = self.root.join("alex/.jack/trusted-workspaces.json");
        std::fs::write(file, json!(list).to_string()).unwrap();
    }

    fn addr(&self) -> SocketAddr {
        (Ipv4Addr::LOCALHOST, self.port).into()
    }

    /// Starts the daemon and waits until it listens.
    fn start(&mut self) {
        assert!(self.running.is_none());
        let path = [self.root.join("bin"), "/usr/bin".into(), "/bin".into()];
        let mut child = Command::new(&self.program)
            .args(["run", "--state"])
            .arg(self.root.join("state"))
            .env("HOME", self.root.join("alex"))
            .env("PATH", std::env::join_paths(path).unwrap())
            .env_remove("JACK_CONFIG_DIR")
            .env_remove("JACK_PROVIDER")
            .env_remove("JACK_API_KEY")
            .env("JACK_MEMORY", "off")
            .env("JACK_BASE_URL", &self.model)
            .env("JACK_MODEL", "example")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let errors = BufReader::new(child.stderr.take().unwrap());
        let log = Arc::new(Mutex::new(String::new()));
        self.running = Some(Daemon {
            child,
            log: log.clone(),
        });
        let (tell, listens) = mpsc::channel();
        let listening = format!("listening on {}", self.addr());
        std::thread::spawn(move || {
            for line in errors.lines().map_while(Result::ok) {
                *log.lock().unwrap() += &format!("{line}\n");
                if line == listening {
                    let _ = tell.send(());
                }
            }
        });
        listens.recv_timeout(PATIENCE).expect("it does not listen");
    }

    /// Ends the daemon like a crash.
    fn kill(&mut self) {
        self.running = None;
    }

    /// Waits until the daemon has written this to its log. The answer to the phone can come first.
    async fn logged(&self, text: &str) {
        let log = || self.running.as_ref().unwrap().log();
        let found = async {
            while !log().contains(text) {
                sleep(Duration::from_millis(10)).await;
            }
        };
        let found = timeout(PATIENCE, found).await;
        assert!(found.is_ok(), "{text:?} is not in the log");
    }

    async fn open(&self, path: &str, from: Option<u64>) -> (Client, Value) {
        let connect = async {
            let config = client_config(&self.phone, self.daemon).unwrap();
            let tcp = TcpStream::connect(self.addr()).await.unwrap();
            let name = ServerName::try_from("jack-pilot").unwrap();
            let tls = TlsConnector::from(config).connect(name, tcp).await.unwrap();
            let request = format!("ws://jack-pilot{path}");
            Client(client_async(request, tls).await.unwrap().0, 0)
        };
        let mut client = timeout(PATIENCE, connect).await.unwrap();
        let mut hello = json!({ "type": "hello", "proto": 1, "client": DEVICE });
        if let Some(from) = from {
            hello["from_seq"] = from.into();
        }
        client.send(&hello).await;
        let ready = client.next().await;
        assert_eq!(ready["type"], "ready", "{ready}");
        (client, ready)
    }

    async fn control(&self) -> Client {
        let mut client = self.open("/control", None).await.0;
        assert_eq!(client.next().await["event"], "addresses");
        client
    }

    /// Follows a session from after the number `from`.
    async fn follow(&self, session: &str, from: u64) -> Client {
        self.open(&format!("/session/{session}"), Some(from))
            .await
            .0
    }

    /// The prompts that all Jacks got.
    fn received(&self) -> Vec<Value> {
        lines(&self.root.join("bin/received"))
    }

    /// The numbers of the Jacks that ran this session, in their order.
    fn jacks(&self, session: &str) -> Vec<u32> {
        let all = lines(&self.root.join("bin/started")).into_iter();
        let all = all.filter(|jack| jack["session"] == session);
        let pid = |jack: Value| u32::try_from(jack["pid"].as_u64().unwrap()).unwrap();
        all.map(pid).collect()
    }

    /// For each of these Jacks, whether it was told to go on with a conversation or to begin one.
    fn goes_on(&self, session: &str) -> Vec<Value> {
        let all = lines(&self.root.join("bin/started")).into_iter();
        let all = all.filter(|jack| jack["session"] == session);
        all.map(|mut jack| jack["resumed"].take()).collect()
    }

    /// The file with Jack's conversation, if there is one.
    fn conversation(&self, session: &str) -> Option<PathBuf> {
        let folders = std::fs::read_dir(self.root.join("alex/.jack/projects")).ok()?;
        let files = folders.map(|f| f.unwrap().path().join(format!("{session}.jsonl")));
        files.into_iter().find(|file| file.exists())
    }

    /// Who resumed this session, by the audit log.
    fn resumed_by(&self, session: &str) -> Vec<Value> {
        let all = lines(&self.root.join("state/audit.log")).into_iter();
        let all = all.filter(|e| e["action"] == "resumed" && e["session"]["id"] == session);
        all.map(|mut e| e["who"].take()).collect()
    }

    fn device(&self) -> Value {
        let key = self.phone.fingerprint.to_string();
        json!({ "device": { "name": DEVICE, "fingerprint": key } })
    }

    fn folder(&self, session: &str) -> PathBuf {
        self.root.join("state/sessions").join(session)
    }

    /// The daemon's note about the last Jack of a session.
    fn note(&self, session: &str) -> Value {
        let note = std::fs::read(self.folder(session).join("jack.json")).unwrap();
        serde_json::from_slice(&note).unwrap()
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

    /// The next message that is not about a turn which ended meanwhile.
    async fn reply(&mut self) -> Value {
        loop {
            let message = self.next().await;
            if message["event"] != "attention" {
                return message;
            }
        }
    }

    async fn ask(&mut self, mut request: Value) -> Value {
        self.1 += 1;
        request["id"] = self.1.into();
        self.send(&request).await;
        let mut reply = self.reply().await;
        assert_eq!(reply["id"], self.1, "{reply}");
        reply.as_object_mut().unwrap().remove("id");
        reply
    }

    /// Starts a session and returns its id.
    async fn start(&mut self, project: &str, name: &str) -> String {
        let request = json!({ "op": "start_session", "project": project, "name": name });
        let reply = self.ask(request).await;
        assert_eq!(reply["result"], "started", "{reply}");
        reply["session"]["session"].as_str().unwrap().into()
    }

    async fn resume(&mut self, session: &str) -> Value {
        let mut reply = self
            .ask(json!({ "op": "resume_session", "session": session }))
            .await;
        assert_eq!(reply["result"], "resumed", "{reply}");
        assert_eq!(reply["session"]["session"], session);
        assert_eq!(reply["session"]["running"], true);
        reply["session"].take()
    }

    /// Tries to resume a session, which has to fail. Returns the code and the text.
    async fn refused(&mut self, session: &str) -> (String, String) {
        let reply = self
            .ask(json!({ "op": "resume_session", "session": session }))
            .await;
        assert_eq!(reply["result"], "error", "{reply}");
        let text = |field: &str| reply[field].as_str().unwrap().to_string();
        (text("code"), text("message"))
    }

    async fn stop(&mut self, session: &str) {
        let stop = json!({ "op": "stop_session", "session": session });
        assert_eq!(self.ask(stop).await["result"], "stopped");
    }

    /// What the list says about a session.
    async fn listed(&mut self, session: &str) -> Value {
        let reply = self.ask(json!({ "op": "list_sessions" })).await;
        let all = reply["sessions"].as_array().unwrap();
        let found = all.iter().find(|s| s["session"] == session);
        found.expect("the session is not listed").clone()
    }

    /// Waits until the list says that a session does not run, which can be a moment after its last message.
    async fn ended(&mut self, session: &str) -> Value {
        let ended = async {
            loop {
                let listed = self.listed(session).await;
                if listed["running"] == false {
                    return listed;
                }
                sleep(Duration::from_millis(10)).await;
            }
        };
        timeout(PATIENCE, ended).await.expect("it still runs")
    }

    /// On a session connection: sends a prompt and waits until it is accepted. Returns the frames that came
    /// before that.
    async fn say(&mut self, id: &str, text: &str) -> Vec<Value> {
        let say = json!({ "type": "say", "id": id, "text": text });
        self.send(&say).await;
        let mut frames = Vec::new();
        loop {
            let message = self.next().await;
            if message["type"] == "frame" {
                frames.push(message);
                continue;
            }
            assert_eq!(message, json!({ "type": "accepted", "ref": id }));
            return frames;
        }
    }

    /// The frames up to the first one of this type.
    async fn until(&mut self, kind: &str) -> Vec<Value> {
        let mut all = Vec::new();
        loop {
            let frame = self.next().await;
            assert_eq!(frame["type"], "frame", "{frame}");
            let found = frame["msg"]["type"] == kind;
            all.push(frame);
            if found {
                return all;
            }
        }
    }
}

impl Client {
    /// The frames up to the one that says that Jack runs again.
    async fn until_resumed(&mut self) -> Vec<Value> {
        let mut all = self.until("pilot_session_started").await;
        while all.last().unwrap()["msg"]["resumed"] != true {
            all.extend(self.until("pilot_session_started").await);
        }
        all
    }
}

fn kinds(frames: &[Value]) -> Vec<&str> {
    frames
        .iter()
        .map(|f| f["msg"]["type"].as_str().unwrap())
        .collect()
}

fn numbers(frames: &[Value]) -> Vec<u64> {
    frames.iter().map(|f| f["seq"].as_u64().unwrap()).collect()
}

fn last(frames: &[Value]) -> u64 {
    *numbers(frames).last().unwrap()
}

/// When the process with this number started, or `None` if there is none. Both together are one process and
/// no other.
fn started(pid: u32) -> Option<(u64, u64)> {
    // SAFETY: the struct has only numbers, for which zero is valid.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    let buffer = (&raw mut info).cast();
    // SAFETY: the buffer is valid for `size` bytes.
    let filled = unsafe { libc::proc_pidinfo(pid as i32, libc::PROC_PIDTBSDINFO, 0, buffer, size) };
    let runs = filled == size && info.pbi_status != libc::SZOMB;
    runs.then_some((info.pbi_start_tvsec, info.pbi_start_tvusec))
}

/// Works on its first turn for longer than any test takes.
fn busy() -> Value {
    json!({ "first": [[{ "say": "one" }, { "wait": 120 }]], "resumed": [] })
}

const RESUMED: [&str; 3] = [
    "pilot_turn_lost",
    "pilot_session_stopped",
    "pilot_session_started",
];

#[tokio::test(flavor = "multi_thread")]
async fn resume_after_kill_9_continues_the_numbers() {
    let mut setup = Setup::new(busy());
    let id = setup.control().await.start("shop-api", "login-fix").await;
    let mut client = setup.follow(&id, 0).await;
    let mut seen = client.say("p-1", "Fix the login").await;
    seen.extend(client.until("assistant").await);
    setup.kill();
    setup.start();

    // From the beginning: the old messages are the same, and the others come after them.
    let mut client = setup.follow(&id, 0).await;
    let mut all = client.until_resumed().await;
    assert_eq!(all[..seen.len()], seen);
    assert_eq!(kinds(&all[seen.len()..]), RESUMED);
    assert_eq!(all[seen.len() + 1]["msg"]["requested"], false);
    assert_eq!(all.last().unwrap()["msg"]["resumed"], true);
    // And from where the phone was.
    let mut back = setup.follow(&id, last(&seen)).await;
    let rest = back.until("pilot_session_started").await;
    assert_eq!(rest, all[seen.len()..]);

    all.extend(client.say("p-2", "Go on").await);
    all.extend(client.until("result").await);
    let said = all.iter().rfind(|f| f["msg"]["type"] == "assistant");
    let said = &said.unwrap()["msg"]["message"]["content"][0]["text"];
    assert_eq!(said, "You said: Go on");
    assert_eq!(numbers(&all), (1..=last(&all)).collect::<Vec<_>>());
    // The same conversation, in the same folder.
    let inits = all.iter().filter(|f| f["msg"]["type"] == "system");
    let shop = setup.root.join("alex/shop-api");
    let mut jacks = 0;
    for init in inits {
        assert_eq!(init["msg"]["session_id"], id);
        assert_eq!(init["msg"]["cwd"], shop.to_str().unwrap());
        assert_eq!(init["msg"]["name"], "login-fix");
        jacks += 1;
    }
    assert_eq!(jacks, 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_sends_no_prompt_twice() {
    let mut setup = Setup::new(busy());
    let id = setup.control().await.start("shop-api", "login-fix").await;
    let mut client = setup.follow(&id, 0).await;
    client.say("p-1", "Fix the login").await;
    client.until("assistant").await;
    // This one waits for the first turn. Jack has it already.
    client.say("p-2", "Run the tests").await;
    let both = [json!("Fix the login"), json!("Run the tests")];
    timeout(PATIENCE, async {
        while setup.received().len() < 2 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    setup.kill();
    setup.start();

    let mut client = setup.follow(&id, 0).await;
    client.until_resumed().await;
    // The phone did not hear that they had arrived, and sends them again.
    client.say("p-1", "Fix the login").await;
    client.say("p-2", "Run the tests").await;
    client.say("p-3", "Go on").await;
    client.until("result").await;
    // Jack gets its prompts in their order, so another one would be here before the last.
    let [first, second] = both;
    assert_eq!(setup.received(), [first, second, json!("Go on")]);
    let prompts = lines(&setup.root.join("state/audit.log")).into_iter();
    assert_eq!(prompts.filter(|e| e["action"] == "prompt").count(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_leaves_no_old_jack() {
    for stubborn in [false, true] {
        let mut turn = vec![json!({ "child": 120 }), json!({ "wait": 120 })];
        if stubborn {
            turn.insert(0, json!({ "ignore_term": true }));
        }
        let mut setup = Setup::new(json!({ "first": [turn], "resumed": [] }));
        let id = setup.control().await.start("shop-api", "login-fix").await;
        let mut client = setup.follow(&id, 0).await;
        client.say("p-1", "Fix the login").await;
        let seen = client.until("assistant").await;
        let said = &seen.last().unwrap()["msg"]["message"]["content"][0]["text"];
        let command = said.as_str().unwrap().strip_prefix("child ").unwrap();
        let command = Ends(command.parse().unwrap());
        let old = setup.jacks(&id)[0];
        let since = started(old);
        assert!(since.is_some());
        setup.kill();
        assert_eq!(started(old), since, "the old Jack is not busy any more");

        setup.start();
        let mut client = setup.follow(&id, last(&seen)).await;
        client.until("pilot_session_started").await;
        // Not only soon: it was gone before the new one started.
        assert_ne!(started(old), since, "the old Jack still runs");
        client.until("system").await;
        let jacks = setup.jacks(&id);
        assert_eq!(jacks.len(), 2);
        assert!(started(jacks[1]).is_some());
        // Like at the end of any session, its commands go on, and the log says so.
        assert!(started(command.0).is_some());
        let left = format!("left these running: sleep ({})", command.0);
        setup.logged(&left).await;
    }
}

/// Ends a command of a test, also when the test fails.
struct Ends(u32);

impl Drop for Ends {
    fn drop(&mut self) {
        // SAFETY: only sends a signal, to a command that runs for longer than the test.
        unsafe { libc::kill(self.0 as i32, libc::SIGKILL) };
    }
}

/// Changes the note about a Jack, as if this had been written before the crash.
fn rewrite(file: &Path, change: impl FnOnce(&mut Value)) {
    let mut note = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    change(&mut note);
    std::fs::write(file, note.to_string()).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_never_ends_a_foreign_process() {
    let setup = Setup::new(json!([]));
    let mut phone = setup.control().await;
    let id = phone.start("shop-api", "login-fix").await;
    phone.stop(&id).await;
    let mut foreign = Command::new("/bin/sleep");
    // Like Jack, so that a signal to Jack's group would reach it.
    let mut foreign = foreign.arg("120").process_group(0).spawn().unwrap();
    let pid = foreign.id();
    let _ends = Ends(pid);
    let since = started(pid).unwrap();
    let note = setup.folder(&id).join("jack.json");

    // As old as the last Jack, but another program: nobody can say what this is.
    rewrite(&note, |note| {
        note["pid"] = pid.into();
        note["started"] = json!([since.0, since.1]);
    });
    let before = phone.listed(&id).await;
    let (code, message) = phone.refused(&id).await;
    assert_eq!(code, "busy");
    assert_eq!(
        message,
        "the last Jack of this session may still be running"
    );
    assert!(foreign.try_wait().unwrap().is_none(), "it was ended");
    assert_eq!(phone.listed(&id).await, before);
    assert_eq!(setup.jacks(&id).len(), 1);
    setup.logged(&format!("process {pid} is as old as")).await;

    // The same program, but it started at another time: the old Jack is gone.
    rewrite(&note, |note| {
        note["started"] = json!([since.0, since.1 + 1]);
        note["program"] = "sleep".into();
    });
    phone.resume(&id).await;
    assert!(foreign.try_wait().unwrap().is_none(), "it was ended");
    assert_eq!(setup.note(&id)["pid"], setup.jacks_after(&id, 2).await[1]);
    phone.stop(&id).await;

    // With all three it would be the old Jack. So the two above were spared for the right reason.
    rewrite(&note, |note| {
        note["pid"] = pid.into();
        note["started"] = json!([since.0, since.1]);
        note["program"] = "sleep".into();
    });
    phone.resume(&id).await;
    assert!(foreign.try_wait().unwrap().is_some());
}

impl Setup {
    /// The Jacks of this session, as soon as there are `count`: a stand-in needs a moment to begin.
    async fn jacks_after(&self, session: &str, count: usize) -> Vec<u32> {
        let all = async {
            loop {
                let all = self.jacks(session);
                if all.len() >= count {
                    return all;
                }
                sleep(Duration::from_millis(10)).await;
            }
        };
        let all = timeout(PATIENCE, all).await.expect("no Jack started");
        assert_eq!(all.len(), count);
        all
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_is_refused_if_nothing_says_who_the_old_jack_was() {
    let setup = Setup::new(json!([]));
    let mut phone = setup.control().await;
    let (used, unused) = (
        phone.start("shop-api", "login-fix").await,
        phone.start("shop-api", "tests").await,
    );
    let mut client = setup.follow(&used, 0).await;
    client.say("p-1", "Fix the login").await;
    client.until("result").await;
    for id in [&used, &unused] {
        phone.stop(id).await;
        let note = setup.folder(id).join("jack.json");
        assert_eq!(
            std::fs::metadata(&note).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::remove_file(note).unwrap();
    }
    assert_eq!(phone.refused(&used).await.0, "busy");
    setup.logged("jack.json is missing").await;
    let note = setup.folder(&used).join("jack.json");
    std::fs::write(&note, "{").unwrap();
    private(&note, 0o600);
    assert_eq!(phone.refused(&used).await.0, "busy");
    setup.logged("jack.json is damaged").await;
    // Without a prompt, no Jack can be at work.
    phone.resume(&unused).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_is_refused_with_a_damaged_log() {
    let mut setup = Setup::new(busy());
    let mut phone = setup.control().await;
    let (damaged, good) = (
        phone.start("shop-api", "login-fix").await,
        phone.start("shop-api", "tests").await,
    );
    for id in [&damaged, &good] {
        let mut client = setup.follow(id, 0).await;
        client.say("p-1", "Fix the login").await;
        client.until("assistant").await;
    }
    setup.kill();
    let log = setup.folder(&damaged).join("0000000000000001.log");
    let text = std::fs::read_to_string(&log).unwrap();
    let text = text.replacen("\n2 {", "\n7 {", 1);
    std::fs::write(&log, &text).unwrap();
    setup.start();
    // The other one still comes back by itself.
    setup.follow(&good, 0).await.until_resumed().await;
    let mut phone = setup.control().await;
    let (code, message) = phone.refused(&damaged).await;
    assert_eq!(code, "busy");
    assert_eq!(message, "the history of this session cannot be read");
    assert_eq!(std::fs::read_to_string(&log).unwrap(), text);
    assert_eq!(setup.jacks(&damaged).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_a_session_in_a_turn_comes_back_by_itself() {
    let mut setup = Setup::new(busy());
    let mut phone = setup.control().await;
    let (turn, stuck, idle, stopped) = (
        phone.start("shop-api", "login-fix").await,
        phone.start("docs", "docs").await,
        phone.start("shop-api", "tests").await,
        phone.start("shop-api", "release").await,
    );
    for id in [&turn, &stuck] {
        let mut client = setup.follow(id, 0).await;
        client.say("p-1", "Fix the login").await;
        client.until("assistant").await;
    }
    setup.follow(&idle, 0).await.until("system").await;
    phone.stop(&stopped).await;
    setup.kill();
    // One that cannot go on does not stop the others.
    setup.trust(&["shop-api"]);
    setup.start();

    let mut client = setup.follow(&turn, 0).await;
    client.until_resumed().await;
    client.until("system").await;
    let mut phone = setup.control().await;
    assert_eq!(phone.listed(&turn).await["running"], true);
    assert_eq!(setup.resumed_by(&turn), [json!("this machine")]);
    let mut client = setup.follow(&stuck, 0).await;
    let all = client.until("pilot_session_stopped").await;
    assert_eq!(kinds(&all[all.len() - 2..]), RESUMED[..2]);
    assert_eq!(phone.refused(&stuck).await.0, "no_such_project");
    let why = format!("session {stuck} does not go on by itself");
    setup.logged(&why).await;
    // If one of these came back by itself too, that would be in the audit log before the phone.
    for id in [&idle, &stopped] {
        phone.resume(id).await;
        assert_eq!(setup.resumed_by(id), [setup.device()]);
    }

    // Now it is idle. So the next daemon does not start it again, and there is no end to this otherwise.
    setup.kill();
    setup.start();
    let mut phone = setup.control().await;
    phone.resume(&turn).await;
    let who = [json!("this machine"), setup.device()];
    assert_eq!(setup.resumed_by(&turn), who);
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_not_by_itself_after_a_person_stopped_it() {
    let mut setup = Setup::new(busy());
    let mut phone = setup.control().await;
    let id = phone.start("shop-api", "login-fix").await;
    let mut client = setup.follow(&id, 0).await;
    client.say("p-1", "Fix the login").await;
    client.until("assistant").await;
    // Jack gets some time to finish its turn, and the daemon dies before that is over.
    let stop = json!({ "op": "stop_session", "session": id, "id": 100 });
    phone.send(&stop).await;
    timeout(PATIENCE, async {
        while setup.note(&id)["stopping"] != true {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    setup.kill();
    setup.start();
    let mut phone = setup.control().await;
    assert_eq!(phone.listed(&id).await["running"], false);
    phone.resume(&id).await;
    assert_eq!(setup.resumed_by(&id), [setup.device()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_twice_at_once_starts_one_jack() {
    let setup = Setup::new(json!([]));
    let (mut one, mut two) = (setup.control().await, setup.control().await);
    let id = one.start("shop-api", "login-fix").await;
    one.stop(&id).await;
    let (first, second) = tokio::join!(one.resume(&id), two.resume(&id));
    assert_eq!(first["name"], "login-fix");
    assert_eq!(second["name"], "login-fix");
    // Once more, when it runs already.
    one.resume(&id).await;
    let mut client = setup.follow(&id, 0).await;
    let mut all = client.say("p-1", "Go on").await;
    all.extend(client.until("result").await);
    let starts = kinds(&all);
    let starts = starts.iter().filter(|kind| **kind == RESUMED[2]);
    assert_eq!(starts.count(), 2);
    assert_eq!(setup.jacks(&id).len(), 2);
    assert_eq!(setup.resumed_by(&id), [setup.device()]);
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_over_control_is_in_the_audit_log() {
    let mut setup = Setup::new(json!([]));
    let mut phone = setup.control().await;
    let id = phone.start("shop-api", "login-fix").await;
    // The stand-in is a script. Until its first message, it is not the program yet that it stays.
    setup.follow(&id, 0).await.until("system").await;
    let before = phone.listed(&id).await;
    setup.kill();
    setup.start();
    let mut phone = setup.control().await;
    let ended = phone.listed(&id).await;
    assert_eq!(ended["running"], false);

    // Without an entry, it does not happen.
    let log = setup.root.join("state/audit.log");
    private(&log, 0o644);
    let (code, message) = phone.refused(&id).await;
    assert_eq!(code, "busy");
    assert!(message.contains("cannot record"), "{message}");
    private(&log, 0o600);
    assert_eq!(phone.listed(&id).await, ended);
    assert_eq!(setup.jacks_after(&id, 1).await.len(), 1);

    let resumed = phone.resume(&id).await;
    for same in ["name", "project", "started_at"] {
        assert_eq!(resumed[same], before[same]);
    }
    assert!(resumed["seq"].as_u64() > ended["seq"].as_u64());
    let entries = lines(&log).into_iter();
    let mut entries: Vec<_> = entries.filter(|e| e["action"] == "resumed").collect();
    assert_eq!(entries.len(), 1);
    entries[0].as_object_mut().unwrap().remove("ts");
    let expected = json!({
        "who": setup.device(),
        "action": "resumed",
        "session": { "id": id, "name": "login-fix" },
    });
    assert_eq!(entries[0], expected);
}

/// A Jack that runs keeps the name of its start.
#[tokio::test(flavor = "multi_thread")]
async fn resume_starts_jack_with_the_new_name() {
    let setup = Setup::new(json!([]));
    let mut phone = setup.control().await;
    let id = phone.start("shop-api", "login-fix").await;
    let mut client = setup.follow(&id, 0).await;
    let first = client.until("system").await;
    assert_eq!(first.last().unwrap()["msg"]["name"], "login-fix");
    // With a conversation, so that the second Jack goes on with it.
    client.say("p-1", "Fix the login").await;
    client.until("result").await;

    let rename = json!({ "op": "rename_session", "session": id, "name": "shop-login" });
    let renamed = phone.ask(rename).await;
    assert_eq!(renamed["result"], "renamed", "{renamed}");
    phone.stop(&id).await;
    assert_eq!(phone.resume(&id).await["name"], "shop-login");

    client.until_resumed().await;
    let second = client.until("system").await;
    assert_eq!(second.last().unwrap()["msg"]["name"], "shop-login");
    assert_eq!(setup.goes_on(&id), [false, true]);
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_after_jack_alone_died() {
    let script = json!({ "first": [[{ "say": "one" }, { "crash": 9 }]], "resumed": [] });
    let setup = Setup::new(script);
    let mut phone = setup.control().await;
    let id = phone.start("shop-api", "login-fix").await;
    // The phone stays on this connection the whole time.
    let mut client = setup.follow(&id, 0).await;
    let mut all = client.say("p-1", "Fix the login").await;
    all.extend(client.until("pilot_session_stopped").await);
    assert_eq!(kinds(&all[all.len() - 2..]), RESUMED[..2]);
    phone.resume(&id).await;
    all.extend(client.until("pilot_session_started").await);
    assert_eq!(all.last().unwrap()["msg"]["resumed"], true);
    all.extend(client.say("p-1", "Fix the login").await);
    all.extend(client.say("p-2", "Go on").await);
    all.extend(client.until("result").await);
    assert_eq!(numbers(&all), (1..=last(&all)).collect::<Vec<_>>());
    assert_eq!(setup.received(), ["Fix the login", "Go on"]);
    assert_eq!(setup.jacks(&id).len(), 2);
    // Somebody who comes later sees the same.
    let mut late = setup.follow(&id, 0).await;
    let mut same = Vec::new();
    while same.len() < all.len() {
        same.push(late.next().await);
    }
    assert_eq!(same, all);
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_that_fails_leaves_the_session_as_it_was() {
    let setup = Setup::new(json!([]));
    let mut phone = setup.control().await;
    let id = phone.start("shop-api", "login-fix").await;
    let mut client = setup.follow(&id, 0).await;
    let mut all = client.say("p-1", "Fix the login").await;
    all.extend(client.until("result").await);
    phone.stop(&id).await;
    all.extend(client.until("pilot_session_stopped").await);
    let files = || {
        let files = std::fs::read_dir(setup.folder(&id)).unwrap();
        let files = files.map(|f| f.unwrap().path());
        let mut files: Vec<_> = files
            .map(|f| (f.clone(), std::fs::read(f).unwrap()))
            .collect();
        files.sort();
        files
    };
    let before = files();

    let jack = setup.root.join("bin/jack");
    let away = setup.root.join("bin/away");
    std::fs::rename(&jack, &away).unwrap();
    let (code, message) = phone.refused(&id).await;
    assert_eq!(
        (code.as_str(), &*message),
        ("busy", "Jack could not be started")
    );
    std::fs::rename(&away, &jack).unwrap();
    setup.trust(&["docs"]);
    assert_eq!(phone.refused(&id).await.0, "no_such_project");
    setup.trust(&["shop-api", "docs"]);
    let shop = setup.root.join("alex/shop-api");
    std::fs::rename(&shop, setup.root.join("alex/moved")).unwrap();
    std::os::unix::fs::symlink(setup.root.join("alex/docs"), &shop).unwrap();
    assert_eq!(phone.refused(&id).await.0, "no_such_project");
    std::fs::remove_file(&shop).unwrap();
    std::fs::rename(setup.root.join("alex/moved"), &shop).unwrap();
    // The name was free in the meantime.
    let other = phone.start("docs", "login-fix").await;
    let (code, message) = phone.refused(&id).await;
    assert_eq!(code, "busy");
    assert_eq!(message, "another open session has this name");
    phone.stop(&other).await;
    assert!(files() == before, "a failed try has changed something");

    phone.resume(&id).await;
    all.extend(client.say("p-2", "Go on").await);
    all.extend(client.until("result").await);
    assert_eq!(numbers(&all), (1..=last(&all)).collect::<Vec<_>>());
    assert_eq!(setup.jacks(&id).len(), 2);
}

/// To a process that this test has started, itself or through its daemon.
fn signal(process: u32, signal: i32) {
    // SAFETY: only sends a signal.
    assert_eq!(unsafe { libc::kill(process as i32, signal) }, 0);
}

fn number(note: &Value) -> u32 {
    u32::try_from(note["pid"].as_u64().unwrap()).unwrap()
}

/// What Jack said last.
fn said(frames: &[Value]) -> &str {
    let said = frames.iter().rfind(|f| f["msg"]["type"] == "assistant");
    let said = &said.unwrap()["msg"]["message"]["content"][0]["text"];
    said.as_str().unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_a_session_that_never_had_a_prompt() {
    let mut setup = Setup::new(json!([]));
    let mut phone = setup.control().await;
    let (killed, stopped) = (
        phone.start("shop-api", "login-fix").await,
        phone.start("docs", "docs").await,
    );
    for id in [&killed, &stopped] {
        setup.follow(id, 0).await.until("system").await;
    }
    phone.stop(&stopped).await;
    setup.kill();
    setup.start();

    let mut phone = setup.control().await;
    for (id, project) in [(&killed, "shop-api"), (&stopped, "docs")] {
        // Twice without a prompt in between, and then with a conversation.
        for _ in 0..2 {
            assert_eq!(phone.resume(id).await["running"], true);
            let mut client = setup.follow(id, 0).await;
            client.until_resumed().await;
            client.until("system").await;
            phone.stop(id).await;
        }
        phone.resume(id).await;
        assert!(setup.conversation(id).is_none());
        let mut client = setup.follow(id, 0).await;
        let mut all = client.say("p-1", "Fix the login").await;
        all.extend(client.until("result").await);
        assert_eq!(said(&all), "You said: Fix the login");
        assert_eq!(numbers(&all), (1..=last(&all)).collect::<Vec<_>>());
        let folder = setup.root.join("alex").join(project);
        for init in all.iter().filter(|f| f["msg"]["type"] == "system") {
            assert_eq!(init["msg"]["session_id"], *id);
            assert_eq!(init["msg"]["cwd"], folder.to_str().unwrap());
        }
        assert_eq!(number(&setup.note(id)), setup.jacks(id)[3]);
        phone.stop(id).await;
        phone.resume(id).await;
        client.until_resumed().await;
        client.say("p-2", "Go on").await;
        assert_eq!(said(&client.until("result").await), "You said: Go on");
        assert_eq!(setup.goes_on(id), [false, false, false, false, true]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_after_kill_9_before_jack_saved_anything() {
    let script = json!({ "first": [[{ "unsaved": 120 }]], "resumed": [] });
    let mut setup = Setup::new(script);
    let id = setup.control().await.start("shop-api", "login-fix").await;
    let mut client = setup.follow(&id, 0).await;
    let mut seen = client.until("system").await;
    seen.extend(client.say("p-1", "Fix the login").await);
    // It can come before or after the answer.
    if !kinds(&seen).contains(&"pilot_prompt") {
        seen.extend(client.until("pilot_prompt").await);
    }
    timeout(PATIENCE, async {
        while setup.received().is_empty() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    let old = setup.jacks(&id)[0];
    let since = started(old);
    setup.kill();
    assert!(since.is_some());
    assert_eq!(started(old), since, "the old Jack is not busy any more");
    assert!(setup.conversation(&id).is_none());
    setup.start();

    // By itself, like every session in a turn.
    let mut client = setup.follow(&id, 0).await;
    let mut all = client.until_resumed().await;
    assert_ne!(started(old), since, "the old Jack still runs");
    assert_eq!(all[..seen.len()], seen);
    assert_eq!(kinds(&all[seen.len()..]), RESUMED);
    all.extend(client.until("system").await);
    let jacks = setup.jacks(&id);
    assert_eq!(jacks.len(), 2);
    assert_eq!(number(&setup.note(&id)), jacks[1]);
    // The phone sends the lost prompt again, and Jack does not get it.
    all.extend(client.say("p-1", "Fix the login").await);
    all.extend(client.say("p-2", "Go on").await);
    all.extend(client.until("result").await);
    assert_eq!(said(&all), "You said: Go on");
    assert_eq!(numbers(&all), (1..=last(&all)).collect::<Vec<_>>());
    assert_eq!(setup.received(), ["Fix the login", "Go on"]);
    assert_eq!(setup.goes_on(&id), [false, false]);
    let why = format!("Jack has no conversation for session {id} yet");
    setup.logged(&why).await;
}

/// The old Jack has saved nothing when the daemon dies, and does it only when it is ended. Whoever looks for
/// the conversation before that finds none, and would begin a second one.
#[tokio::test(flavor = "multi_thread")]
async fn resume_asks_for_the_conversation_after_the_old_jack_is_gone() {
    let script = json!({
        "first": [[{ "unsaved": 120 }]],
        "resumed": [],
        "saves_at_end": true,
    });
    let mut setup = Setup::new(script);
    let id = setup.control().await.start("shop-api", "login-fix").await;
    let mut client = setup.follow(&id, 0).await;
    client.until("system").await;
    client.say("p-1", "Fix the login").await;
    timeout(PATIENCE, async {
        while setup.received().is_empty() {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    setup.kill();
    assert!(setup.conversation(&id).is_none());
    setup.start();

    let mut client = setup.follow(&id, 0).await;
    client.until_resumed().await;
    assert!(setup.conversation(&id).is_some());
    let mut frames = client.say("p-2", "Go on").await;
    frames.extend(client.until("result").await);
    assert_eq!(said(&frames), "You said: Go on");
    assert_eq!(setup.goes_on(&id), [false, true]);
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_begins_no_conversation_if_there_may_be_one() {
    let setup = Setup::new(json!([]));
    let mut phone = setup.control().await;
    let (answered, unanswered) = (
        phone.start("shop-api", "login-fix").await,
        phone.start("shop-api", "tests").await,
    );
    let mut client = setup.follow(&answered, 0).await;
    client.say("p-1", "Fix the login").await;
    client.until("result").await;
    phone.stop(&answered).await;
    let mut client = setup.follow(&unanswered, 0).await;
    client.until("system").await;
    // Frozen, it cannot save the prompt any more.
    let jack = setup.jacks(&unanswered)[0];
    signal(jack, libc::SIGSTOP);
    client.say("p-1", "Run the tests").await;
    signal(jack, libc::SIGKILL);
    client.until("pilot_session_stopped").await;

    let cannot = ("busy".to_string(), "Jack could not be started".to_string());
    // The log has an answer, so there was a conversation.
    let file = setup.conversation(&answered).unwrap();
    let away = setup.root.join("away");
    std::fs::rename(&file, &away).unwrap();
    assert_eq!(phone.refused(&answered).await, cannot);
    let why = format!("Jack has answered in session {answered}, but");
    setup.logged(&why).await;

    // Here there is no answer. But nobody can look.
    let projects = setup.root.join("alex/.jack/projects");
    private(&projects, 0);
    let refused = phone.refused(&unanswered).await;
    private(&projects, 0o700);
    assert_eq!(refused, cannot);
    setup.logged("cannot look for conversations in").await;
    // And the last Jack may have saved it elsewhere.
    let note = setup.folder(&unanswered).join("jack.json");
    let config = setup.root.join("alex/.jack");
    rewrite(&note, |note| note["jack_config"] = "/elsewhere".into());
    assert_eq!(phone.refused(&unanswered).await, cannot);
    let why = format!("the conversation of session {unanswered} may be in /elsewhere");
    setup.logged(&why).await;
    for id in [&answered, &unanswered] {
        assert_eq!(phone.listed(id).await["running"], false);
        assert_eq!(setup.jacks(id).len(), 1);
    }

    // One below another folder does not help this Jack, and is not left behind for a new one.
    let other = projects.join("-elsewhere");
    std::fs::create_dir(&other).unwrap();
    let other = other.join(format!("{unanswered}.jsonl"));
    std::fs::write(&other, "{}\n").unwrap();
    phone.resume(&unanswered).await;
    client.until("pilot_session_stopped").await;
    let why = format!("No conversation found with session ID: {unanswered}");
    setup.logged(&why).await;
    assert_eq!(setup.goes_on(&unanswered), [false, true]);
    assert_eq!(std::fs::read_to_string(&other).unwrap(), "{}\n");

    // Without all that, both go on.
    std::fs::rename(&away, &file).unwrap();
    std::fs::remove_file(&other).unwrap();
    rewrite(&note, |note| note["jack_config"] = json!(config));
    for id in [&answered, &unanswered] {
        phone.resume(id).await;
        let mut client = setup.follow(id, 0).await;
        client.say("p-2", "Go on").await;
        let all = client.until("result").await;
        assert!(!all.is_empty());
    }
    assert_eq!(setup.goes_on(&answered), [false, true]);
    assert_eq!(setup.goes_on(&unanswered), [false, true, false]);
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_that_jack_refuses_is_explained_only_on_this_mac() {
    let end = "the reason\u{1b}[2J\nis at the end";
    let said = format!("the beginning{}{end}", "\u{e4}".repeat(3000));
    let setup = Setup::new(json!({ "first": [], "resumed": [], "fails": said }));
    let mut phone = setup.control().await;
    let id = phone.start("shop-api", "login-fix").await;
    let mut client = setup.follow(&id, 0).await;
    client.say("p-1", "Fix the login").await;
    client.until("result").await;
    phone.stop(&id).await;
    client.until("pilot_session_stopped").await;

    let mut told = vec![phone.resume(&id).await];
    told.extend(client.until("pilot_session_stopped").await);
    let end = r"the reason\u001b[2J\u000ais at the end";
    setup.logged(end).await;
    let log = setup.running.as_ref().unwrap().log();
    let line = log.lines().find(|line| line.contains(end)).unwrap();
    let start = format!("the Jack of session {id} ended before it was ready (exit status: 1): ...");
    assert!(line.starts_with(&start), "{line}");
    assert!(!log.contains("the beginning"));
    assert!(line.chars().count() < 1200);
    // One try, and it ends like any other Jack.
    assert_eq!(setup.jacks(&id).len(), 2);
    told.push(phone.ended(&id).await);
    // Somebody who comes later gets no more than that.
    let mut late = setup.follow(&id, 0).await;
    late.until_resumed().await;
    told.extend(late.until("pilot_session_stopped").await);
    let told = json!(told).to_string();
    for text in ["the reason", "\u{e4}", "exit status"] {
        assert!(!told.contains(text), "{told}");
    }
}

/// So fast that the daemon may not even see it run.
#[tokio::test(flavor = "multi_thread")]
async fn resume_with_a_jack_that_ends_at_once_is_explained_too() {
    let setup = Setup::new(json!([]));
    let mut phone = setup.control().await;
    let id = phone.start("shop-api", "login-fix").await;
    setup.follow(&id, 0).await.until("system").await;
    phone.stop(&id).await;
    let jack = setup.root.join("bin/jack");
    std::fs::rename(&jack, setup.root.join("bin/jack.py")).unwrap();
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in *{id}*) echo 'no room left' >&2; exit 1;; esac\n\
         exec /usr/bin/python3 '{}' \"$@\"\n",
        setup.root.join("bin/jack.py").display()
    );
    std::fs::write(&jack, script).unwrap();
    private(&jack, 0o700);
    let resume = json!({ "op": "resume_session", "session": id });
    let reply = phone.ask(resume).await.to_string();
    setup.logged("no room left").await;
    assert!(!reply.contains("no room left"), "{reply}");
    phone.ended(&id).await;
}

/// The conversations that Jack sent to the scripted model, in their order.
type Asked = Arc<Mutex<Vec<String>>>;

/// Answers everything with a short text, after a second.
fn scripted_model() -> (String, Asked) {
    fn answer(stream: std::net::TcpStream, asked: &Asked) -> std::io::Result<()> {
        let mut reader = BufReader::new(stream);
        let mut length = 0;
        loop {
            let mut line = String::new();
            if reader.read_line(&mut line)? == 0 || line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap_or(0);
                }
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body)?;
        let request: Value = serde_json::from_slice(&body).unwrap_or_default();
        // Jack also asks for side jobs, which may have only a short answer.
        if request["max_tokens"].as_u64() > Some(4096) {
            asked.lock().unwrap().push(request["messages"].to_string());
        }
        std::thread::sleep(Duration::from_secs(1));
        let events = [
            json!({ "type": "message_start", "message": {
                "id": "msg_pilot", "type": "message", "role": "assistant", "content": [],
                "model": "scripted", "stop_reason": null, "stop_sequence": null,
                "usage": { "input_tokens": 1, "output_tokens": 0 },
            } }),
            json!({ "type": "content_block_start", "index": 0,
                "content_block": { "type": "text", "text": "" } }),
            json!({ "type": "content_block_delta", "index": 0,
                "delta": { "type": "text_delta", "text": "Marmalade." } }),
            json!({ "type": "content_block_stop", "index": 0 }),
            json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" },
                "usage": { "input_tokens": 1, "output_tokens": 1 } }),
            json!({ "type": "message_stop" }),
        ];
        let event = |e: &Value| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap());
        let body: String = events.iter().map(event).collect();
        write!(
            reader.into_inner(),
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    let asked = Asked::default();
    let all = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let asked = asked.clone();
            std::thread::spawn(move || answer(stream, &asked));
        }
    });
    (format!("http://{address}"), all)
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts the real Jack"]
async fn real_jack_knows_the_conversation_after_kill_9() {
    let (model, asked) = scripted_model();
    let asked = || asked.lock().unwrap().clone();
    let mut setup = Setup::with(None, model);
    let id = setup.control().await.start("shop-api", "login-fix").await;
    let mut client = setup.follow(&id, 0).await;
    client.say("p-1", "Name one thing for breakfast.").await;
    client.until("result").await;
    let before = asked().len();
    client.say("p-2", "Name one more.").await;
    timeout(PATIENCE, async {
        while asked().len() == before {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    // In the second turn: the model has not answered yet.
    let note = setup.note(&id);
    let old = u32::try_from(note["pid"].as_u64().unwrap()).unwrap();
    let since = started(old);
    assert!(since.is_some());
    setup.kill();
    println!("the old Jack is {}", note["program"]);
    setup.start();
    let mut client = setup.follow(&id, 0).await;
    let all = client.until_resumed().await;
    assert_eq!(kinds(&all[all.len() - 3..]), RESUMED);
    assert_ne!(started(old), since, "the old Jack still runs");
    let before = asked().len();
    client.say("p-3", "What did I ask you before?").await;
    let all = client.until("result").await;
    assert_eq!(all.last().unwrap()["msg"]["subtype"], "success");
    let asked = asked();
    assert_eq!(asked.len(), before + 1, "it was not idle");
    let last = asked.last().unwrap();
    for text in [
        "Name one thing for breakfast.",
        "Marmalade.",
        "What did I ask you before?",
    ] {
        assert!(last.contains(text), "{text}: {last}");
    }
    println!(
        "the lost prompt is in the conversation: {}",
        last.contains("Name one more.")
    );
}

/// Asks the real Jack something in a session that has just been resumed.
async fn real_answer(client: &mut Client, id: &str) -> Vec<Value> {
    let mut all = client.say(id, "Name one thing for breakfast.").await;
    all.extend(client.until("result").await);
    assert_eq!(all.last().unwrap()["msg"]["subtype"], "success");
    assert_eq!(said(&all), "Marmalade.");
    all
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts the real Jack"]
async fn real_jack_resumes_a_session_that_never_had_a_prompt() {
    let (model, asked) = scripted_model();
    let mut setup = Setup::with(None, model);
    let id = setup.control().await.start("shop-api", "login-fix").await;
    setup.follow(&id, 0).await.until("system").await;
    setup.kill();
    assert!(setup.conversation(&id).is_none());
    setup.start();
    let mut phone = setup.control().await;
    phone.resume(&id).await;
    let mut client = setup.follow(&id, 0).await;
    let all = real_answer(&mut client, "p-1").await;
    assert_eq!(numbers(&all), (1..=last(&all)).collect::<Vec<_>>());
    // From now on there is a conversation, and Jack goes on with it.
    let file = setup.conversation(&id).unwrap();
    let before = std::fs::read(&file).unwrap();
    phone.stop(&id).await;
    phone.resume(&id).await;
    client.until_resumed().await;
    client.say("p-2", "And one more?").await;
    let all = client.until("result").await;
    assert_eq!(all.last().unwrap()["msg"]["subtype"], "success");
    let asked = asked.lock().unwrap().clone();
    assert!(asked
        .last()
        .unwrap()
        .contains("Name one thing for breakfast."));
    assert!(std::fs::read(&file).unwrap().starts_with(&before));
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts the real Jack"]
async fn real_jack_comes_back_after_kill_9_before_it_saved_anything() {
    let (model, asked) = scripted_model();
    let mut setup = Setup::with(None, model);
    let id = setup.control().await.start("shop-api", "login-fix").await;
    let mut client = setup.follow(&id, 0).await;
    client.until("system").await;
    let old = number(&setup.note(&id));
    // Frozen, it cannot save the prompt any more. Without its daemon the system would wake it up, so it has
    // to end before that, and the daemon must not see it.
    signal(old, libc::SIGSTOP);
    client.say("p-1", "This one gets lost.").await;
    signal(setup.running.as_ref().unwrap().child.id(), libc::SIGSTOP);
    signal(old, libc::SIGKILL);
    setup.kill();
    assert!(setup.conversation(&id).is_none());
    setup.start();
    let mut client = setup.follow(&id, 0).await;
    let mut all = client.until_resumed().await;
    assert_eq!(kinds(&all[all.len() - 3..]), RESUMED);
    all.extend(client.say("p-1", "This one gets lost.").await);
    all.extend(real_answer(&mut client, "p-2").await);
    assert_eq!(numbers(&all), (1..=last(&all)).collect::<Vec<_>>());
    let asked = asked.lock().unwrap().join("");
    assert!(!asked.contains("This one gets lost."), "{asked}");
}
