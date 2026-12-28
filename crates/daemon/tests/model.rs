//! `model.json`: who gets the model settings that the daemon keeps for Jack, and who never does.
//!
//! The daemon runs with an environment of the test's choice. The stand-in for Jack writes down what it got,
//! and so does a stand-in for git, which the guard asks when the daemon checks it before a start.

mod common;

use std::fs::Permissions;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use common::*;
use jack_pilot::model::{self, Model};
use jack_pilot::state::{State, NO_BACKUP_MARK};
use serde_json::{json, Value};

/// Nothing ever connects to it.
const URL: &str = "http://127.0.0.1:9/kept-Fe0aUiXw3zBq";
const OTHER_URL: &str = "http://127.0.0.1:9/other-Rd1gKwVt5hNc";
const NAME: &str = "test-model-Ck6yPsGx8dRm";
const KEY: &str = "not-a-real-key-Jo2tMzQf7vLe";
/// What a client gets when the file can't be used.
const UNUSABLE: &str =
    "the model settings on the Mac can't be used; `jack-pilot doctor` there says more";
const VARIABLES: [&str; 3] = ["JACK_BASE_URL", "JACK_MODEL", "JACK_API_KEY"];

/// In the environment of a second process: its state folder.
const CHILD_DIR: &str = "JACK_PILOT_MODEL_TEST_DIR";
/// In the same place, if it is to survive that it can't write.
const CHILD_LIVES: &str = "JACK_PILOT_MODEL_TEST_LIVES";

/// Notes the arguments and the environment of each call, and then does what the usual stand-in does.
const JACK: &str = r#"#!/usr/bin/python3
import json, os, runpy, sys
here = os.path.dirname(os.path.abspath(__file__))
with open(os.path.join(here, "got"), "a") as file:
    file.write(json.dumps({"args": sys.argv[1:], "env": dict(os.environ)}) + "\n")
runpy.run_path(os.path.join(here, "stand_in.py"), run_name="__main__")
"#;
const GIT: &str = r#"#!/bin/sh
/usr/bin/env >> "${0%/*}/git-env"
exec /usr/bin/git "$@"
"#;

