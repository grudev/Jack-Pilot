//! The daemon as a launchd agent. The real label is never used.
//!
//! Most tests are ignored, because they start agents in the launchd of whoever runs them. Each has a label, a
//! plist folder, a state folder, a home folder and ports of its own, and takes its agent out again. The
//! others have a pretend `launchctl`, see [`Pretend`].

mod common;

use std::net::Ipv4Addr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use common::service::*;
use common::*;
use jack_pilot::net::Present;
use jack_pilot::service::launchd::{Agent, Session, Status, LOG};
use jack_pilot::setup::{PairDevice, ProjectFolders, Sleep, Step, System, WireGuard};
use jack_pilot::state::State;
use jack_pilot_proto::{Identity, PairingCode};
use serde_json::{json, Value};

const PLUTIL: &str = "/usr/bin/plutil";
/// For a new program that is broken. The old one gets the usual time.
const SHORT: Duration = Duration::from_secs(8);
/// So many times in a row a port is in use only if the program itself is the reason.
const STARTS: usize = 20;

/// With the real programs of the system.
fn named(label: &str, folder: PathBuf) -> Agent {
    let (launchctl, plutil) = ("/bin/launchctl".into(), PLUTIL.into());
    Agent::named(label, folder, launchctl, plutil)
}

struct Mac {
    agent: Agent,
    root: PathBuf,
    _dir: tempfile::TempDir,
}

impl Drop for Mac {
    /// Also after a failure or a panic.
    fn drop(&mut self) {
        if thread::panicking() {
            let log = std::fs::read_to_string(self.agent.state.join(LOG));
            eprintln!("the daemon's log: {}", log.unwrap_or_default());
        }
        if let Err(e) = self.agent.remove() {
            eprintln!("cannot remove {}: {e:#}", self.agent.label);
            // SAFETY: geteuid takes no arguments, touches no memory and cannot fail.
            let user = unsafe { libc::geteuid() };
            for domain in ["gui", "user"] {
                let target = format!("{domain}/{user}/{}", self.agent.label);
                let _ = Command::new("/bin/launchctl")
                    .args(["bootout", &target])
                    .status();
            }
        }
        // A Jack outlives its daemon. Each has a path below this folder in its command.
        let _ = Command::new("/usr/bin/pkill")
            .args(["-KILL", "-f"])
            .arg(&self.root)
            .status();
    }
}

