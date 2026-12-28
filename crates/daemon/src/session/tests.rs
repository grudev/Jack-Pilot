//! Sessions with a stand-in for Jack. No test here has a client: a session needs only the daemon.

use std::io::{BufRead, BufReader};
use std::os::fd::AsRawFd;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use serde_json::{json, Value};

use super::*;
use crate::audit::{self, Action, Recorded, Who};
use crate::state::{self, tests::private_tempdir};

const FAKE_JACK: &str = include_str!("../../tests/fake_jack/jack.py");
/// Gives the launcher the answers it wants. The real guard has tests of its own.
const GUARD: &str = "#!/bin/sh
grep -Eq '[.]git/|[.]jack/|[.]mcp|/state/' && exit 2
echo 'jack-pilot-guard: allowed'
";
/// For a stand-in that is a script: it knows nothing of a private line.
const OLD: &str =
    "case \"$1\" in --bridge-fd) echo \"error: unknown option '$1'\" >&2; exit 1;; esac\n";
/// Names the folder for a test that runs as a process of its own.
pub(super) const CHILD_DIR: &str = "JACK_PILOT_SESSION_TEST_DIR";

pub(super) const TIMES: Times = Times {
    first: Duration::from_secs(30),
    close: Duration::from_secs(10),
    term: Duration::from_secs(5),
    settle: Duration::from_millis(300),
    look: Duration::from_millis(50),
};

/// Jack's settings folder for all tests of this process, and for no other process: a second run at the
/// same time would write the same list. The daemon finds it like Jack does, in the environment, and
/// that is one for all threads.
fn jack_config() -> &'static Path {
    static CONFIG: OnceLock<PathBuf> = OnceLock::new();
    /// Nothing drops what is in a `static`.
    extern "C" fn remove() {
        if let Some(config) = CONFIG.get() {
            let _ = std::fs::remove_dir_all(config);
        }
    }
    CONFIG.get_or_init(|| {
        let config = if let Some(own) = std::env::var_os(CHILD_DIR) {
            let config = Path::new(&own).join("session-jack-config");
            std::fs::create_dir_all(&config).unwrap();
            config
        } else {
            let config = tempfile::TempDir::with_prefix("session-jack-config-");
            let config = config.unwrap().keep();
            // SAFETY: the function takes nothing, does not unwind and lives as long as the program.
            assert_eq!(unsafe { libc::atexit(remove) }, 0);
            config
        };
        std::fs::write(config.join("trusted-workspaces.json"), "[]").unwrap();
        std::env::set_var("JACK_CONFIG_DIR", &config);
        std::env::set_var("JACK_BASE_URL", "http://192.0.2.10");
        std::env::set_var("JACK_MODEL", "example");
        config
    })
}

fn trust(folder: &Path) {
    static ONE_AT_A_TIME: Mutex<()> = Mutex::new(());
    let _lock = ONE_AT_A_TIME.lock().unwrap_or_else(PoisonError::into_inner);
    let file = jack_config().join("trusted-workspaces.json");
    let mut list: Vec<PathBuf> = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    // Entries of folders that do not exist stay: another test may have moved its own away for a moment.
    list.push(folder.into());
    let new = file.with_extension("new");
    std::fs::write(&new, serde_json::to_vec(&list).unwrap()).unwrap();
    std::fs::rename(&new, &file).unwrap();
}

pub(super) struct Setup {
    pub root: PathBuf,
    pub shop: PathBuf,
    pub state: state::State,
    pub manager: Manager,
    pub _dir: Option<tempfile::TempDir>,
}

impl Setup {
    /// `script` is what the stand-in plays; see there.
    pub fn new(script: Value, times: Times) -> Self {
        let dir = private_tempdir();
        let mut setup = Self::in_folder(dir.path(), script, times);
        setup._dir = Some(dir);
        setup
    }

    pub fn in_folder(dir: &Path, script: Value, times: Times) -> Self {
        let root = dir.canonicalize().unwrap();
        let shop = root.join("shop-api");
        std::fs::create_dir(&shop).unwrap();
        for (name, text) in [("jack", FAKE_JACK), ("guard", GUARD)] {
            let private = std::fs::Permissions::from_mode(0o700);
            std::fs::write(root.join(name), text).unwrap();
            std::fs::set_permissions(root.join(name), private).unwrap();
        }
        std::fs::write(root.join("script.json"), script.to_string()).unwrap();
        Self::again(&root, times)
    }

    /// As a daemon that starts again finds it.
    pub fn again(root: &Path, times: Times) -> Self {
        let (root, shop) = (root.to_path_buf(), root.join("shop-api"));
        // A process of its own has its own list.
        trust(&shop);
        // The folder stays locked until the last events of the daemon before are on the disk.
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut state = loop {
            match state::tests::open(&root.join("state")) {
                Err(e) if e.to_string().contains("already uses") && Instant::now() < deadline => {
                    std::thread::sleep(Duration::from_millis(5));
                }
                state => break state.unwrap(),
            }
        };
        let mut config = state.config().clone();
        config.projects = vec![shop.clone()];
        state.set_config(config).unwrap();
        let settings = Settings {
            jack: root.join("jack"),
            guard: root.join("guard"),
            times,
        };
        let manager = Manager::open(settings, &state).unwrap();
        Self {
            root,
            shop,
            state,
            manager,
            _dir: None,
        }
    }

    pub fn record(&self, action: Action<'_>) -> Recorded {
        self.state.audit().record(Who::ThisMachine, action).unwrap()
    }

    async fn start_in(&self, folder: &Path) -> Result<Arc<Session>, Error> {
        let new = self.manager.new_session(None, folder)?;
        let id = new.id().to_string();
        let session = named(&id);
        let recorded = self.record(Action::Started { session });
        within(self.manager.start(recorded, new)).await
    }

