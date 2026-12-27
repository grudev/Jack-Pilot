//! The limit of `daemon.log`, and what `run` says about the model settings.
//!
//! `watch` looks at the standard output and error of its own process. So the tests of it run this test
//! program again, as one test, with the outputs that they want.

use std::fs::{File, OpenOptions, Permissions};
use std::io::{self, Read, Write};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::ptr::null_mut;
use std::thread;
use std::time::{Duration, Instant};

use jack_pilot::model::{self, Model};
use jack_pilot::own_log::{self, Limits};
use jack_pilot::state::NO_BACKUP_MARK;

const PROGRAM: &str = env!("CARGO_BIN_EXE_jack-pilot");
/// In the environment of the second process, its folder.
const CHILD_DIR: &str = "JACK_PILOT_OWN_LOG_TEST_DIR";
/// Only reached when something is broken.
const PATIENCE: Duration = Duration::from_secs(60);
const SMALL: Limits = Limits {
    most: 4096,
    keep: 1024,
};
const SOON: Duration = Duration::from_millis(5);
/// What `run` says on its first line with nowhere to listen.
const UP: &str = "no address to listen on yet";

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "never: {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// Numbered lines of 100 bytes each.
fn lines(numbers: std::ops::Range<u32>) -> String {
    numbers.map(|n| format!("line {n:094}\n")).collect()
}

fn read(path: &Path) -> String {
    String::from_utf8_lossy(&std::fs::read(path).unwrap()).into_owned()
}

fn mode(path: &Path) -> u32 {
    std::fs::symlink_metadata(path)
        .unwrap()
        .permissions()
        .mode()
        & 0o777
}

/// As launchd opens it, but without `O_APPEND`, which is the worst case.
fn open_to_write(path: &Path) -> File {
    let mut options = OpenOptions::new();
    options.write(true).create(true).truncate(false);
    options.open(path).unwrap()
}

/// A state folder for `run` with an interface that this Mac does not have, so that it takes no port.
fn state_folder() -> tempfile::TempDir {
    let mut builder = tempfile::Builder::new();
    let private = builder.permissions(Permissions::from_mode(0o700));
    let dir = private.tempdir().unwrap();
    // The mark that `tmutil` would leave, so that nothing starts it here.
    let mut mark = Command::new("/usr/bin/xattr");
    mark.args(["-w", NO_BACKUP_MARK.to_str().unwrap(), "test"]);
    assert!(mark.arg(dir.path()).status().unwrap().success());
    let config = r#"{"version":1,"listen":{"interfaces":["absent0"],"addresses":[]},"port":8443}"#;
    let file = dir.path().join("config.json");
    std::fs::write(&file, config).unwrap();
    std::fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();
    dir
}

struct Running(Child);

impl Running {
    fn wait(&mut self) -> ExitStatus {
        let mut status = None;
        until("it ends", || {
            status = self.0.try_wait().unwrap();
            status.is_some()
        });
        status.unwrap()
    }

    fn stop(&mut self) {
        // SAFETY: it only sends a signal, to a child that has not been waited for.
        assert_eq!(unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) }, 0);
        assert!(self.wait().success());
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn run(dir: &Path) -> Command {
    let mut command = Command::new(PROGRAM);
    command.args(["run", "--state"]).arg(dir);
    command
        .env_clear()
        .env("HOME", dir)
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::null());
    command
}