impl Mac {
    /// Nothing is installed yet.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["alex/shop-api", "alex/.jack", "bin", "program", "state"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::write(
            root.join("bin/stand_in.py"),
            include_str!("fake_jack/jack.py"),
        )
        .unwrap();
        std::fs::write(root.join("bin/jack"), include_str!("common/jack.py")).unwrap();
        mode(&root.join("bin/jack"), 0o755);
        std::fs::write(root.join("bin/script.json"), json!([]).to_string()).unwrap();
        let home = root.join("alex");
        let projects = [home.join("shop-api")];
        let trusted = home.join(".jack/trusted-workspaces.json");
        std::fs::write(trusted, json!(projects).to_string()).unwrap();
        private_state(&root.join("state"));
        let mut state = State::open(&root.join("state")).unwrap();
        let mut config = state.config().clone();
        config.listen.interfaces.clear();
        config.listen.addresses = vec![Ipv4Addr::LOCALHOST.into()];
        config.projects = projects.into();
        state.set_config(config).unwrap();
        drop(state);

        let label = format!("dev.jackpilot.test-{}", uuid::Uuid::new_v4().simple());
        let mut agent = named(&label, root.join("agents"));
        agent.program = root.join("program/jack-pilot");
        program(&agent.program, None);
        agent.state = root.join("state");
        agent.path = std::env::join_paths([root.join("bin"), "/usr/bin".into()]).unwrap();
        // Without `HOME` the daemon and the stand-in would use the owner's `~/.jack`. The model is an
        // invented one: the daemon starts no session without these names, and the stand-in asks nobody.
        agent.extra_env = [
            ("HOME", home.to_str().unwrap()),
            ("JACK_BASE_URL", "http://192.0.2.10"),
            ("JACK_MODEL", "example"),
        ]
        .map(|(name, value)| (name.into(), value.into()))
        .into();
        Self {
            agent,
            root,
            _dir: dir,
        }
    }

    fn set_ports(&self) {
        let file = self.agent.state.join("config.json");
        let mut config: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        // As in `common`: below the ports that the system gives away, and what counts is that the daemon
        // says that it got one.
        let [a, b, c, d, ..] = *uuid::Uuid::new_v4().as_bytes();
        let port = |a, b| 20_000 + u16::from_be_bytes([a, b]) % 25_000;
        let (one, two) = (port(a, b), port(c, d));
        config["port"] = one.into();
        config["pair_port"] = if one == two { two + 1 } else { two }.into();
        std::fs::write(&file, config.to_string()).unwrap();
    }

    fn said(&self) -> String {
        std::fs::read_to_string(self.agent.state.join(LOG)).unwrap_or_default()
    }

    fn installed() -> Self {
        let mac = Self::new();
        for _ in 0..STARTS {
            mac.set_ports();
            let _ = std::fs::remove_file(mac.agent.state.join(LOG));
            mac.agent.install().unwrap();
            mac.agent.check(PATIENCE).unwrap();
            let said = eventually("the first line of the daemon", || {
                Some(mac.said()).filter(|s| s.contains('\n'))
            });
            if said.starts_with("listening on 127.0.0.1:") {
                return mac;
            }
        }
        panic!("no port is free: {}", mac.said());
    }

    fn pid(&self) -> u32 {
        match self.agent.status().unwrap() {
            Status::Running { pid } => pid,
            other => panic!("it does not run: {other:?}"),
        }
    }

    fn client(&self, args: &[&str]) -> Client {
        let mut command = Command::new(client_program());
        command
            .arg("--dir")
            .arg(self.root.join("client"))
            .args(args);
        // So that a mistake here cannot reach the real folder either.
        command.env("HOME", self.root.join("alex"));
        Client::start(command)
    }

    fn pair(&self) {
        let mut command = Command::new(&self.agent.program);
        command.arg("pair").arg("--state").arg(&self.agent.state);
        command.env("HOME", self.root.join("alex"));
        let mut window = Window::open(command);
        until(&window.said, "Waiting for the phone ...\n");
        let said = text(&window.said);
        let uri = said.lines().find(|l| l.starts_with("jackpilot://"));
        let code = PairingCode::parse(uri.expect("no code")).unwrap();
        let mut client = self.client(&["--json", "pair", "-", "--name", DEVICE]);
        client.types(&code.to_uri());
        until(&window.said, "Allow this phone? [y/N] ");
        window.types("y\n");
        let (status, said) = window.end();
        assert!(status.success(), "{said}");
        assert_eq!(client.end(), 0);
    }

    fn ask(&self, args: &[&str]) -> Value {
        let mut client = self.client(&[&["--json"], args].concat());
        assert_eq!(client.end(), 0, "{args:?}: {}", text(&client.errors));
        client.messages().remove(0)
    }

    /// That the client gets an answer from the daemon.
    fn assert_connects(&self) {
        let projects = self.ask(&["projects"]).to_string();
        assert!(projects.contains("shop-api"), "{projects}");
    }

    fn assert_starts_a_session(&self, name: &str) {
        for _ in 0..STARTS {
            let before = self.said().len();
            let mut client = self.client(&["--json", "start", "shop-api", "--name", name]);
            if client.end() == 0 {
                let started = client.messages().remove(0);
                assert!(started["session"]["session"].is_string(), "{started}");
                return;
            }
            // On a busy Mac `git` can be too slow for the guard, and then the daemon has to refuse.
            let why = &self.said()[before..];
            assert!(why.contains("git did not answer in time"), "{why}");
        }
        panic!("git never answers in time");
    }

    /// The names of the files beside the program.
    fn beside_the_program(&self) -> Vec<String> {
        let files = std::fs::read_dir(self.root.join("program")).unwrap();
        let mut names: Vec<_> = files
            .map(|f| f.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

/// An agent with a pretend `launchctl`, which only writes down what is asked of it. A thread of this test does
/// the rest of launchd's work: it starts the program of the plist, and ends it.
struct Pretend {
    agent: Agent,
    root: PathBuf,
    _launchd: Launchd,
    _dir: tempfile::TempDir,
}

impl Pretend {
    /// Nothing is installed yet. The program is one that answers.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["bin", "launchd", "program", "state"] {
            std::fs::create_dir(root.join(folder)).unwrap();
        }
        private_state(&root.join("state"));
        program(&root.join("bin/jack"), Some(ENDS));
        let label = format!("dev.jackpilot.test-{}", uuid::Uuid::new_v4().simple());
        let launchctl = root.join("launchd/launchctl");
        let mut agent = Agent::named(&label, root.join("agents"), launchctl, PLUTIL.into());
        agent.program = root.join("program/jack-pilot");
        program(&agent.program, Some(ANSWERS));
        agent.state = root.join("state");
        agent.path = root.join("bin").into();
        Self {
            agent,
            _launchd: Launchd::start(&root.join("launchd")),
            root,
            _dir: dir,
        }
    }

    fn installed() -> Self {
        let mac = Self::new();
        mac.agent.install().unwrap();
        mac.agent.check(PATIENCE).unwrap();
        mac
    }

    fn file(&self, name: &str) -> PathBuf {
        self.root.join("launchd").join(name)
    }

    /// Counts the calls from here on, and does at the n-th `call` of a command what the shell line says.
    fn arrange(&self, at: &[(&str, &str)]) {
        arrange(&self.root.join("launchd"), at);
    }

    fn calls(&self, command: &str) -> usize {
        let calls = std::fs::read_to_string(self.file("calls")).unwrap();
        calls.lines().filter(|call| *call == command).count()
    }

    /// Of the process that the thread runs, whatever `launchctl` says.
    fn pid(&self) -> u32 {
        let pid = std::fs::read_to_string(self.file("pid")).unwrap();
        pid.parse().unwrap()
    }

    fn plist(&self) -> PathBuf {
        self.agent
            .folder
            .join(format!("{}.plist", self.agent.label))
    }

    /// Another program, which is not the installed one.
    fn new_program(&self, script: &str) -> PathBuf {
        let path = self.root.join("new-program");
        program(&path, Some(script));
        path
    }
}

fn error_of(result: anyhow::Result<()>) -> String {
    format!("{:#}", result.unwrap_err())
}