    pub async fn start(&self) -> Arc<Session> {
        let started = self.start_in(&self.shop).await;
        started.unwrap_or_else(|e| panic!("{e}: {}", e.detail()))
    }

    pub async fn prompt(&self, session: &Arc<Session>, text: &str) -> Result<(), Error> {
        let prompt = Prompt {
            id: uuid::Uuid::new_v4().to_string(),
            text: text.into(),
            author: None,
        };
        let (id, audit) = (session.id().to_string(), self.state.audit());
        let text = text.to_string();
        let record = move || {
            let (session, text) = (named(&id), text.as_str());
            audit.record(Who::ThisMachine, Action::Prompt { session, text })
        };
        within(session.prompt(prompt, record)).await
    }

    pub async fn stop(&self, session: &Session) -> Result<Arc<End>, Error> {
        let id = session.id().to_string();
        let recorded = self.record(Action::Stopped {
            session: named(&id),
        });
        within(session.stop(recorded)).await
    }
}

pub(super) fn named(id: &str) -> audit::Session<'_> {
    let name = "login-fix";
    audit::Session { id, name }
}

pub(super) async fn within<T>(what: impl std::future::Future<Output = T>) -> T {
    let limit = Duration::from_secs(60);
    let done = tokio::time::timeout(limit, what).await;
    done.expect("this took too long")
}

pub(super) async fn turn_is_over(session: &Session) {
    within(session.in_turn().wait_for(|running| !running))
        .await
        .unwrap();
}

/// All frames that are held, and the number of the oldest.
pub(super) fn frames(session: &Session) -> (u64, Vec<Value>) {
    let (position, mut follower) = session.follow(0).unwrap();
    let mut all = Vec::new();
    loop {
        let page = follower.read().unwrap();
        if page.is_empty() {
            return (position.oldest, all);
        }
        all.extend(
            page.iter()
                .map(|f| serde_json::from_str::<Value>(f).unwrap()),
        );
    }
}

/// All messages from Jack so far.
fn messages(session: &Session) -> Vec<Value> {
    let (oldest, frames) = frames(session);
    assert_eq!(oldest, 1);
    let own = |msg: &Value| {
        let kind = msg["type"].as_str().unwrap_or_default();
        !kind.starts_with("pilot_")
    };
    let all = frames.into_iter().map(|mut frame| frame["msg"].take());
    all.filter(own).collect()
}

fn of_type<'a>(messages: &'a [Value], kind: &str) -> Vec<&'a Value> {
    messages.iter().filter(|m| m["type"] == kind).collect()
}

fn said(session: &Session) -> Vec<String> {
    of_type(&messages(session), "assistant")
        .iter()
        .map(|m| m["message"]["content"][0]["text"].as_str().unwrap().into())
        .collect()
}

/// Waits until `count` messages of this type have come.
pub(super) async fn wait_for(session: &Session, kind: &str, count: usize) {
    let (_, mut follower) = session.follow(0).unwrap();
    let mut found = 0;
    within(async {
        while found < count {
            assert!(follower.wait().await);
            for frame in follower.read().unwrap() {
                let frame: Value = serde_json::from_str(&frame).unwrap();
                found += usize::from(frame["msg"]["type"] == kind);
            }
        }
    })
    .await;
}

pub(super) fn runs(pid: u32) -> bool {
    // SAFETY: signal 0 only asks whether the process exists.
    unsafe { libc::kill(pid as i32, 0) == 0 }
}

fn kill(pid: u32, signal: i32) {
    // SAFETY: only sends a signal.
    assert_eq!(unsafe { libc::kill(pid as i32, signal) }, 0);
}

async fn is_gone(pid: u32) {
    within(async {
        while runs(pid) {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await;
}

#[tokio::test]
async fn session_starts_answers_and_stops() {
    let setup = Setup::new(json!([]), TIMES);
    let session = setup.start().await;
    assert_eq!(session.state(), State::Running);
    assert_eq!(session.folder(), setup.shop);
    assert_eq!(session.jack_version(), "jack 1.2.3");
    assert!(!*session.in_turn().borrow());
    assert_eq!(setup.manager.list().len(), 1);

    let text = "Say \"hi\"\nand 'bye' \u{2028} ü";
    setup.prompt(&session, text).await.unwrap();
    assert!(*session.in_turn().borrow());
    turn_is_over(&session).await;
    assert_eq!(said(&session), [format!("You said: {text}")]);
    let all = messages(&session);
    let init = of_type(&all, "system")[0];
    assert_eq!(init["session_id"], session.id().to_string());
    assert_eq!(init["cwd"], setup.shop.to_str().unwrap());

    for empty in ["", " \n"] {
        let refused = setup.prompt(&session, empty).await.unwrap_err();
        assert_eq!(refused.kind, ErrorKind::EmptyPrompt);
    }

    let end = setup.stop(&session).await.unwrap();
    assert!(end.asked && !end.in_turn);
    assert!(end.status.unwrap().success());
    assert_eq!(end.leftovers, []);
    assert!(!runs(session.pid().unwrap()));

    // An ended session keeps its log and takes nothing more.
    let session = setup.manager.get(session.id()).unwrap();
    assert_eq!(session.state(), State::Stopped);
    assert_eq!(messages(&session), all);
    let refused = setup.prompt(&session, "more").await.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::NotRunning);
    let refused = setup.stop(&session).await.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::NotRunning);
    let unknown = uuid::Uuid::new_v4();
    let refused = setup.manager.get(unknown).map(|_| ()).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::NoSuchSession);
}