#[test]
fn own_log_is_cut_at_the_start() {
    // One check of a file that another one is open to write, as the daemon has it.
    let dir = tempfile::tempdir().unwrap();
    let (log, old) = (
        dir.path().join("daemon.log"),
        dir.path().join("daemon.log.1"),
    );
    let elsewhere = dir.path().join("elsewhere");
    std::fs::write(&elsewhere, "untouched").unwrap();
    symlink(&elsewhere, &old).unwrap();
    std::fs::write(&log, lines(0..40)).unwrap();
    let file = open_to_write(&log);
    assert!(!own_log::trim(&file, dir.path(), SMALL).unwrap());
    assert_eq!(read(&log), lines(0..40));

    std::fs::write(&log, lines(0..50)).unwrap();
    assert!(own_log::trim(&file, dir.path(), SMALL).unwrap());
    assert_eq!(read(&log), "");
    // 1024 bytes are 10 lines and a part of one, which is left out.
    assert_eq!(read(&old), lines(40..50));
    assert_eq!(mode(&old), 0o600);
    assert!(std::fs::symlink_metadata(&old).unwrap().is_file());
    assert_eq!(read(&elsewhere), "untouched");

    // Just at the start of a line, the whole amount is kept.
    std::fs::write(&log, lines(0..50)).unwrap();
    let ten = Limits {
        keep: 1000,
        ..SMALL
    };
    assert!(own_log::trim(&file, dir.path(), ten).unwrap());
    assert_eq!(read(&old), lines(40..50));

    // A symlink in the place of the log is not followed.
    std::fs::remove_file(&log).unwrap();
    std::fs::write(&elsewhere, lines(0..50)).unwrap();
    symlink(&elsewhere, &log).unwrap();
    let file = open_to_write(&elsewhere);
    assert!(own_log::trim(&file, dir.path(), SMALL).is_err());
    assert_eq!(read(&elsewhere), lines(0..50));

    // The daemon does it before it writes anything.
    let dir = state_folder();
    let (log, old) = (
        dir.path().join("daemon.log"),
        dir.path().join("daemon.log.1"),
    );
    std::fs::write(&log, lines(0..30_000)).unwrap();
    let mut command = run(dir.path());
    command.stdout(open_to_write(&log));
    command.stderr(open_to_write(&log));
    let mut daemon = Running(command.spawn().unwrap());
    until("it is up", || read(&log).contains(UP));
    daemon.stop();
    let now = read(&log);
    assert!(now.len() < 4096 && !now.contains('\0'), "{}", now.len());
    assert!(now.contains("JACK_BASE_URL"), "{now}");
    let kept = read(&old);
    let most = Limits::default().keep as usize;
    assert!(
        kept.len() > most - 100 && kept.len() <= most,
        "{}",
        kept.len()
    );
    assert!(kept.starts_with("line "));
    assert!(kept.ends_with(&lines(29_999..30_000)));
    assert_eq!(mode(&old), 0o600);
}

#[test]
fn own_log_is_cut_while_it_grows_and_has_no_hole() {
    const NAME: &str = "own_log_is_cut_while_it_grows_and_has_no_hole";
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        return grow(Path::new(&dir));
    }
    let dir = tempfile::tempdir().unwrap();
    let log = dir.path().join("daemon.log");
    let mut command = again(NAME, dir.path());
    // Opened twice, as launchd does: each has a place of its own in the file.
    command.stdout(open_to_write(&log));
    command.stderr(open_to_write(&log));
    let mut child = Running(command.spawn().unwrap());
    let status = child.wait();
    let now = read(&log);
    assert!(status.success(), "{now}");
    assert!(dir.path().join("ran").exists(), "{now}");
    assert!(!now.contains('\0'));
    assert!(now.starts_with("out 2\nerr 2\n"), "{now}");
    let old = read(&dir.path().join("daemon.log.1"));
    assert!(!old.contains('\0'));
    assert!(old.ends_with(&lines(299..300)), "{old}");
}

/// The second process: writes more than the limit, three times, and after each cut a line to each output.
fn grow(dir: &Path) {
    let log = dir.join("daemon.log");
    let len = || std::fs::metadata(&log).unwrap().len();
    own_log::watch(dir, SMALL, SOON);
    for round in 0..3 {
        // In one piece, so that a cut takes all of it or nothing.
        let much = lines(round * 100..(round + 1) * 100);
        io::stdout().write_all(much.as_bytes()).unwrap();
        until("it is cut", || len() == 0);
        println!("out {round}");
        eprintln!("err {round}");
        assert_eq!(read(&log), format!("out {round}\nerr {round}\n"));
    }
    File::create(dir.join("ran")).unwrap();
}