#[test]
fn launchd_a_process_without_a_readable_number_is_not_gone() {
    let mac = Pretend::installed();
    let pid = mac.pid();
    let was = started(pid).unwrap();
    let kept = inode(&mac.agent.program);
    let plist = std::fs::read(mac.plist()).unwrap();
    for answer in [
        "\tstate = running\n",
        "\tstate = running\n\tpid = many\n",
        "",
    ] {
        std::fs::write(mac.file("answer"), answer).unwrap();
        mac.arrange(&[]);
        assert_eq!(mac.agent.status().unwrap(), Status::Unknown, "{answer:?}");
        let error = error_of(mac.agent.check(Duration::ZERO));
        assert!(!error.contains("does not run"), "{answer:?}: {error}");
        let error = error_of(mac.agent.stop());
        assert!(error.contains("cannot be read"), "{answer:?}: {error}");
        assert_eq!(mac.calls("bootout"), 0, "{answer:?}");
        assert_eq!(started(pid), Some(was), "{answer:?}");
    }

    // And who has to stop it first changes nothing.
    let new = mac.new_program(ANSWERS);
    let error = error_of(mac.agent.replace_program(&new));
    assert!(error.contains("cannot be read"), "{error}");
    let mut other = mac.agent.clone();
    other.program = new;
    let error = error_of(other.install());
    assert!(error.contains("cannot be read"), "{error}");
    assert_eq!(mac.calls("bootout"), 0);
    assert_eq!(started(pid), Some(was));
    assert_eq!(inode(&mac.agent.program), kept);
    assert_eq!(std::fs::read(mac.plist()).unwrap(), plist);

    std::fs::remove_file(mac.file("answer")).unwrap();
    mac.agent.stop().unwrap();
    assert_ne!(started(pid), Some(was));
}

#[test]
fn launchd_a_process_that_becomes_unclear_during_the_stop_is_not_gone() {
    let mac = Pretend::installed();
    // No process at first. Then there is one without a number, and then launchd forgets the label.
    mac.arrange(&[
        ("print-1", "printf '\\tstate = spawn scheduled\\n'; exit 0"),
        (
            "bootout-1",
            "printf '\\tstate = running\\n' >answer; exit 0",
        ),
        ("print-4", "/bin/rm -f answer start loaded; exit 113"),
    ]);
    let error = error_of(mac.agent.stop());
    assert!(error.contains("may still run"), "{error}");
}

#[test]
fn launchd_a_failed_bootstrap_brings_the_old_plist_back() {
    let fails = "echo 'no: first' >&2; exit 5";
    let files = |mac: &Pretend| std::fs::read_dir(&mac.agent.folder).unwrap().count();

    // Nothing was there before.
    let mac = Pretend::new();
    mac.arrange(&[("bootstrap-1", fails)]);
    let error = error_of(mac.agent.install());
    assert!(error.contains("no: first"), "{error}");
    assert_eq!(files(&mac), 0, "{error}");
    assert_eq!(mac.agent.status().unwrap(), Status::NotInstalled);

    // An agent that runs.
    mac.arrange(&[]);
    mac.agent.install().unwrap();
    mac.agent.check(PATIENCE).unwrap();
    let plist = std::fs::read(mac.plist()).unwrap();
    let mut other = mac.agent.clone();
    other.program = mac.new_program(ANSWERS);
    mac.arrange(&[("bootstrap-1", fails)]);
    let error = error_of(other.install());
    assert!(error.contains("no: first"), "{error}");
    assert!(
        error.contains("launchd has started the old one again"),
        "{error}"
    );
    assert_eq!(mac.calls("bootstrap"), 2);
    assert_eq!(std::fs::read(mac.plist()).unwrap(), plist);
    assert_eq!(files(&mac), 1);
    mac.agent.check(PATIENCE).unwrap();

    // One that is installed and was stopped stays stopped.
    mac.agent.stop().unwrap();
    mac.arrange(&[("bootstrap-1", fails)]);
    let error = error_of(other.install());
    assert!(error.contains("no: first"), "{error}");
    assert!(!error.contains("again"), "{error}");
    assert_eq!(mac.calls("bootstrap"), 1);
    assert_eq!(std::fs::read(mac.plist()).unwrap(), plist);
    assert_eq!(mac.agent.status().unwrap(), Status::NotLoaded);
}

#[test]
fn launchd_says_so_if_no_daemon_runs() {
    let mac = Pretend::installed();
    let good = std::fs::read(&mac.agent.program).unwrap();
    let plain = |error: &str| {
        for part in [
            "no: first",
            "no: second",
            "No daemon runs now",
            "Log in again",
        ] {
            assert!(error.contains(part), "{part}: {error}");
        }
        let by_hand = format!("run --state '{}'", mac.agent.state.display());
        assert!(error.contains(&by_hand), "{error}");
        assert_eq!(mac.agent.status().unwrap(), Status::NotLoaded);
    };
    let mut other = mac.agent.clone();
    other.program = mac.new_program(ANSWERS);
    mac.arrange(&[
        ("bootstrap-1", "echo 'no: first' >&2; exit 5"),
        ("bootstrap-2", "echo 'no: second' >&2; exit 5"),
    ]);
    plain(&error_of(other.install()));

    // The new program is never started, and then the old one is not either.
    mac.agent.start().unwrap();
    mac.agent.check(PATIENCE).unwrap();
    mac.arrange(&[
        ("bootstrap-1", "echo 'no: first' >&2; exit 5"),
        ("bootstrap-2", "echo 'no: second' >&2; exit 5"),
    ]);
    let new = mac.new_program(ENDS);
    plain(&error_of(mac.agent.replace_program(&new)));
    assert_eq!(std::fs::read(&mac.agent.program).unwrap(), good);

    // Nothing of that if one runs, although the way back failed: its folder could not be read.
    mac.agent.start().unwrap();
    mac.agent.check(PATIENCE).unwrap();
    let folder = mac.root.join("program");
    let closes = format!(
        "/bin/chmod 300 '{}'; echo 'no: first' >&2; exit 5",
        folder.display()
    );
    mac.arrange(&[("bootstrap-1", &closes)]);
    let error = error_of(mac.agent.replace_program(&new));
    mode(&folder, 0o755);
    assert!(error.contains("cannot sync"), "{error}");
    assert!(error.contains("A daemon answers all the same"), "{error}");
    assert!(!error.contains("No daemon"), "{error}");
}