#[tokio::test]
async fn session_is_refused_in_other_folders() {
    let setup = Setup::new(json!([]), TIMES);
    let outside = setup.root.join("outside");
    let untrusted = setup.shop.join("web");
    let link = setup.shop.join("link");
    std::fs::create_dir(&outside).unwrap();
    std::fs::create_dir(&untrusted).unwrap();
    symlink(&outside, &link).unwrap();
    trust(&outside);
    for (folder, expected) in [
        (&outside, ErrorKind::FolderNotAllowed),
        (&link, ErrorKind::FolderNotAllowed),
        (&untrusted, ErrorKind::FolderNotTrusted),
    ] {
        let refused = setup.start_in(folder).await.map(|_| ()).unwrap_err();
        assert_eq!(refused.kind, expected, "{}", refused.detail());
        // The short text is for others, and says nothing about this Mac.
        assert!(!refused.to_string().contains('/'), "{refused}");
    }
    assert!(setup.manager.list().is_empty());
}

/// Jack's program itself swaps the folder, in the last question before the start. So this always comes
/// after the check and before the session.
#[tokio::test]
async fn session_does_not_start_in_a_folder_that_was_replaced() {
    let setup = Setup::new(json!([]), TIMES);
    let web = setup.shop.join("web");
    let outside = setup.root.join("outside");
    for folder in [&web, &outside] {
        std::fs::create_dir(folder).unwrap();
        // Jack itself would start in both.
        trust(folder);
    }
    let jack = setup.root.join("jack");
    std::fs::rename(&jack, setup.root.join("jack.py")).unwrap();
    let program = |swap: &str| {
        let root = setup.root.display();
        let script = format!(
            "#!/bin/sh\ncase \"$1\" in\n--dump-mcp) {swap} ;;\n--print) pwd -P >> '{root}/ran' ;;\n\
             esac\nexec /usr/bin/python3 '{root}/jack.py' \"$@\"\n"
        );
        std::fs::write(&jack, script).unwrap();
        std::fs::set_permissions(&jack, std::fs::Permissions::from_mode(0o700)).unwrap();
    };
    let ran = || std::fs::read_to_string(setup.root.join("ran")).unwrap_or_default();

    // Another real folder in its place is not the checked one either.
    for new in ["ln -s ../outside web", "mkdir web"] {
        program(&format!("cd .. && mv web web.old && {new}"));
        let refused = match setup.start_in(&web).await {
            Err(refused) => refused,
            Ok(session) => {
                wait_for(&session, "system", 1).await;
                panic!("{new}: Jack ran in {}", ran());
            }
        };
        assert_eq!(ran(), "");
        assert_eq!(refused.kind, ErrorKind::FolderReplaced, "{new}");
        assert!(refused.detail().contains("was replaced"));
        assert!(setup.manager.list().is_empty());
        // Back to the first folder.
        std::fs::remove_file(&web)
            .or_else(|_| std::fs::remove_dir(&web))
            .unwrap();
        std::fs::rename(setup.shop.join("web.old"), &web).unwrap();
    }

    // The same program starts when nothing is swapped.
    program(":");
    let session = setup.start_in(&web).await.unwrap();
    wait_for(&session, "system", 1).await;
    assert_eq!(ran().trim_end(), web.to_str().unwrap());
    setup.stop(&session).await.unwrap();
}

#[tokio::test]
async fn session_crash_in_a_turn_is_reported() {
    let crash = json!([[{ "say": "a" }, { "stderr": "out of luck\n" }, { "crash": 9 }]]);
    let setup = Setup::new(crash, TIMES);
    let (first, second) = tokio::join!(setup.start(), setup.start());
    setup.prompt(&first, "go").await.unwrap();
    let end = within(first.ended()).await.unwrap();
    assert!(!end.asked && end.in_turn);
    assert_eq!(end.status.unwrap().signal(), Some(libc::SIGKILL));
    assert_eq!(first.state(), State::Stopped);
    assert!(!*first.in_turn().borrow());
    assert_eq!(said(&first), ["a"]);
    assert_eq!(first.stderr(), "out of luck\n");

    // The daemon and its other sessions go on.
    assert_eq!(second.state(), State::Running);
    assert!(setup.stop(&second).await.unwrap().asked);
    let third = setup.start().await;
    assert_eq!(setup.manager.list().len(), 3);
    setup.stop(&third).await.unwrap();
}

#[tokio::test]
async fn session_ends_by_itself_between_turns() {
    let setup = Setup::new(json!([]), TIMES);
    let session = setup.start().await;
    setup.prompt(&session, "go").await.unwrap();
    turn_is_over(&session).await;
    kill(session.pid().unwrap(), libc::SIGKILL);
    let end = within(session.ended()).await.unwrap();
    assert!(!end.asked && !end.in_turn);
}

#[tokio::test]
async fn session_runs_a_second_prompt_after_the_first() {
    let script = json!([
        [{ "wait": 0.3 }, { "say": "one" }, { "background": "done" }],
        [{ "wait": 0.5 }, { "say": "two" }],
    ]);
    let setup = Setup::new(script, TIMES);
    let session = setup.start().await;
    setup.prompt(&session, "first").await.unwrap();
    setup.prompt(&session, "second").await.unwrap();
    // The first turn's own result, then the one about the background. The second turn is still to come.
    wait_for(&session, "result", 2).await;
    assert!(*session.in_turn().borrow());
    assert_eq!(said(&session), ["one"]);
    turn_is_over(&session).await;
    assert_eq!(said(&session), ["one", "two"]);
    assert_eq!(of_type(&messages(&session), "result").len(), 3);
    setup.stop(&session).await.unwrap();
}