#[test]
fn own_log_leaves_other_outputs_alone() {
    const NAME: &str = "own_log_leaves_other_outputs_alone";
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        return leave_alone(Path::new(&dir));
    }
    for outputs in ["pipe", "terminal", "file"] {
        let dir = tempfile::tempdir().unwrap();
        let log = dir.path().join("daemon.log");
        std::fs::write(&log, lines(0..50)).unwrap();
        let other = dir.path().join("other");
        std::fs::create_dir(&other).unwrap();
        let other = other.join("daemon.log");
        std::fs::write(&other, lines(0..50)).unwrap();

        let mut command = again(NAME, dir.path());
        let mut terminal = None;
        match outputs {
            "pipe" => {
                command.stdout(Stdio::piped()).stderr(Stdio::piped());
            }
            "terminal" => {
                let (master, slave) = open_terminal();
                command.stdout(slave.try_clone().unwrap()).stderr(slave);
                terminal = Some(master);
            }
            _ => {
                // Both at the end, as their lines must not replace the ones that are there.
                let mut options = OpenOptions::new();
                let file = options.write(true).open(&other).unwrap();
                let mut end = &file;
                io::Seek::seek(&mut end, io::SeekFrom::End(0)).unwrap();
                command.stdout(file.try_clone().unwrap()).stderr(file);
            }
        }
        let mut child = Running(command.spawn().unwrap());
        // The command holds the other ends of the terminal.
        drop(command);
        let readers: [Option<Box<dyn Read + Send>>; 3] = [
            terminal.map(|t| Box::new(t) as _),
            child.0.stdout.take().map(|p| Box::new(p) as _),
            child.0.stderr.take().map(|p| Box::new(p) as _),
        ];
        for mut from in readers.into_iter().flatten() {
            thread::spawn(move || io::copy(&mut from, &mut io::sink()));
        }
        assert!(child.wait().success(), "{outputs}: {}", read(&other));
        assert!(dir.path().join("ran").exists(), "{outputs}");
        assert_eq!(read(&log), lines(0..50), "{outputs}");
        assert!(read(&other).starts_with(&lines(0..50)), "{outputs}");
        assert!(!dir.path().join("daemon.log.1").exists(), "{outputs}");
        assert!(!other.with_extension("log.1").exists(), "{outputs}");
    }
}

/// The second process. `watch` decides before it returns, so there is nothing to wait for.
fn leave_alone(dir: &Path) {
    // SAFETY: it only takes numbers.
    let flags = || [1, 2].map(|fd| unsafe { libc::fcntl(fd, libc::F_GETFL) });
    let before = flags();
    own_log::watch(dir, SMALL, SOON);
    assert_eq!(flags(), before);
    File::create(dir.join("ran")).unwrap();
}

/// This test program, to run only the test `name` in the folder `dir`.
fn again(name: &str, dir: &Path) -> Command {
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", name, "--nocapture", "--test-threads=1"]);
    command.env(CHILD_DIR, dir).stdin(Stdio::null());
    command
}

fn open_terminal() -> (File, OwnedFd) {
    let (mut master, mut slave) = (0, 0);
    // SAFETY: the two places are valid for their type, and the others may be null.
    let opened =
        unsafe { libc::openpty(&mut master, &mut slave, null_mut(), null_mut(), null_mut()) };
    assert_eq!(opened, 0);
    for fd in [master, slave] {
        // SAFETY: it only sets a flag of a descriptor that was just opened.
        assert_eq!(
            unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) },
            0
        );
    }
    // SAFETY: both were just opened, and nothing else owns them.
    unsafe { (File::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) }
}

/// What is set, what `model.json` has if there is one, and which names `run` has to say.
type Case = (
    &'static [(&'static str, &'static str)],
    Option<[Option<&'static str>; 3]>,
    &'static [&'static str],
);

