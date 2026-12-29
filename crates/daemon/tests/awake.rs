//! The Mac stays awake during a turn. `pmset` tells who keeps it awake, by the name of the program. So
//! each test copies this test program to the name `jack-pilot` and runs its daemon part from there.

use std::io::{BufRead, BufReader};
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use jack_pilot::audit::{self, Action, Who};
use jack_pilot::session::{Manager, Prompt, Session, Settings, Times};
use jack_pilot::state::State;
use serde_json::{json, Value};

/// Names the temporary folder for the daemon part. Without it, that part does not run.
const DAEMON_DIR: &str = "JACK_PILOT_AWAKE_TEST_DIR";
const FAKE_JACK: &str = include_str!("fake_jack/jack.py");
/// How soon macOS has to know that a turn began, or that the last one ended.
const SOON: Duration = Duration::from_secs(5);
/// For everything that only has to happen at some time.
const LIMIT: Duration = Duration::from_secs(60);

/// How many assertions macOS holds for this process because of Jack.
fn assertions(pid: u32) -> usize {
    let mut pmset = Command::new("/usr/bin/pmset");
    let out = pmset.args(["-g", "assertions"]).output().unwrap();
    assert!(out.status.success());
    let owner = format!("pid {pid}(jack-pilot): ");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|line| line.trim_start().starts_with(&owner))
        .filter(|line| line.contains(r#" PreventUserIdleSystemSleep named: "Jack is working""#))
        .count()
}

/// Waits until macOS holds `count` assertions for this process.
fn wait_for(pid: u32, count: usize) {
    let begin = Instant::now();
    loop {
        let now = assertions(pid);
        if now == count {
            return;
        }
        let late = begin.elapsed() > SOON;
        assert!(!late, "{now} assertions instead of {count}");
        std::thread::sleep(Duration::from_millis(50));
    }
}

struct Daemon {
    state: State,
    manager: Manager,
    shop: PathBuf,
}

impl Daemon {
    /// `None` in the test itself, whose daemon part has then run as a process of its own.
    fn here(test: &str, script: &Value) -> Option<Self> {
        if let Some(dir) = std::env::var_os(DAEMON_DIR) {
            return Some(Self::open(Path::new(&dir)));
        }
        let dir = tempfile::tempdir().unwrap();
        assert!(command(test, dir.path(), script)
            .status()
            .unwrap()
            .success());
        None
    }

    fn open(root: &Path) -> Self {
        let mut state = State::open(&root.join("state")).unwrap();
        let shop = root.join("shop-api");
        let mut config = state.config().clone();
        config.projects = vec![shop.clone()];
        state.set_config(config).unwrap();
        let settings = Settings {
            jack: root.join("jack"),
            guard: env!("CARGO_BIN_EXE_jack-pilot").into(),
            times: Times::default(),
        };
        let manager = Manager::open(settings, &state).unwrap();
        Self {
            state,
            manager,
            shop,
        }
    }

    async fn start(&self) -> Arc<Session> {
        let new = self.manager.new_session(None, &self.shop);
        let new = new.unwrap_or_else(|e| panic!("{e}"));
        let id = new.id().to_string();
        let action = Action::Started {
            session: named(&id),
        };
        let recorded = self.state.audit().record(Who::ThisMachine, action).unwrap();
        let started = self.manager.start(recorded, new);
        let started = tokio::time::timeout(LIMIT, started).await.unwrap();
        started.unwrap_or_else(|e| panic!("{e}: {}", e.detail()))
    }

    async fn prompt(&self, session: &Arc<Session>) {
        static NEXT: AtomicUsize = AtomicUsize::new(1);
        let text = "Run the tests again";
        let prompt = Prompt {
            id: format!("p-{}", NEXT.fetch_add(1, Ordering::Relaxed)),
            text: text.into(),
            author: None,
        };
        let (id, audit) = (session.id().to_string(), self.state.audit());
        let record = move || {
            let session = named(&id);
            audit.record(Who::ThisMachine, Action::Prompt { session, text })
        };
        session.prompt(prompt, record).await.unwrap();
    }
}

fn named(id: &str) -> audit::Session<'_> {
    let name = "login-fix";
    audit::Session { id, name }
}

fn in_turn(session: &Session) -> bool {
    *session.in_turn().borrow()
}