#[tokio::test]
async fn session_survives_bad_and_long_lines_that_nobody_reads() {
    const MIB: usize = 1024 * 1024;
    let bad = [
        json!({ "raw": "not json" }),
        json!({ "raw": "{\"type\":\"BAD\"}" }),
    ];
    let first = [json!({ "long": 17 * MIB }), json!({ "long": 5 * MIB })];
    let second = vec![json!({ "long": 14 * MIB }); 8];
    // On its private line Jack writes nothing that is not JSON.
    for bridge in [false, true] {
        let bad = bad.iter().filter(|_| !bridge);
        let first: Vec<_> = bad.chain(&first).collect();
        let script = json!({ "first": [first, second], "bridge": bridge });
        bad_and_long_lines(&Setup::new(script, TIMES), !bridge).await;
    }
}

async fn bad_and_long_lines(setup: &Setup, bad: bool) {
    const MIB: usize = 1024 * 1024;
    // The stand-in writes this as the byte ff. serde_json cannot hold it.
    let file = setup.root.join("script.json");
    let script = std::fs::read_to_string(&file).unwrap();
    std::fs::write(&file, script.replace("BAD", "\\udcff")).unwrap();

    let session = setup.start().await;
    setup.prompt(&session, "go").await.unwrap();
    turn_is_over(&session).await;
    // A client learns that something is missing.
    let (_, all) = frames(&session);
    let of_daemon = all.iter().map(|frame| &frame["msg"]);
    let mut dropped: Vec<_> = of_daemon
        .filter(|msg| msg["type"] == "pilot_line_dropped")
        .map(|msg| (msg["why"].as_str().unwrap(), msg["bytes"].as_u64().unwrap()))
        .collect();
    let (why, bytes) = dropped.pop().unwrap();
    assert_eq!(why, "too_long");
    assert!(bytes > 17 * MIB as u64);
    let expected = [("not_a_message", 8), ("not_utf8", 12)];
    assert_eq!(dropped, if bad { &expected[..] } else { &[] });
    assert_eq!(said(&session)[0].len(), 5 * MIB);

    // The log has a limit, and says what is gone.
    setup.prompt(&session, "go").await.unwrap();
    turn_is_over(&session).await;
    let (oldest, all) = frames(&session);
    assert!(oldest > 1);
    let size: usize = all.iter().map(|frame| frame.to_string().len()).sum();
    assert!((64 * MIB..=(64 + 40) * MIB).contains(&size), "{size}");
    let (position, _) = session.follow(0).unwrap();
    assert_eq!(position.newest, oldest + all.len() as u64 - 1);
    let after = |from| session.follow(from).unwrap().1.read().unwrap().len();
    assert_eq!(after(position.newest), 0);
    assert_eq!(after(position.newest - 1), 1);
    setup.stop(&session).await.unwrap();
}

#[tokio::test]
async fn session_does_not_hang_when_jack_stops_reading() {
    let times = Times {
        close: Duration::from_millis(200),
        term: Duration::from_millis(200),
        ..TIMES
    };
    let setup = Setup::new(json!([]), times);
    let session = setup.start().await;
    wait_for(&session, "system", 1).await;
    kill(session.pid().unwrap(), libc::SIGSTOP);
    let text = "x".repeat(200_000);
    let mut refused = None;
    for _ in 0..100 {
        refused = setup.prompt(&session, &text).await.err();
        if refused.is_some() {
            break;
        }
    }
    assert_eq!(refused.unwrap().kind, ErrorKind::Busy);
    // A stopped process gets no SIGTERM, only SIGKILL.
    let end = setup.stop(&session).await.unwrap();
    assert!(end.asked && end.in_turn);
    assert_eq!(end.status.unwrap().signal(), Some(libc::SIGKILL));
}

#[tokio::test]
async fn session_stop_waits_then_terminates_then_kills() {
    let quick = Duration::from_millis(300);
    let long = Duration::from_secs(50);
    for (steps, close, term, signal, code) in [
        // The turn ends in time, and Jack with it.
        (json!([{ "wait": 0.5 }]), long, long, None, Some(0)),
        (json!([{ "wait": 60 }]), quick, long, None, Some(143)),
        (
            json!([{ "ignore_term": true }, { "say": "a" }, { "wait": 60 }]),
            quick,
            quick,
            Some(libc::SIGKILL),
            None,
        ),
    ] {
        let times = Times {
            close,
            term,
            ..TIMES
        };
        let setup = Setup::new(json!([[{ "say": "begun" }], steps]), times);
        let session = setup.start().await;
        setup.prompt(&session, "one").await.unwrap();
        turn_is_over(&session).await;
        setup.prompt(&session, "two").await.unwrap();
        wait_for(&session, "system", 2).await;
        if signal.is_some() {
            wait_for(&session, "assistant", 2).await;
        }
        let begin = Instant::now();
        let (one, two) = tokio::join!(setup.stop(&session), async {
            tokio::time::sleep(Duration::from_millis(50)).await;
            assert_eq!(session.state(), State::Stopping);
            let refused = setup.prompt(&session, "more").await.unwrap_err();
            assert_eq!(refused.kind, ErrorKind::Busy);
            setup.stop(&session).await
        });
        let (end, other) = (one.unwrap(), two.unwrap());
        assert!(Arc::ptr_eq(&end, &other));
        assert!(begin.elapsed() < Duration::from_secs(20));
        let status = end.status.unwrap();
        assert_eq!((status.signal(), status.code()), (signal, code));
        // On SIGTERM Jack still writes a result.
        assert_eq!(end.in_turn, signal.is_some());
    }
}

/// Ends the commands of a test, also when it fails.
struct Ends(u32);

impl Drop for Ends {
    fn drop(&mut self) {
        // SAFETY: only sends a signal, to a child of this test that nobody has waited for.
        unsafe { libc::kill(self.0 as i32, libc::SIGKILL) };
    }
}