#[test]
fn launchd_a_failed_install_speaks_of_the_agent_that_is_installed() {
    let mac = Pretend::installed();
    let mut other = mac.agent.clone();
    other.program = mac.new_program(ANSWERS);
    other.state = mac.root.join("state2");
    std::fs::create_dir(&other.state).unwrap();
    private_state(&other.state);
    let first = "echo 'no: first' >&2; exit 5";
    let second = ("bootstrap-2", "echo 'no: second' >&2; exit 5");
    let not_the_new_one = |error: &str| {
        for path in [&other.program, &other.state] {
            assert!(!error.contains(path.to_str().unwrap()), "{error}");
        }
    };

    // The old plist is back, and nothing runs.
    mac.arrange(&[("bootstrap-1", first), second]);
    let error = error_of(other.install());
    let by_hand = format!(
        "No daemon runs now. Log in again, or start a daemon by hand: '{}' run --state '{}'",
        mac.agent.program.display(),
        mac.agent.state.display()
    );
    assert!(error.contains(&by_hand), "{error}");
    not_the_new_one(&error);

    // The old daemon runs, although its folder could not be synced.
    mac.agent.start().unwrap();
    mac.agent.check(PATIENCE).unwrap();
    let folder = mac.agent.folder.display();
    let closes = format!("/bin/chmod 300 '{folder}'; {first}");
    mac.arrange(&[("bootstrap-1", &closes)]);
    let error = error_of(other.install());
    mode(&mac.agent.folder, 0o755);
    assert!(error.contains("cannot sync"), "{error}");
    assert!(error.contains("A daemon answers all the same"), "{error}");
    not_the_new_one(&error);
    mac.agent.check(Duration::ZERO).unwrap();

    // What is installed cannot be read, so no folder is named.
    let spoils = format!("echo nothing >\"$3\"; /bin/chmod 555 '{folder}'; {first}");
    mac.arrange(&[("bootstrap-1", &spoils), second]);
    let error = error_of(other.install());
    mode(&mac.agent.folder, 0o755);
    assert!(error.contains("launchd runs no daemon now"), "{error}");
    assert!(error.contains("cannot be read"), "{error}");
    assert!(!error.contains("--state '"), "{error}");
    not_the_new_one(&error);
}

#[test]
fn launchd_the_only_good_copy_is_never_deleted() {
    let mac = Pretend::installed();
    let good = std::fs::read(&mac.agent.program).unwrap();
    let folder = mac.root.join("program");
    let old = folder.join("jack-pilot.old");
    // The new program does not work, and nothing can be renamed on the way back.
    let closes = format!("/bin/chmod 555 '{}'", folder.display());
    let fails = "echo 'no: second' >&2; exit 5";
    mac.arrange(&[("bootstrap-1", &closes), ("bootstrap-2", fails)]);
    let bad = mac.new_program(HANGS);
    let short = Duration::from_secs(1);
    let error = error_of(mac.agent.replace_program_within(&bad, short));
    mode(&folder, 0o755);
    let moves = format!(
        "The old program is now {}: move it to {} first",
        old.display(),
        mac.agent.program.display()
    );
    assert!(error.contains(&moves), "{error}");
    assert_eq!(std::fs::read(&old).unwrap(), good);
    assert_eq!(std::fs::read_to_string(&mac.agent.program).unwrap(), HANGS);
    mac.agent.start().unwrap();

    let new = mac.new_program(&format!("{ANSWERS}# newer\n"));
    let refused = |why: &str| {
        mac.arrange(&[]);
        let error = error_of(mac.agent.replace_program(&new));
        for part in [
            why,
            old.to_str().unwrap(),
            &format!("{}, does not", mac.agent.program.display()),
        ] {
            assert!(error.contains(part), "{part}: {error}");
        }
        assert_eq!(std::fs::read(&old).unwrap(), good);
        assert_eq!(std::fs::read_to_string(&mac.agent.program).unwrap(), HANGS);
        assert_eq!(mac.calls("bootout"), 0);
    };
    refused("the daemon does not answer");

    // The good copy, started by hand, says nothing about the program that is installed.
    let mut by_hand = Command::new(&old);
    by_hand.args(["run", "--state"]).arg(&mac.agent.state);
    let by_hand = start_to_stay(&mut by_hand).unwrap();
    let socket = mac.agent.state.join("admin.sock");
    eventually("the one started by hand", || {
        std::os::unix::net::UnixStream::connect(&socket).ok()
    });
    refused("another daemon answers in its place");
    drop(by_hand);

    // The installed one works again, so the copy is no longer needed.
    mac.agent.stop().unwrap();
    program(&mac.agent.program, Some(ANSWERS));
    mac.agent.start().unwrap();
    mac.agent.check(PATIENCE).unwrap();
    mac.agent.replace_program_within(&new, PATIENCE).unwrap();
    let newer = std::fs::read(&new).unwrap();
    assert_eq!(std::fs::read(&mac.agent.program).unwrap(), newer);
    assert!(!old.exists());

    // A second name of the installed program is no copy, also if no daemon runs.
    mac.agent.stop().unwrap();
    std::fs::hard_link(&mac.agent.program, &old).unwrap();
    mac.agent.replace_program_within(&new, PATIENCE).unwrap();
    assert!(!old.exists());
}