async fn turn_is_over(session: &Session) {
    let mut in_turn = session.in_turn();
    let over = in_turn.wait_for(|running| !running);
    tokio::time::timeout(LIMIT, over).await.unwrap().unwrap();
}

/// Waits until the stand-in has said `text`.
async fn has_said(session: &Session, text: &str) {
    let (_, mut follower) = session.follow(0).unwrap();
    let said = async {
        loop {
            assert!(follower.wait().await, "the session ended early");
            for frame in follower.read().unwrap() {
                let frame: Value = serde_json::from_str(&frame).unwrap();
                if frame["msg"]["message"]["content"][0]["text"] == text {
                    return;
                }
            }
        }
    };
    tokio::time::timeout(LIMIT, said).await.unwrap();
}

/// The daemon part of `test`, in a new folder with all it needs.
fn command(test: &str, dir: &Path, script: &Value) -> Command {
    let root = dir.canonicalize().unwrap();
    let (shop, state, config) = (
        root.join("shop-api"),
        root.join("state"),
        root.join("jack-config"),
    );
    for folder in [&shop, &state, &config] {
        let mut private = std::fs::DirBuilder::new();
        private.mode(0o700).create(folder).unwrap();
    }
    // As if Time Machine left this folder out already, so that nobody has to ask it to.
    let excluded = "62706c69737430305f1011636f6d2e6170706c652e6261636b757064\
                    08000000000000010100000000000000010000000000000000000000000000001c";
    let mut xattr = Command::new("/usr/bin/xattr");
    let item = "com.apple.metadata:com_apple_backup_excludeItem";
    xattr.args(["-w", "-x", item, excluded]).arg(&state);
    assert!(xattr.status().unwrap().success());

    let trusted = json!([shop]).to_string();
    std::fs::write(config.join("trusted-workspaces.json"), trusted).unwrap();
    std::fs::write(root.join("script.json"), script.to_string()).unwrap();
    std::fs::write(root.join("jack"), FAKE_JACK).unwrap();
    let private = std::fs::Permissions::from_mode(0o700);
    std::fs::set_permissions(root.join("jack"), private).unwrap();
    let program = root.join("jack-pilot");
    std::fs::copy(std::env::current_exe().unwrap(), &program).unwrap();

    let mut command = Command::new(program);
    command
        .args(["--exact", test, "--nocapture"])
        .env(DAEMON_DIR, &root)
        .env("JACK_CONFIG_DIR", &config)
        .env("JACK_BASE_URL", "http://192.0.2.10")
        .env("JACK_MODEL", "example");
    command
}

// `pmset` blocks a thread, and the daemon needs another one meanwhile.
#[tokio::test(flavor = "multi_thread")]
async fn awake_only_during_a_turn() {
    // The second turn ends in a crash.
    let script = json!([[{ "wait": 3 }], [{ "wait": 3 }, { "crash": 9 }]]);
    let Some(daemon) = Daemon::here("awake_only_during_a_turn", &script) else {
        return;
    };
    let me = std::process::id();
    let session = daemon.start().await;
    for _ in 0..2 {
        assert_eq!(assertions(me), 0);
        daemon.prompt(&session).await;
        wait_for(me, 1);
        assert!(in_turn(&session), "the assertion came too late");
        turn_is_over(&session).await;
        wait_for(me, 0);
    }
    assert!(session.ended().await.unwrap().in_turn);
}

#[tokio::test(flavor = "multi_thread")]
async fn awake_during_a_turn_after_a_resume() {
    let script = json!({ "first": [[{ "crash": 9 }]], "resumed": [[{ "wait": 3 }]] });
    let Some(daemon) = Daemon::here("awake_during_a_turn_after_a_resume", &script) else {
        return;
    };
    let me = std::process::id();
    let ended = daemon.start().await;
    daemon.prompt(&ended).await;
    assert!(ended.ended().await.unwrap().in_turn);
    wait_for(me, 0);
    let audit = daemon.state.audit();
    let record = move |session: &Session| {
        let id = session.id().to_string();
        let session = named(&id);
        let recorded = audit.record(Who::ThisMachine, Action::Resumed { session });
        Ok(recorded.unwrap())
    };
    let resumed = daemon.manager.resume(ended.id(), record);
    let resumed = tokio::time::timeout(LIMIT, resumed).await.unwrap();
    let session = resumed.unwrap_or_else(|e| panic!("{e}: {}", e.detail()));
    assert_eq!(assertions(me), 0);
    daemon.prompt(&session).await;
    wait_for(me, 1);
    assert!(in_turn(&session), "the assertion came too late");
    turn_is_over(&session).await;
    wait_for(me, 0);
}