#[tokio::test]
async fn session_reports_the_commands_that_are_left() {
    let command = json!({ "child": 120 });
    for (script, crash) in [
        (json!([[command]]), false),
        (json!([[command, { "wait": 0.5 }, { "crash": 9 }]]), true),
    ] {
        let setup = Setup::new(script, TIMES);
        let session = setup.start().await;
        setup.prompt(&session, "go").await.unwrap();
        wait_for(&session, "assistant", 1).await;
        let pid = said(&session)[0].split_once(' ').unwrap().1.parse();
        let left = Ends(pid.unwrap());
        let end = if crash {
            within(session.ended()).await.unwrap()
        } else {
            setup.stop(&session).await.unwrap()
        };
        assert_eq!(end.asked, !crash);
        let expected = Leftover {
            pid: left.0,
            program: "sleep".into(),
        };
        assert_eq!(end.leftovers, [expected]);
        // Reported, not killed.
        assert!(runs(left.0));
    }
}

#[tokio::test]
async fn session_gets_no_open_files_of_the_daemon() {
    let setup = Setup::new(json!([]), TIMES);
    let file = std::fs::File::open(&setup.root).unwrap();
    // As if another thread had just opened it and not marked it yet.
    // SAFETY: changes a flag of a descriptor that this test owns.
    assert_eq!(
        unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFD, 0) },
        0
    );
    let session = setup.start().await;
    wait_for(&session, "system", 1).await;
    let init = messages(&session).remove(0);
    // And its own end of the line to the daemon.
    let bridge = init["bridge_fd"].as_u64().unwrap();
    assert_eq!(init["open_files"], json!([0, 1, 2, bridge]));
    setup.stop(&session).await.unwrap();
}

#[tokio::test]
async fn session_starts_even_if_the_caller_goes_away() {
    let setup = Setup::new(json!([]), TIMES);
    let new = setup.manager.new_session(Some("login-fix"), &setup.shop);
    let new = new.unwrap();
    let id = new.id();
    let text = id.to_string();
    let session = named(&text);
    let recorded = setup.record(Action::Started { session });
    let start = setup.manager.start(recorded, new);
    let gone = tokio::time::timeout(Duration::from_millis(1), start).await;
    assert!(gone.is_err());
    let session = within(async {
        loop {
            match setup.manager.get(id) {
                Ok(session) => break session,
                Err(_) => tokio::time::sleep(Duration::from_millis(20)).await,
            }
        }
    })
    .await;
    setup.stop(&session).await.unwrap();
}

#[tokio::test]
async fn control_a_name_belongs_to_one_open_session() {
    let setup = Setup::new(json!([]), TIMES);
    let manager = &setup.manager;
    let choose = |name| manager.new_session(Some(name), &setup.shop);
    let kind = |result: Result<NewSession, Error>| result.map(|_| ()).unwrap_err().kind;
    // All at the same moment. Those that got the name keep it until the end.
    let all = std::thread::scope(|scope| {
        let all: Vec<_> = (0..8)
            .map(|_| scope.spawn(|| choose("login-fix")))
            .collect();
        all.into_iter()
            .map(|t| t.join().unwrap())
            .collect::<Vec<_>>()
    });
    let (mut good, bad): (Vec<_>, Vec<_>) = all.into_iter().partition(Result::is_ok);
    assert_eq!(good.len(), 1);
    assert!(bad.into_iter().all(|r| kind(r) == ErrorKind::NameTaken));

    let new = good.remove(0).unwrap();
    let id = new.id();
    let text = id.to_string();
    let recorded = setup.record(Action::Started {
        session: named(&text),
    });
    let session = within(manager.start(recorded, new)).await.unwrap();
    assert_eq!(kind(choose("login-fix")), ErrorKind::NameTaken);
    let other = setup.start().await;
    let taken = manager.new_name(other.id(), "login-fix").map(|_| ());
    assert_eq!(taken.unwrap_err().kind, ErrorKind::NameTaken);
    // Its own name is no other session's. A name that is being given is taken, and free again if it is not.
    manager.new_name(id, "login-fix").unwrap();
    let next = manager.new_name(id, "tests").unwrap();
    assert_eq!(kind(choose("tests")), ErrorKind::NameTaken);
    drop(next);
    choose("tests").unwrap();

    setup.stop(&session).await.unwrap();
    choose("login-fix").unwrap();
    setup.stop(&other).await.unwrap();
}

#[tokio::test]
async fn control_only_so_many_sessions_are_open() {
    let setup = Setup::new(json!([]), TIMES);
    let session = setup.start().await;
    let new = || setup.manager.new_session(None, &setup.shop);
    // One runs already, and those that are about to start count too.
    let mut starting: Vec<_> = (1..manager::MAX_OPEN).map(|_| new().unwrap()).collect();
    let refused = new().map(|_| ()).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::TooMany);
    starting.pop();
    let last = new().unwrap();
    assert!(new().is_err());
    setup.stop(&session).await.unwrap();
    new().unwrap();
    drop((starting, last));
}

#[tokio::test]
async fn resume_counts_as_an_open_session() {
    let setup = Setup::new(json!([]), TIMES);
    let manager = &setup.manager;
    let session = setup.start().await;
    setup.stop(&session).await.unwrap();
    let id = session.id();
    let audit = setup.state.audit();
    let resume = || {
        let audit = audit.clone();
        let record = move |session: &Session| {
            let id = session.id().to_string();
            let session = named(&id);
            let recorded = audit.record(Who::ThisMachine, Action::Resumed { session });
            Ok(recorded.unwrap())
        };
        within(manager.resume(id, record))
    };
    let new = || manager.new_session(None, &setup.shop);
    let mut starting: Vec<_> = (0..manager::MAX_OPEN).map(|_| new().unwrap()).collect();
    let refused = resume().await.map(|_| ()).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::TooMany);
    starting.pop();
    let resumed = resume().await.unwrap();
    assert_eq!(resumed.state(), State::Running);
    assert!(new().is_err());
    // Its name is taken again as well.
    starting.clear();
    let name = resumed.name();
    let taken = manager.new_session(Some(&name), &setup.shop).map(|_| ());
    assert_eq!(taken.unwrap_err().kind, ErrorKind::NameTaken);
    setup.stop(&resumed).await.unwrap();
}