fn inode(path: &Path) -> Option<u64> {
    std::fs::metadata(path).ok().map(|m| m.ino())
}

/// What launchd says about the label.
fn print(domain: &str, label: &str) -> String {
    // SAFETY: geteuid takes no arguments, touches no memory and cannot fail.
    let user = unsafe { libc::geteuid() };
    let print = Command::new("/bin/launchctl")
        .arg("print")
        .arg(format!("{domain}/{user}/{label}"))
        .output()
        .unwrap();
    String::from_utf8_lossy(&print.stdout).into_owned()
}

#[test]
#[ignore = "starts an agent in launchd"]
fn launchd_install_runs_and_a_client_connects() {
    let mac = Mac::installed();
    let print = print("gui", &mac.agent.label);
    assert!(print.contains("state = running"), "{print}");
    let mode_of = |path: PathBuf| std::fs::metadata(path).unwrap().mode() & 0o777;
    assert_eq!(mode_of(mac.agent.state.join(LOG)), 0o600);
    assert_eq!(
        mode_of(mac.agent.folder.join(format!("{}.plist", mac.agent.label))),
        0o644
    );
    mac.pair();
    mac.assert_connects();

    // Again over it: the old process has ended, and a new one answers.
    let before = mac.pid();
    let was = started(before).unwrap();
    mac.agent.install().unwrap();
    assert_ne!(started(before), Some(was));
    mac.agent.check(PATIENCE).unwrap();
    assert_ne!(mac.pid(), before);
}

#[test]
#[ignore = "starts an agent in launchd"]
fn launchd_is_back_within_15_seconds_after_kill_9() {
    let mac = Mac::installed();
    mac.pair();
    let before = mac.pid();
    let was = started(before).unwrap();
    let begin = Instant::now();
    // SAFETY: it only takes numbers, and the process is the daemon of this test.
    assert_eq!(unsafe { libc::kill(before as i32, libc::SIGKILL) }, 0);
    let after = eventually("another daemon that answers", || {
        let pid = match mac.agent.status().unwrap() {
            Status::Running { pid } if pid != before => pid,
            _ => return None,
        };
        mac.agent.check(Duration::ZERO).is_ok().then_some(pid)
    });
    let took = begin.elapsed();
    println!("back after {took:?}");
    assert!(took < Duration::from_secs(15), "{took:?}");
    assert_ne!(after, before);
    assert_ne!(started(before), Some(was));
    mac.assert_connects();
}

#[test]
#[ignore = "starts an agent in launchd"]
fn launchd_remove_leaves_nothing() {
    let mac = Mac::installed();
    let pid = mac.pid();
    let was = started(pid).unwrap();

    mac.agent.stop().unwrap();
    assert_eq!(mac.agent.status().unwrap(), Status::NotLoaded);
    assert_ne!(started(pid), Some(was));
    mac.agent.start().unwrap();
    mac.agent.check(PATIENCE).unwrap();

    let pid = mac.pid();
    let was = started(pid).unwrap();
    // As the example does it, which knows only the label and the folder.
    let named = named(&mac.agent.label, mac.agent.folder.clone());
    named.remove().unwrap();
    assert_eq!(std::fs::read_dir(&mac.agent.folder).unwrap().count(), 0);
    assert_eq!(named.status().unwrap(), Status::NotInstalled);
    assert_ne!(started(pid), Some(was));
    let listed = Command::new("/bin/launchctl").arg("list").output().unwrap();
    assert!(!String::from_utf8_lossy(&listed.stdout).contains(&mac.agent.label));
    named.remove().unwrap();
}

#[test]
#[ignore = "starts an agent in launchd"]
fn launchd_a_background_agent_is_found_and_removed() {
    let mut mac = Mac::new();
    mac.agent.session = Session::Background;
    mac.set_ports();
    mac.agent.install().unwrap();
    mac.agent.check(PATIENCE).unwrap();
    // Without being told which session it is.
    let named = named(&mac.agent.label, mac.agent.folder.clone());
    assert!(matches!(named.status().unwrap(), Status::Running { .. }));
    named.stop().unwrap();
    assert_eq!(named.status().unwrap(), Status::NotLoaded);
    named.start().unwrap();
    mac.agent.check(PATIENCE).unwrap();
    assert!(print("user", &mac.agent.label).contains("state = running"));
    named.remove().unwrap();
    assert_eq!(named.status().unwrap(), Status::NotInstalled);
}