/// What the daemon part prints before the number of its Jack.
const JACK: &str = "jack runs as ";
/// What the stand-in says before it waits in its turn.
const WAITING: &str = "waiting";

/// Ends a process with everything the test left of it, also when the test fails.
struct Ends(Child, Option<i32>);

impl Drop for Ends {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
        if let Some(jack) = self.1 {
            // SAFETY: only sends a signal, to the stand-in that waits in its turn.
            unsafe { libc::kill(jack, libc::SIGKILL) };
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn awake_ends_with_the_process() {
    let test = "awake_ends_with_the_process";
    if std::env::var_os(DAEMON_DIR).is_some() {
        let daemon = Daemon::here(test, &json!([])).unwrap();
        let session = daemon.start().await;
        daemon.prompt(&session).await;
        // The turn counts from the prompt on, but the stand-in may still be starting. If the daemon
        // ended now, the stand-in would end too, at its first message into a closed pipe.
        has_said(&session, WAITING).await;
        println!("{JACK}{}", session.pid().unwrap());
        return std::future::pending().await;
    }
    let dir = tempfile::tempdir().unwrap();
    // After this message the stand-in writes nothing until the wait is over.
    let script = json!([[{ "say": WAITING }, { "wait": 120 }]]);
    let mut daemon = command(test, dir.path(), &script);
    let mut daemon = Ends(daemon.stdout(Stdio::piped()).spawn().unwrap(), None);
    let mut lines = BufReader::new(daemon.0.stdout.take().unwrap()).lines();
    let jack = lines.find_map(|l| l.unwrap().split_once(JACK)?.1.parse().ok());
    let jack: i32 = jack.expect("the daemon ended early");
    daemon.1 = Some(jack);
    let pid = daemon.0.id();
    wait_for(pid, 1);

    // This is SIGKILL: no code of the daemon runs any more.
    daemon.0.kill().unwrap();
    daemon.0.wait().unwrap();
    wait_for(pid, 0);
    // SAFETY: signal 0 only asks whether the process exists.
    assert_eq!(unsafe { libc::kill(jack, 0) }, 0, "Jack ended as well");
}

#[tokio::test(flavor = "multi_thread")]
async fn awake_until_the_last_turn_ends() {
    let script = json!([[{ "wait": 2 }], [{ "wait": 3 }]]);
    let Some(daemon) = Daemon::here("awake_until_the_last_turn_ends", &script) else {
        return;
    };
    let me = std::process::id();
    let (short, long) = (daemon.start().await, daemon.start().await);
    daemon.prompt(&short).await;
    // The second prompt waits for the first turn. Between the two the Mac stays awake too.
    daemon.prompt(&long).await;
    daemon.prompt(&long).await;
    wait_for(me, 1);

    let mut alone = 0;
    loop {
        // In this order, so that the long session was in a turn during the whole look.
        let others = in_turn(&short);
        let held = assertions(me);
        if !in_turn(&long) {
            break;
        }
        assert_eq!(held, 1, "the other session in a turn: {others}");
        alone += usize::from(!others);
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(alone > 0, "the turns did not overlap as planned");
    wait_for(me, 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn own_turn_keeps_the_mac_awake() {
    let script = json!([[{ "own": [{ "say": "by itself" }, { "wait": 3 }] }]]);
    let Some(daemon) = Daemon::here("own_turn_keeps_the_mac_awake", &script) else {
        return;
    };
    let me = std::process::id();
    let session = daemon.start().await;
    daemon.prompt(&session).await;
    // The turn of the prompt is over by then.
    has_said(&session, "by itself").await;
    let mut turn = session.in_turn();
    let begun = turn.wait_for(|running| *running);
    tokio::time::timeout(LIMIT, begun).await.unwrap().unwrap();
    wait_for(me, 1);
    assert!(in_turn(&session), "the assertion came too late");
    turn_is_over(&session).await;
    wait_for(me, 0);
}