#[tokio::test]
async fn control_a_new_name_survives_a_restart() {
    let mut setup = Setup::new(json!([]), TIMES);
    let session = setup.start().await;
    let id = session.id();
    let rename = |setup: &Setup, name: &str| {
        let new = setup.manager.new_name(id, name)?;
        let recorded = setup.record(Action::Renamed {
            session: named("s"),
            new_name: name,
        });
        new.save(recorded).map(drop)
    };
    rename(&setup, "tests").unwrap();
    assert_eq!(session.name(), "tests");

    // If the new one cannot be saved, the old one stays, and the new one is free.
    let dir = setup.root.join("state/sessions").join(id.to_string());
    let mode = |mode| std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode));
    mode(0o500).unwrap();
    let refused = rename(&setup, "docs").unwrap_err();
    mode(0o700).unwrap();
    assert_eq!(refused.kind, ErrorKind::NotRecorded);
    assert_eq!(session.name(), "tests");
    setup
        .manager
        .new_session(Some("docs"), &setup.shop)
        .unwrap();

    setup.stop(&session).await.unwrap();
    let (dir, root) = (setup._dir.take(), setup.root.clone());
    drop((session, setup));
    let mut setup = Setup::again(&root, TIMES);
    setup._dir = dir;
    let session = setup.manager.get(id).unwrap();
    assert_eq!(session.name(), "tests");
    // An ended one can get a new name too.
    rename(&setup, "old tests").unwrap();
    assert_eq!(session.name(), "old tests");
    assert_eq!(setup.manager.project_of(&session), "shop-api");
}

#[tokio::test]
async fn control_an_ended_session_is_only_on_disk() {
    let setup = Setup::new(json!([]), TIMES);
    let session = setup.start().await;
    setup.prompt(&session, "go").await.unwrap();
    turn_is_over(&session).await;
    setup.stop(&session).await.unwrap();
    let (all, newest) = (frames(&session), session.newest().unwrap());
    assert_eq!(all.1.len() as u64, newest);

    let other = setup.start().await;
    let ended = setup.manager.get(session.id()).unwrap();
    assert!(ended.pid().is_none(), "it still has its process");
    assert_eq!(ended.state(), State::Stopped);
    assert_eq!(ended.newest().unwrap(), newest);
    assert_eq!(frames(&ended), all);
    let refused = setup.prompt(&ended, "more").await.unwrap_err();
    assert_eq!(refused.kind, ErrorKind::NotRunning);
    // One that runs keeps it.
    setup.manager.new_session(None, &setup.shop).unwrap();
    assert!(setup.manager.get(other.id()).unwrap().pid().is_some());
    setup.stop(&other).await.unwrap();
}

/// A script for a stand-in whose first message is another one; see there.
pub(super) fn begins_with(init: &Value) -> Value {
    json!({ "first": [], "resumed": [], "init": init })
}

/// What a Jack can say first that is not what the daemon expects, and the version that a person reads then.
/// The stand-in's own is `jack 1.2.3`.
fn changed_first_messages() -> Vec<(Value, String)> {
    let long = format!("jack 9\u{1b}[2J{}", "9".repeat(100));
    let shown = format!(r"jack 9\u001b[2J{}...", "9".repeat(60 - 10));
    let own = "jack 1.2.3".to_string();
    vec![
        // A field is missing.
        (
            json!({ "session_id": null, "jack_code_version": "jack 9.0.0" }),
            "jack 9.0.0".into(),
        ),
        (json!({ "subtype": null, "jack_code_version": long }), shown),
        // It has a wrong type or value.
        (json!({ "session_id": 7 }), own.clone()),
        (
            json!({ "subtype": ["init"], "jack_code_version": 9 }),
            own.clone(),
        ),
        (
            json!({ "session_id": uuid::Uuid::new_v4().to_string() }),
            own.clone(),
        ),
        // Another message is in the first place, or a line that is none.
        (
            json!(r#"{"type":"assistant","message":{"role":"assistant","content":[]}}"#),
            own.clone(),
        ),
        (json!("Welcome to Jack!"), own),
    ]
}

pub(super) fn unsupported(version: &str) -> String {
    format!("This version of Jack isn't supported yet: {version}")
}

/// What a person reads about a Jack that says nothing.
pub(super) const SILENT: &str =
    "Jack did not answer in time and was stopped. An MCP server that does not \
                                 answer can be the reason.";

/// For a Jack that says nothing. Long enough for a slow machine to start it, because it has to run.
const SILENT_TIMES: Times = Times {
    first: Duration::from_secs(10),
    ..TIMES
};

/// The one Jack here ran, it is gone, and nothing else is left.
fn nothing_is_left(setup: &Setup) {
    let jacks = jacks(setup);
    assert_eq!(jacks.len(), 1);
    assert!(!runs(jacks[0]));
    assert!(setup.manager.list().is_empty());
    let sessions = std::fs::read_dir(setup.root.join("state/sessions")).unwrap();
    assert_eq!(sessions.count(), 0);
    assert!(!setup.root.join("received").exists());
}

/// The numbers of all Jacks that ever ran a session here.
pub(super) fn jacks(setup: &Setup) -> Vec<u32> {
    let started = std::fs::read_to_string(setup.root.join("started")).unwrap_or_default();
    let pid = |line| serde_json::from_str::<Value>(line).unwrap()["pid"].as_u64();
    started.lines().map(|l| pid(l).unwrap() as u32).collect()
}

#[tokio::test]
async fn contract_a_changed_first_message_is_refused_with_the_version() {
    for (init, version) in changed_first_messages() {
        let setup = Setup::new(begins_with(&init), TIMES);
        let refused = setup.start_in(&setup.shop).await.map(|_| ()).unwrap_err();
        assert_eq!(refused.kind, ErrorKind::JackNotSupported, "{init}");
        assert_eq!(refused.to_string(), unsupported(&version), "{init}");
        nothing_is_left(&setup);
    }
    // `jack --version` can say nothing too.
    let nameless = Error::jack_not_supported("\n", String::new());
    assert_eq!(nameless.to_string(), unsupported("unknown"));
}

#[tokio::test]
async fn a_silent_jack_gets_its_own_text() {
    let setup = Setup::new(begins_with(&json!(false)), SILENT_TIMES);
    let refused = setup.start_in(&setup.shop).await.map(|_| ()).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::JackSilent);
    assert_eq!(refused.to_string(), SILENT);
    // After `busy` a client would try again by itself.
    assert_eq!(refused.kind.code(), "not_running");
    nothing_is_left(&setup);

    // One that says something wrong is not silent.
    let setup = Setup::new(begins_with(&json!("Welcome to Jack!")), TIMES);
    let refused = setup.start_in(&setup.shop).await.map(|_| ()).unwrap_err();
    assert_eq!(refused.kind, ErrorKind::JackNotSupported);
    assert_eq!(refused.to_string(), unsupported("jack 1.2.3"));
    assert_eq!(refused.kind.code(), "not_running");
}