#[test]
#[ignore = "starts an agent in launchd"]
fn launchd_status_gives_the_last_exit_code() {
    let mac = Mac::new();
    program(&mac.agent.program, Some("#!/bin/sh\nexit 3\n"));
    mac.agent.install().unwrap();
    let ended = Status::NotRunning { last_exit: Some(3) };
    eventually("the exit code", || {
        (mac.agent.status().unwrap() == ended).then_some(())
    });
    let error = format!("{:#}", mac.agent.check(Duration::ZERO).unwrap_err());
    assert!(error.contains("does not run"), "{error}");
}

#[test]
#[ignore = "starts an agent in launchd"]
fn launchd_replace_stops_then_starts_the_new_program() {
    let mac = Mac::installed();
    mac.pair();
    let before = mac.pid();
    let was = started(before).unwrap();
    let new = mac.root.join("new-program");
    program(&new, None);

    // Looks all the time, and notes whether the old process still ran when the file was another one.
    let done = Arc::new(AtomicBool::new(false));
    let watch = {
        let (path, done) = (mac.agent.program.clone(), done.clone());
        let old = inode(&path);
        thread::spawn(move || loop {
            let last = done.load(Ordering::SeqCst);
            if inode(&path) != old {
                return Some(started(before) == Some(was));
            }
            if last {
                return None;
            }
            thread::sleep(Duration::from_millis(1));
        })
    };
    let replaced = mac.agent.replace_program(&new);
    done.store(true, Ordering::SeqCst);
    replaced.unwrap();
    let ran = watch
        .join()
        .unwrap()
        .expect("the file is still the old one");
    assert!(!ran, "the file changed under the running daemon");

    assert_ne!(mac.pid(), before);
    assert_eq!(mac.beside_the_program(), ["jack-pilot"]);
    mac.assert_connects();
    // The guard is the program of the daemon, so this needs the new file to be in order.
    mac.assert_starts_a_session("login-fix");
}

#[test]
#[ignore = "starts an agent in launchd"]
fn launchd_a_broken_new_program_is_undone() {
    let mac = Mac::installed();
    mac.pair();
    let good = std::fs::read(&mac.agent.program).unwrap();
    let kept = inode(&mac.agent.program);
    for (name, script) in [
        ("ends-at-once", "#!/bin/sh\nexit 1\n"),
        ("never-answers", "#!/bin/sh\nexec /bin/sleep 600\n"),
    ] {
        let new = mac.root.join(name);
        program(&new, Some(script));
        let before = mac.pid();
        let error = mac.agent.replace_program_within(&new, SHORT).unwrap_err();
        let error = format!("{error:#}");
        assert!(
            error.contains("the old one answers again"),
            "{name}: {error}"
        );
        assert_eq!(inode(&mac.agent.program), kept, "{name}");
        assert_eq!(std::fs::read(&mac.agent.program).unwrap(), good, "{name}");
        assert_eq!(mac.beside_the_program(), ["jack-pilot"], "{name}");
        mac.agent.check(Duration::ZERO).unwrap();
        assert_ne!(mac.pid(), before, "{name}");
        mac.assert_connects();
    }
    mac.assert_starts_a_session("login-fix");
}

#[test]
#[ignore = "starts an agent in launchd"]
fn launchd_what_cannot_be_cleared_away_stops_nothing() {
    let mac = Mac::installed();
    mac.pair();
    let new = mac.root.join("new-program");
    program(&new, None);
    std::fs::create_dir(mac.root.join("program/jack-pilot.old")).unwrap();
    let before = mac.pid();
    let error = mac.agent.replace_program_within(&new, SHORT).unwrap_err();
    let error = format!("{error:#}");
    assert!(error.contains("jack-pilot.old"), "{error}");
    mac.agent.check(Duration::ZERO).unwrap();
    assert_eq!(mac.pid(), before, "{error}");
    mac.assert_connects();
}

#[test]
#[ignore = "starts an agent in launchd"]
fn launchd_a_failure_on_the_way_back_still_starts_the_old_program() {
    let mac = Mac::installed();
    mac.pair();
    let folder = mac.root.join("program");
    let good = std::fs::read(&mac.agent.program).unwrap();
    // It takes away the right to read its folder, so that the folder cannot be synced on the way back.
    let new = mac.root.join("new-program");
    let script = format!(
        "#!/bin/sh\n/bin/chmod 300 '{}'\nexec /bin/sleep 600\n",
        folder.display()
    );
    program(&new, Some(&script));
    let replaced = mac.agent.replace_program_within(&new, SHORT);
    mode(&folder, 0o755);
    let error = format!("{:#}", replaced.unwrap_err());
    assert!(error.contains("cannot sync"), "{error}");
    mac.agent.check(PATIENCE).unwrap();
    assert_eq!(std::fs::read(&mac.agent.program).unwrap(), good);
    mac.assert_connects();
}

#[test]
#[ignore = "starts an agent in launchd"]
fn launchd_a_failed_install_leaves_the_old_agent_running() {
    let mac = Mac::installed();
    mac.pair();
    mode(&mac.agent.folder, 0o555);
    let installed = mac.agent.install();
    mode(&mac.agent.folder, 0o755);
    let error = format!("{:#}", installed.unwrap_err());
    assert!(error.contains("cannot write"), "{error}");
    mac.agent.check(PATIENCE).unwrap();
    mac.assert_connects();
}

