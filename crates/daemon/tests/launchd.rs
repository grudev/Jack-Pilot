//! The daemon as a real launchd agent. Every test has a label, a plist folder, a state folder, a home folder
//! and ports of its own, and takes its agent out again. The real label is never used.
//!
//! These tests are ignored, because they start agents in the launchd of whoever runs them.

mod common;

use std::fs::Permissions;
use std::net::Ipv4Addr;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use common::*;
use jack_pilot::service::launchd::{Agent, Session, Status, LOG};
use jack_pilot::state::{State, NO_BACKUP_MARK};
use jack_pilot_proto::PairingCode;
use serde_json::{json, Value};

/// For a new program that is broken. The old one gets the usual time.
const SHORT: Duration = Duration::from_secs(8);
/// So many times in a row a port is in use only if the program itself is the reason.
const STARTS: usize = 20;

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

fn mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

/// A copy of the daemon outside of `target`, or another program in its place.
fn program(path: &Path, script: Option<&str>) {
    match script {
        Some(script) => std::fs::write(path, script).unwrap(),
        None => drop(std::fs::copy(DAEMON, path).unwrap()),
    }
    mode(path, 0o755);
}

impl Mac {
    /// Nothing is installed yet.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["alex/shop-api", "alex/.jack", "bin", "program", "state"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        mode(&root.join("state"), 0o700);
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
        // The mark that `tmutil` would leave, so that nothing starts it here.
        let marked = Command::new("/usr/bin/xattr")
            .args(["-w", NO_BACKUP_MARK.to_str().unwrap(), "test"])
            .arg(root.join("state"))
            .status()
            .unwrap();
        assert!(marked.success());
        let mut state = State::open(&root.join("state")).unwrap();
        let mut config = state.config().clone();
        config.listen.interfaces.clear();
        config.listen.addresses = vec![Ipv4Addr::LOCALHOST.into()];
        config.projects = projects.into();
        state.set_config(config).unwrap();
        drop(state);

        let label = format!("dev.jackpilot.test-{}", uuid::Uuid::new_v4().simple());
        let mut agent = Agent::named(&label, root.join("agents"));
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
        let started = self.ask(&["start", "shop-api", "--name", name]);
        assert!(started["session"]["session"].is_string(), "{started}");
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
    let named = Agent::named(&mac.agent.label, mac.agent.folder.clone());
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
    let named = Agent::named(&mac.agent.label, mac.agent.folder.clone());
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
        assert!(error.contains("the old one runs again"), "{name}: {error}");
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