/// A script for a stand-in that starts something like an MCP server, and then begins with `init`.
fn with_server(init: &Value) -> Value {
    json!({ "first": [], "resumed": [], "init": init, "server": 120 })
}

/// The number of the server that the only stand-in here started.
fn server(root: &Path) -> u32 {
    let pids = std::fs::read_to_string(root.join("servers")).unwrap();
    pids.trim().parse().expect("not one server")
}

#[tokio::test]
async fn an_mcp_server_of_a_refused_jack_is_ended() {
    // Like the server, in a group of its own, but no child of a Jack.
    let mut other = Command::new("/bin/sleep");
    let mut other = other.arg("120").process_group(0).spawn().unwrap();
    // One that says nothing, and one that says something wrong at once.
    for (init, times) in [
        (json!(false), SILENT_TIMES),
        (json!("Welcome to Jack!"), TIMES),
    ] {
        // It ignores SIGTERM, so this is how long it lives on.
        let term = Duration::from_millis(500);
        let setup = Setup::new(with_server(&init), Times { term, ..times });
        let refused = setup.start_in(&setup.shop).await.map(|_| ());
        // Only one that still runs, because the number of one that is gone can be another one's.
        let left = Some(server(&setup.root)).filter(|pid| runs(*pid)).map(Ends);
        assert!(refused.is_err(), "{init}");
        assert!(left.is_none(), "{init}");
        nothing_is_left(&setup);
    }
    let runs_on = other.try_wait().unwrap().is_none();
    other.kill().unwrap();
    other.wait().unwrap();
    assert!(runs_on, "a process that no Jack started was ended");
}

/// Once Jack is gone, nothing says whose child a process was. So it has to be seen before.
#[tokio::test]
async fn an_mcp_server_is_ended_also_if_the_refused_jack_has_ended_itself() {
    let times = Times {
        // For the line that comes after Jack's end.
        settle: Duration::from_secs(20),
        ..TIMES
    };
    let setup = Setup::new(json!([]), times);
    // Its server gets a group of its own. The wrong first message comes from another command, once Jack has
    // ended and its number is free, so a look at that moment finds nothing more.
    let jack = setup.root.join("jack");
    std::fs::rename(&jack, setup.root.join("jack.py")).unwrap();
    let script = format!(
        "#!/bin/sh\n{OLD}case \"$*\" in *stream-json*) set -m; /bin/sleep 120 >/dev/null 2>&1 &\n\
         echo $! > '{0}/servers'\n\
         (while kill -0 $$ 2>/dev/null; do sleep 0.02; done; echo Welcome) &\n\
         sleep 2; exit;; esac\nexec /usr/bin/python3 '{0}/jack.py' \"$@\"\n",
        setup.root.display()
    );
    std::fs::write(&jack, script).unwrap();
    let private = std::fs::Permissions::from_mode(0o700);
    std::fs::set_permissions(&jack, private).unwrap();
    let refused = setup.start_in(&setup.shop).await.map(|_| ()).unwrap_err();
    let left = Some(server(&setup.root)).filter(|pid| runs(*pid)).map(Ends);
    assert_eq!(refused.kind, ErrorKind::JackNotSupported);
    assert!(left.is_none());
}

/// Only a refused start ends what its Jack started.
#[tokio::test]
async fn an_mcp_server_of_a_session_is_left_alone() {
    let setup = Setup::new(with_server(&json!({})), TIMES);
    let session = setup.start().await;
    let server = Ends(server(&setup.root));
    setup.prompt(&session, "go").await.unwrap();
    turn_is_over(&session).await;
    let end = setup.stop(&session).await.unwrap();
    assert!(runs(server.0));
    let left: Vec<_> = end.leftovers.iter().map(|p| p.pid).collect();
    assert_eq!(left, [server.0]);
}

#[tokio::test]
#[ignore = "only the daemon in the test after this one"]
async fn session_refused_start_for_the_next_test() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    let script = with_server(&json!(false));
    let setup = Setup::in_folder(dir.as_ref(), script, SILENT_TIMES);
    assert!(setup.start_in(&setup.shop).await.is_err());
}