#[test]
#[ignore = "starts an agent in launchd"]
fn launchd_the_given_program_is_never_deleted() {
    let mac = Mac::installed();
    mac.pair();
    let before = mac.pid();
    for name in ["jack-pilot.new", "jack-pilot.old"] {
        let beside = mac.root.join("program").join(name);
        program(&beside, None);
        let link = mac.root.join("link-to-it");
        let _ = std::fs::remove_file(&link);
        std::os::unix::fs::symlink(&beside, &link).unwrap();
        for given in [&beside, &link] {
            let error = mac.agent.replace_program_within(given, SHORT).unwrap_err();
            let error = format!("{error:#}");
            assert!(error.contains("Move it elsewhere"), "{name}: {error}");
            assert!(beside.exists(), "{name}: the file is gone");
        }
        std::fs::remove_file(beside).unwrap();
    }
    assert_eq!(mac.pid(), before);
    mac.assert_connects();
}

/// In front of the real one. It starts nothing that would read the owner's `~/.jack`, and no agent with the
/// label that people use.
const GUARDED_LAUNCHCTL: &str = r#"#!/bin/sh
here=${0%/*}
if [ "$1" = bootstrap ]; then
  value() { /usr/bin/plutil -extract "$1" raw -o - "$2"; }
  case $(value Label "$3") in dev.jackpilot.test-*) ;; *) echo "a wrong label" >&2; exit 99 ;; esac
  home=$(value EnvironmentVariables.HOME "$3")
  [ "$home" = "$(/bin/cat "$here/home")" ] || { echo "a wrong home: $home" >&2; exit 99; }
  echo "$home" >>"$here/bootstrapped"
fi
exec /bin/launchctl "$@"
"#;
/// Notes its environment, and then does what the usual stand-in does.
const NOTING_JACK: &str = r#"#!/usr/bin/python3
import json, os, runpy
here = os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(here, "got"), "a") as file:
    file.write(json.dumps(dict(os.environ)) + "\n")
runpy.run_path(os.path.join(here, "stand_in.py"), run_name="__main__")
"#;
const SETTINGS: [(&str, &str); 3] = [
    ("JACK_BASE_URL", "http://127.0.0.1:9/kept-Yb3mQsLe6tJd"),
    ("JACK_MODEL", "test-model-Vf5rGkXa8wNu"),
    ("JACK_API_KEY", "not-a-real-key-Ph2zCoTi9bEy"),
];

/// The whole wizard on a Mac of its own: the step and not the test makes the agent, and the real launchd runs
/// the real daemon. In the last step the real client is paired and gets the test.
struct SetUp {
    mac: Rc<Mac>,
    wizard: Wizard,
}

impl SetUp {
    /// Jack trusts three folders, and the first and the last one are chosen.
    fn new() -> Self {
        for _ in 0..STARTS {
            let set_up = Self::prepared();
            match set_up.go(false) {
                Ended::Well => return set_up,
                // The port is taken. The next Mac has another one.
                Ended::Refused(e) if e.contains("does not listen on 127.0.0.1") => {}
                other => panic!("{other:?}: {}", set_up.wizard.said()),
            }
        }
        panic!("no port is free");
    }

    fn prepared() -> Self {
        let mut mac = Mac::new();
        mac.set_ports();
        let home = mac.root.join("alex");
        let trusted = ["shop-api", "login-fix", "docs"].map(|name| home.join(name));
        for folder in &trusted {
            std::fs::create_dir_all(folder).unwrap();
        }
        let list = home.join(".jack/trusted-workspaces.json");
        std::fs::write(list, json!(trusted).to_string()).unwrap();
        let config = mac.agent.state.join("config.json");
        let mut text: Value = serde_json::from_slice(&std::fs::read(&config).unwrap()).unwrap();
        text["projects"] = json!([]);
        std::fs::write(&config, text.to_string()).unwrap();
        program(&mac.root.join("bin/jack"), Some(NOTING_JACK));
        program(&mac.root.join("bin/launchctl"), Some(GUARDED_LAUNCHCTL));
        std::fs::write(mac.root.join("bin/home"), home.to_str().unwrap()).unwrap();

        let (mut folders, mut programs) = pretend_names(&mac.root);
        folders.state.clone_from(&mac.agent.state);
        folders.jack_config = home.join(".jack");
        folders.home = home;
        folders.agents.clone_from(&mac.agent.folder);
        folders.label.clone_from(&mac.agent.label);
        programs.launchctl = mac.root.join("bin/launchctl");
        programs.plutil = PLUTIL.into();
        programs.jack = Some(mac.root.join("bin/jack"));
        let source = mac.root.join("program/jack-pilot");
        // The state folder has its mark, so nothing asks for another one.
        let mut wizard = Wizard::new(folders, programs, source, "/usr/bin/false".into());
        wizard.set_env(&SETTINGS);
        wizard.answers(&[
            // Only on a very busy Mac: `jack --version` has a short time.
            ("Go on all the same?", "y"),
            ("when you are away?", "n"),
            ("Their numbers", "1 3"),
            ("Full path of a folder", ""),
            ("Keep the model settings", "y"),
            ("Do this now?", "y"),
            ("Delete the model settings", "y"),
        ]);
        {
            let mut world = wizard.world.borrow_mut();
            world.connects = true;
            world.present = vec![Present {
                interface: "lo0".into(),
                addr: Ipv4Addr::LOCALHOST.into(),
            }];
        }
        // For the client, and for the end of the test.
        mac.agent.program = wizard.copy();
        let mac = Rc::new(mac);
        let mut listening = None;
        let pair = {
            let mac = mac.clone();
            move || {
                mac.pair();
                // It stays connected to the end of the test.
                listening.replace(mac.client(&["listen"]));
                Ok(Identity::load_or_create(&mac.root.join("client"))?.fingerprint)
            }
        };
        wizard.world.borrow_mut().pair = Some(Box::new(pair));
        Self { mac, wizard }
    }

    /// All steps but the one for SSH, which has a test file of its own and is only for people who are away.
    fn go(&self, undo: bool) -> Ended {
        let steps: Vec<Box<dyn Step>> = vec![
            Box::<System>::default(),
            Box::new(WireGuard),
            Box::new(Sleep),
            Box::<ProjectFolders>::default(),
            self.wizard.step(),
            Box::new(PairDevice::pretend(PATIENCE, PATIENCE)),
        ];
        self.wizard.go_with(undo, steps)
    }
}

#[test]
#[ignore = "starts an agent in launchd"]
fn launchd_setup_lists_exactly_the_chosen_projects() {
    let SetUp { mac, wizard } = &SetUp::new();
    // The guard in front of `launchctl` let it start, so the plist names the home folder of this test.
    let homes = std::fs::read_to_string(mac.root.join("bin/bootstrapped")).unwrap();
    assert_eq!(homes.trim_end(), mac.root.join("alex").to_str().unwrap());
    let port = mac.said();
    let port = port.lines().find_map(|l| l.strip_prefix("listening on "));
    wizard.says(&[
        &format!("The daemon answers on {}.", port.unwrap()),
        "Test message: the device has confirmed it.",
        "Test notification: the device has confirmed it.",
    ]);

    let said = mac.ask(&["projects"]);
    let listed = said["projects"].as_array().unwrap();
    let names: Vec<_> = listed.iter().map(|p| p.as_str().unwrap()).collect();
    assert_eq!(names, ["shop-api", "docs"], "{said}");
    mac.assert_starts_a_session("chosen");
    // Jack trusts this one too, but it was not chosen.
    let mut client = mac.client(&["--json", "start", "login-fix", "--name", "not-chosen"]);
    assert_ne!(client.end(), 0);
    let said = text(&client.said) + &text(&client.errors);
    assert!(said.contains("no such project"), "{said}");
}

#[test]
#[ignore = "starts an agent in launchd"]
fn launchd_setup_model_settings_reach_a_session() {
    let SetUp { mac, .. } = &SetUp::new();
    // The environment of the daemon, as launchd gave it.
    let mut ps = Command::new("/bin/ps");
    ps.args(["-wwE", "-o", "command=", "-p", &mac.pid().to_string()]);
    let env = String::from_utf8(ps.output().unwrap().stdout).unwrap();
    assert!(env.contains(" HOME="), "{env}");
    let plist = mac.agent.folder.join(format!("{}.plist", mac.agent.label));
    let plist = std::fs::read_to_string(plist).unwrap();
    for (name, value) in SETTINGS {
        for text in [&env, &plist, &mac.said()] {
            assert!(!text.contains(name) && !text.contains(value), "{name}");
        }
    }

    let got = mac.root.join("bin/got");
    // What came before is from the wizard, which asked for the version. On a busy Mac it doesn't wait for that.
    let before = std::fs::read_to_string(&got).unwrap_or_default();
    for (name, _) in SETTINGS {
        assert!(!before.contains(name), "{name}");
    }
    mac.assert_starts_a_session("login-fix");
    let after = std::fs::read_to_string(&got).unwrap();
    let new: Vec<_> = after[before.len()..].lines().collect();
    assert!(!new.is_empty());
    for line in new {
        let env: Value = serde_json::from_str(line).unwrap();
        for (name, value) in SETTINGS {
            assert_eq!(env[name], value);
        }
    }
}

#[test]
#[ignore = "starts an agent in launchd"]
fn launchd_setup_undo_leaves_nothing() {
    let set_up = SetUp::new();
    let (mac, wizard) = (&set_up.mac, &set_up.wizard);
    let pid = mac.pid();
    let was = started(pid).unwrap();
    let list = mac.root.join("alex/.jack/trusted-workspaces.json");
    let trusted = std::fs::read(&list).unwrap();
    assert!(wizard.copy().exists() && wizard.settings().exists());

    assert_eq!(set_up.go(true), Ended::Well, "{}", wizard.said());
    wizard.says(&["paired device 1: this stays."]);
    assert_ne!(started(pid), Some(was));
    assert_eq!(mac.agent.status().unwrap(), Status::NotInstalled);
    for domain in ["gui", "user"] {
        assert_eq!(print(domain, &mac.agent.label), "");
    }
    assert_eq!(std::fs::read_dir(&mac.agent.folder).unwrap().count(), 0);
    let state = &mac.agent.state;
    for name in ["bin", "model.json", "setup.json", "admin.sock"] {
        assert!(!state.join(name).exists(), "{name}");
    }
    let config: Value =
        serde_json::from_slice(&std::fs::read(state.join("config.json")).unwrap()).unwrap();
    assert_eq!(config["projects"], json!([]));
    // What it says that it leaves.
    for name in ["identity.key", "devices.json", LOG] {
        assert!(state.join(name).exists(), "{name}");
    }
    assert_eq!(std::fs::read(&list).unwrap(), trusted);
}