#[test]
fn run_names_the_model_settings_that_are_missing() {
    const URL: &str = "http://192.0.2.10/invented-url";
    const MODEL: &str = "invented-model";
    const KEY: &str = "invented-key";
    let cases: [Case; 9] = [
        (&[], None, &["JACK_BASE_URL", "JACK_MODEL"]),
        (
            &[("JACK_BASE_URL", URL), ("JACK_MODEL", "")],
            None,
            &["JACK_MODEL"],
        ),
        (
            &[("JACK_MODEL", MODEL), ("JACK_API_KEY", KEY)],
            None,
            &["JACK_BASE_URL"],
        ),
        (&[("JACK_BASE_URL", URL), ("JACK_MODEL", MODEL)], None, &[]),
        // Only spaces are no value, as for the start of a session.
        (
            &[("JACK_BASE_URL", "  "), ("JACK_MODEL", MODEL)],
            None,
            &["JACK_BASE_URL"],
        ),
        // What the file has is not missing.
        (&[], Some([Some(URL), Some(MODEL), Some(KEY)]), &[]),
        (&[], Some([Some(URL), Some(" "), None]), &["JACK_MODEL"]),
        (
            &[("JACK_BASE_URL", "")],
            Some([None, Some(MODEL), None]),
            &["JACK_BASE_URL"],
        ),
        (&[("JACK_MODEL", MODEL)], Some([Some(URL), None, None]), &[]),
    ];
    for (set, kept, missing) in cases {
        let dir = state_folder();
        if let Some(kept) = kept {
            let [url, model, key] = kept.map(|value| value.map(String::from));
            model::save(dir.path(), &Model::new(url, model, key).unwrap()).unwrap();
        }
        let (out, errors) = (dir.path().join("out"), dir.path().join("errors"));
        let mut command = run(dir.path());
        command.envs(set.iter().copied());
        command.stdout(File::create(&out).unwrap());
        command.stderr(File::create(&errors).unwrap());
        let mut daemon = Running(command.spawn().unwrap());
        // It starts all the same.
        until("it is up", || read(&out).contains(UP));
        daemon.stop();
        let (out, errors) = (read(&out), read(&errors));
        let said: Vec<_> = errors.lines().filter(|l| l.contains("JACK_")).collect();
        assert_eq!(said.len(), usize::from(!missing.is_empty()), "{errors}");
        // What helps today: nothing else sets them.
        let helps = |line: &&str| line.contains("in the terminal") && !line.contains("setup");
        assert!(said.iter().all(helps), "{errors}");
        for name in ["JACK_BASE_URL", "JACK_MODEL", "JACK_API_KEY"] {
            let named = said.iter().any(|line| line.contains(name));
            assert_eq!(named, missing.contains(&name), "{set:?}: {errors}");
        }
        for value in [URL, MODEL, KEY] {
            assert!(
                !out.contains(value) && !errors.contains(value),
                "{out}{errors}"
            );
        }
    }
}

#[test]
fn own_log_a_copy_left_by_a_killed_daemon_is_removed() {
    let dir = state_folder();
    // What a daemon leaves that is killed while it cuts its log, and names that only look like it.
    let left = dir.path().join("daemon.log.1.tmp4294967");
    let kept = [
        "daemon.log.1",
        "daemon.log.tmp4242",
        "daemon.log.2.tmp4242",
        "daemon.log.1.tmp",
        "daemon.log.1.tmp42x",
        "daemon.log.1.tmp42.old",
        "old.daemon.log.1.tmp42",
    ]
    .map(|name| dir.path().join(name));
    for file in kept.iter().chain([&left]) {
        std::fs::write(file, "half").unwrap();
    }
    let out = dir.path().join("out");
    let mut command = run(dir.path());
    command.stdout(File::create(&out).unwrap());
    command.stderr(Stdio::null());
    let mut daemon = Running(command.spawn().unwrap());
    until("it is up", || read(&out).contains(UP));
    daemon.stop();
    assert!(!left.exists());
    for file in kept {
        assert_eq!(read(&file), "half", "{}", file.display());
    }
}