/// In a process of its own, because that is how a test can read the log.
#[test]
fn the_log_names_what_a_refused_start_has_ended() {
    let dir = private_tempdir();
    let name = "session::tests::session_refused_start_for_the_next_test";
    let out = again(name, dir.path()).output().unwrap();
    assert!(out.status.success());
    let log = String::from_utf8(out.stderr).unwrap();
    let server = server(dir.path());
    let line = |part: &str| log.lines().find(|l| l.contains(part));
    let ended = line("after the refused start of session ").expect(&log);
    assert!(
        ended.ends_with(&format!(": ended sleep ({server})")),
        "{log}"
    );
    // How long it waited, and nothing about versions.
    assert!(
        line(" was stopped: it said nothing for 10s").is_some(),
        "{log}"
    );
    assert!(!log.contains("Tested are"), "{log}");
}

#[tokio::test]
async fn contract_what_nobody_needs_may_change() {
    let init = json!({ "cwd": null, "name": 7, "tools": {}, "new": [1], "jack_code_version": [] });
    let setup = Setup::new(begins_with(&init), TIMES);
    let session = setup.start().await;
    setup.prompt(&session, "go").await.unwrap();
    turn_is_over(&session).await;
    assert_eq!(said(&session), ["You said: go"]);
    setup.stop(&session).await.unwrap();
}

#[tokio::test]
async fn contract_the_first_message_is_there_when_a_session_has_started() {
    let setup = Setup::new(json!([]), TIMES);
    let session = setup.start().await;
    let (_, frames) = frames(&session);
    let kinds: Vec<_> = frames.iter().map(|f| f["msg"]["type"].clone()).collect();
    assert_eq!(kinds, ["pilot_session_started", "system"]);
    setup.stop(&session).await.unwrap();
}

/// Like a Jack that waits for a slow MCP server.
#[tokio::test]
async fn contract_a_late_first_message_is_accepted() {
    let script = json!({ "first": [], "resumed": [], "init_after": 3 });
    let setup = Setup::new(script, TIMES);
    let begin = Instant::now();
    let session = setup.start().await;
    assert!(begin.elapsed() >= Duration::from_secs(3));
    setup.prompt(&session, "go").await.unwrap();
    turn_is_over(&session).await;
    assert_eq!(said(&session), ["You said: go"]);
    setup.stop(&session).await.unwrap();
}

#[test]
fn contract_the_wait_for_the_first_message_fits_into_that_of_a_client() {
    let times = Times::default();
    assert!(times.first >= Duration::from_secs(75));
    // At the end of the wait Jack may have to be killed, and then what it had started, with a moment
    // after SIGKILL. And one check before the start may be slow too.
    let end = 2 * times.term + times.term + children::KILLED + times.settle;
    let check = Duration::from_secs(20);
    assert!(check + times.first + end < Duration::from_secs(120));
}

#[tokio::test]
async fn contract_a_jack_that_ignores_everything_is_ended_too() {
    let times = Times {
        first: Duration::from_secs(10),
        term: Duration::from_millis(300),
        ..TIMES
    };
    let setup = Setup::new(json!([]), times);
    // It says its version like any other, and then nothing.
    let jack = setup.root.join("jack");
    std::fs::rename(&jack, setup.root.join("jack.py")).unwrap();
    let script = format!(
        "#!/bin/sh\n{OLD}case \"$*\" in *stream-json*) trap '' TERM; echo $$ > '{0}/silent'; echo why >&2;\n\
         while :; do sleep 0.05; done;; esac\nexec /usr/bin/python3 '{0}/jack.py' \"$@\"\n",
        setup.root.display()
    );
    std::fs::write(&jack, script).unwrap();
    let private = std::fs::Permissions::from_mode(0o700);
    std::fs::set_permissions(&jack, private).unwrap();
    let refused = setup.start_in(&setup.shop).await.map(|_| ()).unwrap_err();
    assert_eq!(refused.to_string(), SILENT);
    assert_eq!(
        refused.detail(),
        "it said nothing for 10s, and a likely cause is an MCP server that does not answer, because Jack \
         waits for those first; it said: why"
    );
    let pid = std::fs::read_to_string(setup.root.join("silent"));
    assert!(!runs(pid.unwrap().trim().parse().unwrap()));
}

/// This test program again, for only the test `name`.
pub(super) fn again(name: &str, dir: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command
        .args(["--exact", name, "--ignored", "--nocapture"])
        .env(CHILD_DIR, dir);
    command
}

/// The numbers of Jack and of the command it started, as the daemon's process prints them.
const PIDS: &str = "session pids: ";

#[tokio::test]
#[ignore = "only the daemon in the test after this one"]
async fn session_daemon_for_the_next_test() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    let script = json!([[{ "child": 120 }, { "wait": 1 }]]);
    let setup = Setup::in_folder(dir.as_ref(), script, TIMES);
    let session = setup.start().await;
    setup.prompt(&session, "go").await.unwrap();
    wait_for(&session, "assistant", 1).await;
    println!("{PIDS}{} {}", session.pid().unwrap(), said(&session)[0]);
    std::future::pending::<()>().await;
}

#[tokio::test]
async fn session_ends_when_the_daemon_is_killed() {
    let dir = private_tempdir();
    let mut daemon = again(
        "session::tests::session_daemon_for_the_next_test",
        dir.path(),
    );
    let mut daemon = daemon.stdout(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(daemon.stdout.take().unwrap()).lines();
    let pids = lines.find_map(|l| Some(l.unwrap().split_once(PIDS)?.1.to_string()));
    daemon.kill().unwrap();
    daemon.wait().unwrap();
    let pids = pids.expect("the daemon ended early");
    let (jack, command) = pids.split_once(" child ").unwrap();
    let command = Ends(command.parse().unwrap());
    // Jack finds its input closed when the turn is over. Its commands go on.
    is_gone(jack.parse().unwrap()).await;
    assert!(runs(command.0));
}