type Kept = [Option<&'static str>; 3];
const ALL: Kept = [Some(URL), Some(NAME), Some(KEY)];

fn chmod(path: &Path, mode: u32) {
    std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

fn mode(path: &Path) -> u32 {
    let about = std::fs::symlink_metadata(path).unwrap();
    about.permissions().mode() & 0o777
}

fn keep(dir: &Path, kept: Kept) {
    let [url, model, key] = kept.map(|value| value.map(String::from));
    model::save(dir, &Model::new(url, model, key).unwrap()).unwrap();
}

fn refusal(dir: &Path) -> String {
    match model::load(dir) {
        Ok(_) => panic!("this must be refused"),
        Err(e) => format!("{e:#}"),
    }
}

/// Looks for each 8 characters of the invented end of a value. The words before it are ordinary ones, which
/// the path of a folder can have too.
fn assert_not_shown(what: &str, text: &str) {
    for value in [URL, OTHER_URL, NAME, KEY] {
        let own = value.rsplit('-').next().unwrap().as_bytes();
        assert_eq!(own.len(), 12);
        for part in own.windows(8) {
            let part = std::str::from_utf8(part).unwrap();
            assert!(!text.contains(part), "a part of a value is in {what}");
        }
    }
}

/// A daemon, a paired client, and stand-ins that note what they got. The daemon has nothing of the model yet.
async fn setup() -> Setup {
    let mut setup = Setup::new(json!([])).await;
    setup.pair();
    setup.kill_daemon();
    setup.model.clear();
    for (name, text) in [("jack", JACK), ("git", GIT)] {
        let program = setup.root.join("bin").join(name);
        std::fs::write(&program, text).unwrap();
        chmod(&program, 0o700);
        // The first start of a new program takes longest, and the guard does not wait long for git.
        let mut first = Command::new(&program);
        first.arg("--version").env_clear().stdout(Stdio::null());
        assert!(first.status().unwrap().success());
    }
    setup
}

/// Starts the daemon anew with this file and this environment, and one session. Returns the session.
fn restart(
    setup: &mut Setup,
    kept: Kept,
    env: &[(&'static str, &'static str)],
    name: &str,
) -> String {
    setup.kill_daemon();
    keep(&setup.root.join("state"), kept);
    setup.model = env.to_vec();
    setup.start_daemon();
    setup.start_session(name)
}

/// The three variables as the Jack of this session got them, in its start number `count`.
fn jack_got(setup: &Setup, session: &str, count: usize) -> [Value; 3] {
    let of_session = |call: &Value| {
        let args = call["args"].as_array().unwrap();
        // The question whether it takes a private line has the same arguments, after its own.
        args.first() == Some(&"--print".into()) && args.contains(&session.into())
    };
    let env = eventually("Jack was started", || {
        let got = std::fs::read_to_string(setup.root.join("bin/got")).unwrap();
        let calls = got
            .split_inclusive('\n')
            .filter(|line| line.ends_with('\n'));
        let mut calls = calls.map(|line| serde_json::from_str::<Value>(line).unwrap());
        let call = calls.by_ref().filter(of_session).nth(count - 1)?;
        Some(call["env"].clone())
    });
    VARIABLES.map(|name| env[name].clone())
}

fn values(all: Kept) -> [Value; 3] {
    all.map(|value| json!(value))
}

#[tokio::test(flavor = "multi_thread")]
async fn model_settings_reach_a_session_without_an_environment() {
    let mut setup = setup().await;
    // Without the file it is as it always was.
    setup.start_daemon();
    let refused = setup.client(&["--json", "start", "shop-api"]).end();
    assert_ne!(refused, 0, "a session without a model");
    eventually("it says what is missing", || {
        let log = setup.daemon_log();
        log.contains("JACK_BASE_URL and JACK_MODEL").then_some(())
    });

    let session = restart(&mut setup, ALL, &[], "login-fix");
    assert_eq!(jack_got(&setup, &session, 1), values(ALL));
    assert!(!setup.daemon_log().contains("JACK_"));

    // The next daemon gives them to the next Jack of the session.
    setup.start_daemon();
    let resumed = setup.ask(&["resume", &session]);
    assert_eq!(resumed["result"], "resumed");
    assert_eq!(jack_got(&setup, &session, 2), values(ALL));

    // The file is read once, at the start.
    model::remove(&setup.root.join("state")).unwrap();
    let session = setup.start_session("next");
    assert_eq!(jack_got(&setup, &session, 1), values(ALL));
}

#[tokio::test(flavor = "multi_thread")]
async fn model_settings_reach_only_jack() {
    let mut setup = setup().await;
    let git = setup.root.join("bin/git-env");
    let git_got = || {
        let got = std::fs::read_to_string(&git).unwrap();
        std::fs::remove_file(&git).unwrap();
        assert!(got.contains("PWD="), "it notes nothing");
        got
    };
    git_got();
    // The daemon starts the guard, and the guard starts git.
    let session = restart(&mut setup, ALL, &[], "login-fix");
    assert_eq!(jack_got(&setup, &session, 1), values(ALL));
    let got = git_got();
    assert_not_shown("the environment of git", &got);
    for name in VARIABLES {
        assert!(!got.contains(name), "git got {name}");
    }

    // What the daemon's own environment has goes to everything, so git would have shown it.
    let env = [("JACK_BASE_URL", URL), ("JACK_MODEL", NAME)];
    restart(&mut setup, ALL, &env, "next");
    assert!(git_got().contains("JACK_BASE_URL"));
}

#[tokio::test(flavor = "multi_thread")]
async fn model_settings_the_environment_wins() {
    let mut setup = setup().await;
    for (number, (env, expected)) in [
        (
            vec![("JACK_MODEL", "other-model")],
            [Some(URL), Some("other-model"), Some(KEY)],
        ),
        (
            vec![("JACK_BASE_URL", URL), ("JACK_API_KEY", "other-key")],
            [Some(URL), Some(NAME), Some("other-key")],
        ),
        // Empty is not set.
        (
            vec![
                ("JACK_BASE_URL", ""),
                ("JACK_MODEL", "  "),
                ("JACK_API_KEY", ""),
            ],
            ALL,
        ),
        (
            vec![
                ("JACK_BASE_URL", OTHER_URL),
                ("JACK_MODEL", "other-model"),
                ("JACK_API_KEY", "other-key"),
            ],
            [Some(OTHER_URL), Some("other-model"), Some("other-key")],
        ),
    ]
    .into_iter()
    .enumerate()
    {
        let session = restart(&mut setup, ALL, &env, &format!("session-{number}"));
        assert_eq!(jack_got(&setup, &session, 1), values(expected), "{number}");
        assert!(!setup.daemon_log().contains("is not used"), "{number}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn model_settings_a_key_goes_to_no_other_server() {
    const NOT_USED: &str = "the key in model.json is not used";
    let mut setup = setup().await;
    let longer: &str = concat!("http://127.0.0.1:9/kept-Fe0aUiXw3zBq", "/");
    for (number, (kept, url, used)) in [
        (ALL, OTHER_URL, false),
        // When in doubt it is another one.
        (ALL, longer, false),
        // Nobody knows for which server the key was.
        ([None, Some(NAME), Some(KEY)], URL, false),
        (ALL, URL, true),
    ]
    .into_iter()
    .enumerate()
    {
        let env = [("JACK_BASE_URL", url)];
        let session = restart(&mut setup, kept, &env, &format!("session-{number}"));
        let key = used.then_some(KEY);
        let expected = values([Some(url), Some(NAME), key]);
        assert_eq!(jack_got(&setup, &session, 1), expected, "{number}");
        if used {
            assert!(!setup.daemon_log().contains(NOT_USED), "{number}");
        } else {
            eventually("the log says so", || {
                setup.daemon_log().contains(NOT_USED).then_some(())
            });
        }
        assert_not_shown("the log", &setup.daemon_log());
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn model_settings_a_key_from_the_environment_needs_its_address() {
    const NOT_USED: &str = "JACK_API_KEY in the environment of this daemon is not used";
    const OWN: &str = "own-key-Vb2kLcHs6nRt";
    let mut setup = setup().await;
    let without_key = [Some(URL), Some(NAME), None];
    for (number, (kept, url, expected)) in [
        // Only the file has an address, so only its key can be meant for that server.
        (ALL, None, Some(KEY)),
        (without_key, None, None),
        (ALL, Some(""), Some(KEY)),
        // The same address in both places.
        (ALL, Some(URL), Some(OWN)),
        (without_key, Some(URL), Some(OWN)),
        (ALL, Some(OTHER_URL), Some(OWN)),
    ]
    .into_iter()
    .enumerate()
    {
        let _ = std::fs::remove_file(setup.root.join("bin/got"));
        let mut env = vec![("JACK_API_KEY", OWN)];
        env.extend(url.map(|url| ("JACK_BASE_URL", url)));
        let session = restart(&mut setup, kept, &env, &format!("session-{number}"));
        assert_eq!(
            jack_got(&setup, &session, 1)[2],
            json!(expected),
            "{number}"
        );
        if expected == Some(OWN) {
            assert!(!setup.daemon_log().contains(NOT_USED), "{number}");
        } else {
            // No Jack got it, also not those that are only asked something before a start.
            let got = std::fs::read_to_string(setup.root.join("bin/got")).unwrap();
            assert!(
                got.contains("--dump-hooks") && !got.contains(OWN),
                "{number}"
            );
            eventually("the log says so", || {
                setup.daemon_log().contains(NOT_USED).then_some(())
            });
        }
        assert!(!setup.daemon_log().contains("Vb2kLcHs"), "{number}");
        assert_not_shown("the log", &setup.daemon_log());
    }
}

/// Everything that can be told about a file without following it, and its content.
fn snapshot(file: &Path) -> (String, Vec<u8>) {
    let about = std::fs::symlink_metadata(file).unwrap();
    let times = (
        about.mtime(),
        about.mtime_nsec(),
        about.ctime(),
        about.ctime_nsec(),
    );
    let about = format!("{} {:o} {times:?}", about.ino(), about.mode());
    (about, std::fs::read(file).unwrap())
}

#[tokio::test(flavor = "multi_thread")]
async fn model_settings_a_damaged_file_stops_only_new_sessions() {
    let mut setup = setup().await;
    let file = setup.root.join("state/model.json");
    let elsewhere = setup.root.join("elsewhere");
    let session = restart(&mut setup, ALL, &[], "login-fix");
    jack_got(&setup, &session, 1);
    assert_eq!(setup.ask(&["stop", &session])["result"], "stopped");
    let whole = std::fs::read(&file).unwrap();

    for (number, what) in ["damaged", "a link", "wider rights"]
        .into_iter()
        .enumerate()
    {
        setup.kill_daemon();
        setup.model.clear();
        let _ = std::fs::remove_file(&file);
        match what {
            "damaged" => std::fs::write(&file, &whole[..whole.len() - 3]).unwrap(),
            "a link" => {
                std::fs::write(&elsewhere, &whole).unwrap();
                chmod(&elsewhere, 0o600);
                symlink(&elsewhere, &file).unwrap();
            }
            _ => std::fs::write(&file, &whole).unwrap(),
        }
        if what != "a link" {
            chmod(&file, if what == "damaged" { 0o600 } else { 0o644 });
        }
        let before = snapshot(&file);

        // It starts and answers, and the old session is still there.
        setup.start_daemon();
        eventually("the log names the file", || {
            let log = setup.daemon_log();
            let named = log.contains(&format!("{} is ", file.display()));
            (named && log.contains("no session can start or be resumed")).then_some(())
        });
        let sessions = setup.ask(&["sessions"]).to_string();
        assert!(sessions.contains(&session), "{what}: {sessions}");
        let mut chat = setup.chat(&session);
        chat.until(1, "the old messages", |m| {
            m["msg"]["type"] == "pilot_session_started"
        });
        chat.kill();

        let _ = std::fs::remove_file(setup.root.join("bin/got"));
        for args in [&["start", "shop-api"][..], &["resume", &session]] {
            let mut client = setup.client(&[&["--json"], args].concat());
            assert_ne!(client.end(), 0, "{what}: {args:?}");
            // After `busy` a client would try again by itself.
            let refused = json!({ "client": "error", "code": "not_running", "message": UNUSABLE });
            assert_eq!(client.messages(), [refused], "{what}: {args:?}");
            let said = text(&client.said) + &text(&client.errors);
            assert_not_shown("the answer", &said);
            assert!(
                !said.contains(setup.root.to_str().unwrap()),
                "{what}: {said}"
            );
            assert!(!said.contains("model.json"), "{what}: {said}");
        }
        assert!(
            !setup.root.join("bin/got").exists(),
            "{what}: Jack was started"
        );
        // Both were refused because of the file, and the resume before it was recorded.
        let log = setup.daemon_log();
        assert_eq!(
            log.matches("model.json can't be used").count(),
            2,
            "{what}: {log}"
        );
        assert_not_shown("the log", &log);
        let audit = std::fs::read_to_string(setup.root.join("state/audit.log")).unwrap();
        assert!(audit.contains(r#""action":"started""#), "{audit}");
        assert!(!audit.contains(r#""action":"resumed""#), "{what}: {audit}");
        let doctor = setup.daemon_command("doctor", &[]).output().unwrap();
        let doctor = String::from_utf8([doctor.stdout, doctor.stderr].concat()).unwrap();
        let why = match what {
            "damaged" => "model.json is damaged, so the daemon uses nothing of it",
            _ => "model.json is not a file of yours that only you can use, so the daemon uses nothing",
        };
        assert!(doctor.contains(why), "{what}: {doctor}");
        assert_not_shown("doctor", &doctor);

        // With what Jack needs in the environment, the file isn't needed. Nothing of it is used, also not the
        // key for the same address.
        setup.model = vec![("JACK_BASE_URL", URL), ("JACK_MODEL", "other-model")];
        setup.start_daemon();
        let new = setup.start_session(&format!("session-{number}"));
        let expected = values([Some(URL), Some("other-model"), None]);
        assert_eq!(jack_got(&setup, &new, 1), expected, "{what}");
        let log = setup.daemon_log();
        assert!(
            log.contains("the model settings can't be used, and sessions get only"),
            "{log}"
        );
        assert_eq!(setup.ask(&["stop", &new])["result"], "stopped");
        assert!(snapshot(&file) == before, "{what}: the file changed");
    }
}

/// A state folder that no `tmutil` is started for, in which `run` would take no port.
fn state_folder() -> (tempfile::TempDir, PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().canonicalize().unwrap().join("state");
    std::fs::create_dir(&dir).unwrap();
    chmod(&dir, 0o700);
    let mut mark = Command::new("/usr/bin/xattr");
    mark.args(["-w", NO_BACKUP_MARK.to_str().unwrap(), "test"]);
    assert!(mark.arg(&dir).status().unwrap().success());
    let config = r#"{"version":1,"listen":{"interfaces":["absent0"],"addresses":[]}}"#;
    std::fs::write(dir.join("config.json"), config).unwrap();
    chmod(&dir.join("config.json"), 0o600);
    (tmp, dir)
}

/// The names of half-written files.
fn halves(dir: &Path) -> Vec<String> {
    let names = std::fs::read_dir(dir).unwrap();
    let names = names.map(|entry| entry.unwrap().file_name().into_string().unwrap());
    names.filter(|name| name.starts_with("model.tmp")).collect()
}

#[test]
fn model_settings_the_file_is_private() {
    const THIS: &str = "model_settings_the_file_is_private";
    if let Some(dir) = std::env::var_os(CHILD_DIR) {
        return save_with_no_room(Path::new(&dir));
    }
    let (_tmp, dir) = state_folder();
    let file = dir.join("model.json");
    assert!(model::load(&dir).unwrap().is_none());
    keep(&dir, ALL);
    assert_eq!(mode(&file), 0o600);
    assert!(model::load(&dir).unwrap().is_some());
    let stored: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    let expected = json!({ "version": 1, "base_url": URL, "model": NAME, "api_key": KEY });
    assert!(stored == expected, "the file has something else");
    // An older one with wider rights doesn't pass them on, and what is empty is left out.
    chmod(&file, 0o644);
    keep(&dir, [Some(URL), Some(" "), None]);
    assert_eq!(mode(&file), 0o600);
    let stored: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert!(stored == json!({ "version": 1, "base_url": URL }));

    // Killed by the system in the middle of the write.
    let before = std::fs::read(&file).unwrap();
    let write = |lives: bool| {
        let mut command = Command::new(std::env::current_exe().unwrap());
        command.args(["--exact", THIS, "--nocapture", "--test-threads=1"]);
        command.env_clear().env(CHILD_DIR, &dir);
        if lives {
            command.env(CHILD_LIVES, "1");
        }
        // The system sends the signal to the process, and any thread can take it. Then the one that writes
        // goes on for a moment, sees an error and cleans up. So the threads all begin without it, and the
        // one that writes lets it in.
        // SAFETY: the closure makes only a system call that is allowed between fork and exec.
        unsafe { command.pre_exec(|| too_large(libc::SIG_BLOCK)) };
        command.output().unwrap()
    };
    let out = write(false);
    assert_eq!(out.status.signal(), Some(libc::SIGXFSZ), "{}", out.status);
    let left = halves(&dir);
    assert_eq!(left.len(), 1, "it was not in the middle of the write");
    let left = dir.join(&left[0]);
    assert_eq!(std::fs::metadata(&left).unwrap().len(), ROOM);
    assert_eq!(mode(&left), 0o600);
    assert!(std::fs::read(&file).unwrap() == before);
    assert!(model::load(&dir).unwrap().is_some());
    // The next daemon removes the half one, but not one that somebody may be writing right now.
    let mut writer = Command::new("/bin/sleep").arg("600").spawn().unwrap();
    let written = format!("model.tmp{}", writer.id());
    std::fs::write(dir.join(&written), "half").unwrap();
    drop(State::open(&dir).unwrap());
    assert_eq!(halves(&dir), [written]);
    writer.kill().unwrap();
    writer.wait().unwrap();
    drop(State::open(&dir).unwrap());
    assert!(halves(&dir).is_empty());
    assert!(std::fs::read(&file).unwrap() == before);

    // A full disk: the save fails, says so and leaves no part of the key.
    let out = write(true);
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{said}");
    assert!(said.contains(&format!("refused: cannot save {}", file.display())));
    assert_not_shown("the error", &said);
    assert!(halves(&dir).is_empty());
    assert!(std::fs::read(&file).unwrap() == before);

    // Nothing stays when it is removed, also not what a killed wizard left.
    std::fs::write(dir.join("model.tmp99999999"), "half").unwrap();
    for _ in 0..2 {
        model::remove(&dir).unwrap();
        assert!(!file.exists() && halves(&dir).is_empty());
    }
    let absent = dir.join("absent");
    model::remove(&absent).unwrap();
    assert!(!absent.exists());
}

/// In bytes. Less than any file with settings has.
const ROOM: u64 = 20;

/// Keeps the signal for a file that gets too large from this thread, or lets it in.
fn too_large(how: i32) -> std::io::Result<()> {
    // SAFETY: the set is only used after it was filled, and the calls take nothing else.
    let done = unsafe {
        let mut set = std::mem::zeroed();
        libc::sigemptyset(&mut set);
        libc::sigaddset(&mut set, libc::SIGXFSZ);
        libc::pthread_sigmask(how, &set, std::ptr::null_mut())
    };
    match done {
        0 => Ok(()),
        error => Err(std::io::Error::from_raw_os_error(error)),
    }
}

/// The second process: saves other settings, and may only write the first bytes of a file.
fn save_with_no_room(dir: &Path) {
    let room = libc::rlimit {
        rlim_cur: ROOM,
        rlim_max: ROOM,
    };
    let lives = std::env::var_os(CHILD_LIVES).is_some();
    // SAFETY: the struct is valid during the call, and the other call only takes numbers.
    unsafe {
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &room), 0);
        // Then the write fails, and the process goes on.
        let action = if lives { libc::SIG_IGN } else { libc::SIG_DFL };
        libc::signal(libc::SIGXFSZ, action);
    }
    too_large(libc::SIG_UNBLOCK).unwrap();
    let [url, model, key] = ALL.map(|value| value.map(String::from));
    let saved = model::save(dir, &Model::new(url, model, key).unwrap());
    println!("refused: {:#}", saved.unwrap_err());
}

/// The first line that `run` says in this folder, where it starts all the same.
fn run_says(dir: &Path) -> String {
    let mut command = Command::new(DAEMON);
    command.args(["run", "--state"]).arg(dir).env_clear();
    command.env("HOME", dir).env("PATH", "/usr/bin:/bin");
    let mut daemon = Client::start(command);
    until(&daemon.said, "no address to listen on yet");
    daemon.kill();
    let errors = text(&daemon.errors);
    errors.lines().next().unwrap_or_default().into()
}

#[test]
fn model_settings_a_link_or_an_open_file_is_refused() {
    let (tmp, dir) = state_folder();
    let file = dir.join("model.json");
    let elsewhere = tmp.path().join("elsewhere");
    let refused = |reason: &str| {
        let error = refusal(&dir);
        assert!(error.contains(&format!("{} ", file.display())), "{error}");
        assert!(error.contains(reason), "{error}");
        assert_not_shown("the error", &error);
        // The daemon starts, says the same and uses nothing of it.
        let said = run_says(&dir);
        assert!(
            said.starts_with("error: the model settings can't be used"),
            "{said}"
        );
        assert!(said.ends_with(&error), "{said}");
    };

    keep(&dir, ALL);
    for bits in [0o640, 0o604, 0o620] {
        chmod(&file, bits);
        refused("open to others");
        assert_eq!(mode(&file), bits, "it was repaired");
    }
    chmod(&file, 0o600);
    let access = |change: &str| {
        let mut chmod = Command::new("/bin/chmod");
        chmod.args([change, "everyone allow read"]).arg(&file);
        assert!(chmod.status().unwrap().success());
    };
    access("+a");
    refused("access list");
    access("-a");
    std::fs::hard_link(&file, &elsewhere).unwrap();
    refused("hard links");
    std::fs::remove_file(&file).unwrap();

    symlink(&elsewhere, &file).unwrap();
    refused("is a symlink");
    // A save puts a file in the place of the link, and doesn't follow it.
    let before = std::fs::read(&elsewhere).unwrap();
    keep(&dir, [Some(OTHER_URL), None, None]);
    assert!(std::fs::symlink_metadata(&file).unwrap().is_file());
    assert!(std::fs::read(&elsewhere).unwrap() == before);
    // Neither does a removal.
    std::fs::remove_file(&file).unwrap();
    symlink(&elsewhere, &file).unwrap();
    model::remove(&dir).unwrap();
    assert!(std::fs::symlink_metadata(&file).is_err());
    assert!(std::fs::read(&elsewhere).unwrap() == before);

    std::fs::create_dir(&file).unwrap();
    chmod(&file, 0o700);
    refused("not a regular file");
    std::fs::remove_dir(&file).unwrap();
    let pipe = Command::new("/usr/bin/mkfifo").arg(&file).status();
    assert!(pipe.unwrap().success());
    chmod(&file, 0o600);
    refused("not a regular file");
    std::fs::remove_file(&file).unwrap();

    // The same goes for the folder, in every direction.
    keep(&dir, ALL);
    let link = tmp.path().join("link");
    symlink(&dir, &link).unwrap();
    let all = |dir: &Path, reason: &str| {
        let saved = model::save(dir, &Model::default());
        for done in [model::load(dir).map(drop), saved, model::remove(dir)] {
            let error = format!("{:#}", done.unwrap_err());
            assert!(error.contains(reason), "{error}");
        }
    };
    all(&link.join(""), "is a symlink");
    chmod(&dir, 0o750);
    all(&dir, "open to others");
    chmod(&dir, 0o700);
    assert!(model::load(&dir).unwrap().is_some());
}

/// Every file in the folder and below it.
fn files(dir: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let (path, kind) = entry.map(|e| (e.path(), e.file_type().unwrap())).unwrap();
        if kind.is_dir() {
            all.extend(files(&path));
        } else if kind.is_file() {
            all.push(path);
        }
    }
    all
}

#[tokio::test(flavor = "multi_thread")]
async fn model_settings_are_never_shown() {
    // Errors for a damaged file, with values of two lengths: the error must not tell them apart.
    let (_tmp, dir) = state_folder();
    let file = dir.join("model.json");
    let long = format!("{KEY}{KEY}");
    for (pattern, reason) in [
        (r#"{"version": 1, "api_key": "VALUE""#, "is damaged"),
        (r#"{"version": 1, "api_key": "VALUE"} x"#, "is damaged"),
        (r#"{"version": 1, "VALUE": "x"}"#, "is damaged"),
        (r#"{"version": 1, "api_key": ["VALUE"]}"#, "is damaged"),
        (r#"{"api_key": "VALUE"}"#, "is damaged"),
        (r#"{"version": "VALUE"}"#, "is damaged"),
        (r#"{"version": 2, "api_key": "VALUE"}"#, "format version"),
        (r#"{"version": 1, "api_key": "VALUE\n"}"#, "JACK_API_KEY"),
        ("VALUE", "is damaged"),
    ] {
        let error = |value: &str| {
            std::fs::write(&file, pattern.replace("VALUE", value)).unwrap();
            chmod(&file, 0o600);
            refusal(&dir)
        };
        let shown = error(&long);
        assert_eq!(shown, error(KEY));
        assert!(shown.starts_with(file.to_str().unwrap()), "{shown}");
        assert!(shown.contains(reason), "{shown}");
        assert_not_shown("an error", &shown);
        let said = run_says(&dir);
        assert!(said.ends_with(&shown), "{said}");
        assert_not_shown("the daemon's log", &said);
    }

    // A daemon that uses them, and one that leaves the key out.
    let mut setup = setup().await;
    let state = setup.root.join("state");
    for (number, env) in [vec![], vec![("JACK_BASE_URL", OTHER_URL)]]
        .iter()
        .enumerate()
    {
        let session = restart(&mut setup, ALL, env, &format!("session-{number}"));
        assert_eq!(jack_got(&setup, &session, 1)[1], json!(NAME));
        // What a phone gets.
        let mut chat = setup.chat(&session);
        chat.until(1, "ready", |m| m["type"] == "ready");
        chat.close_input();
        chat.kill();
        let client = text(&chat.said) + &text(&chat.errors);
        assert!(!client.is_empty());
        assert_not_shown("what the client got", &client);
        assert_not_shown("the daemon's log", &setup.daemon_log());
        for format in [&["--json"][..], &[]] {
            let mut doctor = Client::start(setup.daemon_command("doctor", format));
            assert_eq!(doctor.end(), 0);
            let said = text(&doctor.said) + &text(&doctor.errors);
            assert!(
                said.contains("There is a file with model settings"),
                "{said}"
            );
            assert_not_shown("doctor", &said);
        }
    }
    // Everything else that the daemon has written, the audit log among it.
    let all = files(&state);
    assert!(all.contains(&state.join("audit.log")));
    assert!(all
        .iter()
        .any(|file| file.starts_with(state.join("sessions"))));
    for file in all.iter().filter(|file| **file != state.join("model.json")) {
        let bytes = std::fs::read(file).unwrap_or_default();
        assert_not_shown(
            &file.display().to_string(),
            &String::from_utf8_lossy(&bytes),
        );
    }
}
