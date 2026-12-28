//! The step of `jack-pilot setup` that installs the daemon, on a pretend Mac: `launchctl` is a script, and a
//! thread of the test runs what it is told to run. The daemon is a stand-in that names addresses and listens
//! on none. `tests/launchd.rs` has the tests with the real launchd and the real daemon.

mod common;

use std::cell::Cell;
use std::ffi::OsString;
use std::os::unix::ffi::OsStringExt;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::rc::Rc;

use common::eventually;
use common::service::*;
use jack_pilot::service::launchd::Status;
use jack_pilot::setup::{ProjectFolders, Service, Step};
use jack_pilot::state::NO_BACKUP_MARK;
use serde_json::{json, Value};

/// Nothing ever connects to it. The random ends are what is looked for.
const URL: &str = "http://127.0.0.1:9/kept-Wq7uZkXb2nLs";
const NAME: &str = "test-model-Hj4vRtCy9pMe";
const KEY: &str = "not-a-real-key-Gd6xNfBw3kTa";
const OTHER: &str = "other-model-Ue8sPzVo5cQi";
const ALL: [(&str, &str); 3] = [
    ("JACK_BASE_URL", URL),
    ("JACK_MODEL", NAME),
    ("JACK_API_KEY", KEY),
];
/// Not kept, and not shown either.
const PROVIDER: &str = "some-provider-Lm2gYrDq7hFx";
const WITH_PROVIDER: [(&str, &str); 4] = [ALL[0], ALL[1], ALL[2], ("JACK_PROVIDER", PROVIDER)];

/// Parts of the questions.
const KEEP: &str = "Keep the model settings";
const REPLACE: &str = "Replace them with those";
const ANEW: &str = "Write that file anew";
const DO_IT: &str = "Do this now?";
const DELETE: &str = "Delete the model settings";
const ENDED: &str = "Press Enter when it has ended:";
const YES: &[(&str, &str)] = &[(KEEP, "y"), (REPLACE, "y"), (ANEW, "y"), (DO_IT, "y")];

/// In the environment of a second process: the folder of the pretend Mac.
const ROOT: &str = "JACK_PILOT_SERVICE_TEST_ROOT";

fn with_settings() -> Mac {
    let mut mac = Mac::new();
    mac.set_env(&WITH_PROVIDER);
    mac
}

fn read(path: &Path) -> String {
    let bytes = std::fs::read(path).unwrap_or_default();
    String::from_utf8_lossy(&bytes).into_owned()
}

fn kept(mac: &Mac) -> Value {
    serde_json::from_str(&read(&mac.settings())).unwrap()
}

fn mode_of(path: &Path) -> u32 {
    path.metadata().unwrap().permissions().mode() & 0o777
}

/// Each 8 characters of the random end of a value.
fn assert_not_in(what: &str, text: &str) {
    for value in [URL, NAME, KEY, OTHER, PROVIDER] {
        let own = value.rsplit('-').next().unwrap();
        assert_eq!(own.len(), 12);
        for at in 0..=4 {
            let part = &own[at..at + 8];
            assert!(!text.contains(part), "a part of a value is in {what}");
        }
    }
}

/// Every file below `folder`, without following links.
fn files(folder: &Path) -> Vec<PathBuf> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(folder).unwrap() {
        let entry = entry.unwrap();
        // One that is just being written can be gone.
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => all.extend(files(&entry.path())),
            Ok(kind) if kind.is_file() => all.push(entry.path()),
            _ => {}
        }
    }
    all
}

/// No value anywhere but in these files: not in what was said or asked, nor in a file of the pretend Mac.
/// Among those are the record, the plist, the logs, and the arguments and the environment of each program
/// that the wizard started. The test that stops at every point looks for them too.
fn assert_no_value(what: &str, mac: &Mac, but_in: &[&Path]) {
    assert_not_in(&format!("{what}: what was said"), &mac.events().join("\n"));
    // Where the stand-in for the daemon notes what it has read.
    let starts = mac.root.join("starts");
    for path in files(&mac.root) {
        if path != starts && !but_in.contains(&path.as_path()) {
            assert_not_in(&format!("{what}: {}", path.display()), &read(&path));
        }
    }
}

/// An agent that was there before, with a key in it, as somebody could have made it by hand.
fn other_agent(mac: &Mac) -> String {
    let state = mac.root.join("older/state");
    std::fs::create_dir_all(&state).unwrap();
    private_state(&state);
    std::fs::write(mac.root.join("older/listening"), "[]").unwrap();
    other_agent_on(mac, state)
}

fn other_agent_on(mac: &Mac, state: PathBuf) -> String {
    let program = mac.root.join("older-jack-pilot");
    common::service::program(&program, Some(STAND_IN));
    let mut agent = mac.agent();
    agent.program = program;
    agent.state = state;
    agent.path = mac.root.join("tools").into();
    agent.extra_env = vec![("JACK_API_KEY".into(), KEY.into())];
    agent.install().unwrap();
    read(&mac.plist())
}

#[test]
fn setup_service_takes_the_model_settings_only_after_a_yes() {
    let mut mac = with_settings();
    // A no, also to both questions, and then nothing is changed.
    mac.answers(&[(KEEP, "n"), (DO_IT, "n")]);
    assert_eq!(mac.go(false), Ended::Well);
    mac.says(&[
        "Set here: JACK_BASE_URL, JACK_MODEL, JACK_API_KEY",
        "a file that only this user can read",
        "a command in Bash that you approve can still read it, and with it the key",
        "one that starts at login can't start a session",
    ]);
    assert!(!mac.settings().exists() && !mac.copy().exists() && !mac.plist().exists());
    // Anything but `y` is a no.
    mac.answers(&[(KEEP, "yes"), (DO_IT, "y")]);
    assert_eq!(mac.go(false), Ended::Well);
    assert!(!mac.settings().exists());
    assert_eq!(mac.starts(), ["nothing"]);

    mac.answers(YES);
    assert_eq!(mac.go(false), Ended::Well);
    let all = json!({ "version": 1, "base_url": URL, "model": NAME, "api_key": KEY });
    assert_eq!(kept(&mac), all);
    assert_eq!(mode_of(&mac.settings()), 0o600);
    // It reads them only at its start.
    assert_eq!(mac.starts(), ["nothing", NAME]);
    mac.assert_answers();

    // The same ones: nothing is asked.
    mac.answers(&[]);
    assert_eq!(mac.go(false), Ended::Well);
    mac.says(&["Already right: launchd runs the daemon"]);

    // Without a key, and only a part of them.
    for (env, says) in [
        (
            &[("JACK_BASE_URL", URL), ("JACK_API_KEY", KEY)][..],
            "only a part of the model settings: JACK_BASE_URL and JACK_API_KEY, but not JACK_MODEL",
        ),
        (&[], "launchd runs the daemon"),
    ] {
        mac.set_env(env);
        assert_eq!(mac.go(false), Ended::Well);
        mac.says(&[says]);
        assert_eq!(kept(&mac), all);
    }

    // Others.
    let others = [("JACK_BASE_URL", URL), ("JACK_MODEL", OTHER)];
    mac.set_env(&others);
    mac.answers(&[(REPLACE, "n")]);
    assert_eq!(mac.go(false), Ended::Well);
    mac.says(&["other model settings", "JACK_API_KEY is not set here"]);
    assert_eq!(kept(&mac), all);
    // The setup can't know whose they are, and does not claim to.
    mac.answers(&[(REPLACE, "y"), ("all the same?", "y"), (DO_IT, "y")]);
    assert_eq!(mac.go(false), Ended::Well);
    mac.says(&["whether that was the setup is not known"]);
    let fewer = json!({ "version": 1, "base_url": URL, "model": OTHER });
    assert_eq!(kept(&mac), fewer);
    assert_eq!(mac.starts(), ["nothing", NAME, OTHER]);
    mac.assert_answers();
}

#[test]
fn setup_service_asks_before_it_writes_a_damaged_file_anew() {
    let mut mac = Mac::installed();
    for damaged in ["{\"version\": 1, \"model\": \"", "{\"version\": 2}"] {
        std::fs::write(mac.settings(), damaged).unwrap();
        mode(&mac.settings(), 0o600);
        // Without anything to write into it.
        mac.set_env(&[]);
        mac.answers(&[]);
        assert_eq!(mac.go(false), Ended::Well);
        mac.says(&[
            "model.json",
            "To change that, set JACK_BASE_URL and JACK_MODEL",
        ]);

        mac.set_env(&ALL);
        mac.answers(&[(ANEW, "n")]);
        assert_eq!(mac.go(false), Ended::Well);
        mac.says(&["The file stays as it is", "refuses to start a session"]);
        assert_eq!(read(&mac.settings()), damaged);

        mac.answers(&[(ANEW, "y"), ("all the same?", "y"), (DO_IT, "y")]);
        assert_eq!(mac.go(false), Ended::Well);
        assert_eq!(kept(&mac)["model"], NAME);
        mac.assert_answers();
    }
}

#[test]
fn setup_service_keeps_no_value_that_it_cannot_write() {
    let mut mac = Mac::new();
    let with_bytes = [KEY.as_bytes(), b"\xff"].concat();
    for bad in [format!("{KEY}\n").into(), OsString::from_vec(with_bytes)] {
        mac.set_env(&ALL);
        mac.env[2].1 = bad;
        mac.answers(&[(DO_IT, "n")]);
        assert_eq!(mac.go(false), Ended::Well);
        mac.says(&["can't be kept", "JACK_API_KEY"]);
        assert_no_value("a bad value", &mac, &[]);
    }
}

#[test]
fn setup_service_shows_no_value_of_a_model_setting() {
    let settings = |mac: &Mac| mac.settings();

    // All goes well, and is undone.
    let mac = with_settings();
    mac.answers(YES);
    assert_eq!(mac.go(false), Ended::Well);
    assert_no_value("all well", &mac, &[&settings(&mac)]);
    assert!(read(&mac.folders.state.join("setup.json")).contains("not_kept"));
    let tools = read(&mac.root.join("tools/env"));
    assert!(tools.contains("bootstrap") && tools.contains("-extract"));
    mac.answers(&[(DELETE, "y")]);
    assert_eq!(mac.go(true), Ended::Well);
    assert_no_value("undone", &mac, &[]);

    // The settings can't be saved: the folder gets no mark, or nothing can be written.
    let mac = with_settings();
    mac.answers(YES);
    unmark(&mac.folders.state);
    program(&mac.tmutil, Some(ENDS));
    let error = mac.go(false).error();
    assert!(
        error.contains("the model settings are not saved"),
        "{error}"
    );
    assert_not_in("the error", &error);
    assert_no_value("no mark", &mac, &[]);

    let mac = with_settings();
    mac.answers(YES);
    let state = mac.folders.state.clone();
    let closed = state.clone();
    mac.world.borrow_mut().meanwhile = Some((
        "before the model settings are saved".into(),
        Box::new(move || mode(&closed, 0o500)),
    ));
    let error = mac.go(false).error();
    mode(&state, 0o700);
    assert!(error.contains("cannot save"), "{error}");
    assert_not_in("the error", &error);
    assert_no_value("closed", &mac, &[]);

    // The disk is full. In a process of its own, because the limit is for all files of a process.
    let mac = with_settings();
    let out = second_process("with_a_full_disk", &mac.root);
    let said = String::from_utf8_lossy(&out.stdout) + String::from_utf8_lossy(&out.stderr);
    assert!(said.contains("the disk was full"), "{said}");
    assert_not_in("the full disk", &said);
    assert_no_value("the full disk", &mac, &[]);

    // The agent can't be installed.
    let mac = with_settings();
    mac.answers(YES);
    mac.arrange(&[("bootstrap-1", "echo 'no: first' >&2; exit 5")]);
    let error = mac.go(false).error();
    assert!(error.contains("no: first"), "{error}");
    assert_not_in("the error", &error);
    assert_no_value("no agent", &mac, &[&settings(&mac)]);

    // An old agent with a key in it: only the copy of its plist has that.
    let mac = with_settings();
    other_agent(&mac);
    mac.answers(YES);
    assert_eq!(mac.go(false), Ended::Well);
    let old = mac.folders.state.join("setup-agent-1.plist");
    assert!(read(&old).contains(KEY));
    assert_eq!(mode_of(&old), 0o600);
    assert_no_value("an old agent", &mac, &[&settings(&mac), &old]);
}

/// Takes away the mark that [`private_state`] made.
fn unmark(dir: &Path) {
    let mut command = Command::new("/usr/bin/xattr");
    command.args(["-d", NO_BACKUP_MARK.to_str().unwrap()]);
    assert!(command.arg(dir).status().unwrap().success());
}

/// Runs an ignored test in another process, for the pretend Mac in `root`.
fn second_process(test: &str, root: &Path) -> std::process::Output {
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", test, "--ignored", "--nocapture"]);
    child.env(ROOT, root).stdin(Stdio::null());
    child.output().unwrap()
}

#[test]
#[ignore = "runs in a process of its own, started by the test above"]
fn with_a_full_disk() {
    let Some(root) = std::env::var_os(ROOT) else {
        return;
    };
    // SAFETY: it only takes numbers. Without this, a write beyond the limit would end the process.
    unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) };
    let mut mac = Mac::at(Path::new(&root));
    mac.set_env(&WITH_PROVIDER);
    mac.answers(YES);
    mac.world.borrow_mut().meanwhile = Some((
        "before the model settings are saved".into(),
        Box::new(|| {
            let limit = libc::rlimit {
                rlim_cur: 90,
                rlim_max: libc::RLIM_INFINITY,
            };
            // SAFETY: the place is valid during the call.
            assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &limit) }, 0);
        }),
    ));
    let error = mac.go(false).error();
    assert!(error.contains("cannot save"), "{error}");
    assert!(!mac.settings().exists());
    println!("the disk was full: {error}\n{}", mac.said());
}

#[test]
fn setup_service_takes_the_model_settings_out_of_its_own_environment() {
    // In a process of its own, because the environment is of all threads of a process.
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", "with_settings_in_the_terminal", "--ignored"]);
    child
        .arg("--nocapture")
        .env(ROOT, "yes")
        .envs(WITH_PROVIDER);
    let out = child.output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success(), "{said}");
    assert!(said.contains("a program got nothing"), "{said}");
}

#[test]
#[ignore = "runs in a process of its own, started by the test above"]
fn with_settings_in_the_terminal() {
    if std::env::var_os(ROOT).is_none() {
        return;
    }
    let env = || {
        let out = Command::new("/usr/bin/env").output().unwrap();
        String::from_utf8(out.stdout).unwrap()
    };
    assert!(env().contains(KEY) && env().contains(PROVIDER));
    let _step = Service::from_terminal();
    for (name, value) in WITH_PROVIDER {
        assert!(!env().contains(name) && !env().contains(value), "{name}");
    }
    println!("a program got nothing");
}

#[test]
fn setup_service_names_an_address_that_does_not_answer() {
    let mac = Mac::new();
    mac.answers(YES);
    mac.listens_on(&["10.77.0.10:7433", "192.168.7.20:7433"]);
    mac.world.borrow_mut().silent = vec!["10.77.0.10:7433".parse().unwrap()];
    let error = mac.go(false).error();
    assert!(
        error.contains("nobody answers on 10.77.0.10:7433"),
        "{error}"
    );
    assert!(!error.contains("192.168.7.20"), "{error}");
    assert!(error.contains("firewall"), "{error}");
    // The next run finds it again, although there is nothing to change.
    assert_eq!(mac.go(false), Ended::Well);
    mac.says(&["Skipped: The daemon is installed, but nobody answers on 10.77.0.10:7433"]);
    mac.world.borrow_mut().silent.clear();
    assert_eq!(mac.go(false), Ended::Well);
    mac.says(&["The daemon answers on 10.77.0.10:7433, 192.168.7.20:7433."]);
    let connected = |addr: &str| mac.events().contains(&format!("connect {addr}"));
    assert!(connected("10.77.0.10:7433") && connected("192.168.7.20:7433"));

    // Those that config.json names: one that isn't there yet is no error, one that is left out is.
    let config =
        json!({ "version": 1, "listen": { "interfaces": [], "addresses": ["10.77.0.10"] } });
    let path = mac.folders.state.join("config.json");
    std::fs::write(&path, config.to_string()).unwrap();
    mode(&path, 0o600);
    mac.listens_on(&[]);
    let present = std::mem::take(&mut mac.world.borrow_mut().present);
    assert_eq!(mac.go(false), Ended::Well);
    mac.says(&["This Mac does not have 10.77.0.10 now", "begins by itself"]);
    assert!(!mac.said().contains("but"), "{}", mac.said());
    mac.world.borrow_mut().present = present;
    assert_eq!(mac.go(false), Ended::Well);
    mac.says(&["but it does not listen on 10.77.0.10, although this Mac has that address"]);
}

#[test]
fn setup_service_undo_removes_the_agent_and_the_settings() {
    let mac = with_settings();
    mac.answers(YES);
    assert_eq!(mac.go(false), Ended::Well);
    mac.assert_answers();
    assert_eq!(mode_of(&mac.copy()), 0o700);
    assert!(mac.settings().exists() && mac.plist().exists());
    let devices = read(&mac.folders.state.join("devices.json"));
    // What a stop in the middle can leave.
    for name in ["bin/jack-pilot.tmp4242", "bin/jack-pilot.old"] {
        std::fs::write(mac.folders.state.join(name), "half").unwrap();
    }

    // A no keeps the settings, and they can be asked about again.
    mac.answers(&[(DELETE, "n")]);
    assert_eq!(mac.go(true), Ended::Well);
    assert!(mac.settings().exists());
    assert_eq!(mac.agent().status().unwrap(), Status::NotInstalled);
    assert!(!mac.plist().exists());
    assert!(!mac.folders.state.join("bin").exists());
    let folder = format!("rm -r {}", mac.folders.state.display());
    mac.says(&["The paired devices, the key", "logs", &folder]);

    mac.answers(&[(DELETE, "y")]);
    assert_eq!(mac.go(true), Ended::Well);
    let left = mac.state_files();
    let gone = ["bin", "model.json", "setup.json"];
    assert!(
        gone.iter().all(|g| !left.contains(&g.to_string())),
        "{left:?}"
    );
    assert!(
        !left.iter().any(|name| name.starts_with("setup-agent")),
        "{left:?}"
    );
    assert_eq!(read(&mac.folders.state.join("devices.json")), devices);

    mac.answers(&[]);
    assert_eq!(mac.go(true), Ended::Well);
    mac.says(&["There is nothing to undo"]);
}

#[test]
fn setup_service_puts_an_old_plist_back_after_a_stop() {
    let mac = Mac::new();
    let old = other_agent(&mac);
    // `launchctl` ends the wizard when the new plist is there and nothing is started yet.
    mac.arrange(&[("bootstrap-1", "/bin/kill -9 $PPID; exit 5")]);
    let out = second_process("that_is_killed", &mac.root);
    let said = String::from_utf8_lossy(&out.stdout);
    assert_eq!(out.status.code(), None, "{said}");
    assert_eq!(mac.agent().status().unwrap(), Status::NotLoaded);
    let new = read(&mac.plist());
    assert!(new.contains(mac.copy().to_str().unwrap()), "{new}");
    assert_eq!(read(&mac.folders.state.join("setup-agent-1.plist")), old);
    let record = read(&mac.folders.state.join("setup.json"));
    assert!(record.contains("setup-agent-1.plist"), "{record}");
    // Its text is not in the record.
    assert!(!record.contains(KEY));

    // Either way from there: on to the end, or back.
    mac.arrange(&[]);
    mac.answers(YES);
    assert_eq!(mac.go(false), Ended::Well);
    mac.assert_answers();
    assert_eq!(read(&mac.plist()), new);
    mac.answers(&[]);
    assert_eq!(mac.go(true), Ended::Well);
    assert_eq!(read(&mac.plist()), old);
    assert!(matches!(
        mac.agent().status().unwrap(),
        Status::Running { .. }
    ));
    let left = mac.state_files();
    assert!(
        !left.iter().any(|name| name.starts_with("setup-agent")),
        "{left:?}"
    );
    assert!(!mac.copy().exists());

    // The same stop, and then at once back.
    mac.arrange(&[("bootstrap-1", "/bin/kill -9 $PPID; exit 5")]);
    second_process("that_is_killed", &mac.root);
    assert_eq!(read(&mac.plist()), new);
    mac.arrange(&[]);
    assert_eq!(mac.go(true), Ended::Well);
    assert_eq!(read(&mac.plist()), old);
}

#[test]
#[ignore = "runs in a process of its own, started by the test above"]
fn that_is_killed() {
    let Some(root) = std::env::var_os(ROOT) else {
        return;
    };
    let mac = Mac::at(Path::new(&root));
    mac.answers(YES);
    let ended = mac.go(false);
    panic!("it was not killed: {ended:?}");
}

/// The plist of an agent that somebody made by hand, with these lines between its label and its end.
fn by_hand(mac: &Mac, lines: &str) -> String {
    let label = &mac.folders.label;
    let text = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\"><dict>\n\
         <key>Label</key><string>{label}</string>\n{lines}\n</dict></plist>\n"
    );
    std::fs::write(mac.plist(), &text).unwrap();
    text
}

/// The step for the folders before the one of this file, with a folder that Jack trusts already. So there is
/// something older in the record.
fn with_folders(mac: &Mac) -> Vec<Box<dyn Step>> {
    let shop = mac.root.join("home/shop-api");
    for folder in [&shop, &mac.folders.jack_config] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let list = mac.folders.jack_config.join("trusted-workspaces.json");
    std::fs::write(list, json!([shop]).to_string()).unwrap();
    vec![Box::<ProjectFolders>::default(), mac.step()]
}

/// Without a question that nobody expects, such as the one to end a daemon by hand.
const FOLDERS_TOO: &[(&str, &str)] = &[
    ("Their numbers", "1"),
    ("Full path of a folder", ""),
    ("Change this list", "n"),
    (KEEP, "y"),
    (DO_IT, "y"),
    (DELETE, "y"),
];

fn projects(mac: &Mac) -> usize {
    let config = read(&mac.folders.state.join("config.json"));
    // It is not there before the first change.
    let config: Value = serde_json::from_str(&config).unwrap_or_default();
    config["projects"].as_array().map_or(0, Vec::len)
}

/// Nothing of the setup is left, also not of the steps before.
fn assert_all_undone(mac: &Mac) {
    let left = mac.state_files();
    for name in ["bin", "model.json", "setup.json"] {
        assert!(!left.iter().any(|file| file == name), "{left:?}");
    }
    assert!(!left.iter().any(|n| n.starts_with("setup-agent")));
    assert_eq!(projects(mac), 0);
}

#[test]
fn setup_service_an_agent_that_names_no_state_folder_stops_nothing() {
    let short = |older: &str| {
        let run = format!("<string>{older}</string><string>run</string>");
        format!("<key>ProgramArguments</key><array>{run}</array>")
    };
    let only_program = |older: &str| format!("<key>Program</key><string>{older}</string>");
    let no_plist = |_: &str| "<key>".to_string();
    for lines in [&short as &dyn Fn(&str) -> String, &only_program, &no_plist] {
        for env in [&ALL[..], &[]] {
            let mut mac = Mac::new();
            // The undo starts it again.
            let older = mac.root.join("older-jack-pilot");
            program(&older, Some(ENDS));
            let old = by_hand(&mac, &lines(older.to_str().unwrap()));
            mac.set_env(env);
            mac.answers(FOLDERS_TOO);
            for _ in 0..2 {
                assert_eq!(mac.go_with(false, with_folders(&mac)), Ended::Well);
                mac.assert_answers();
                assert_eq!(mac.settings().exists(), !env.is_empty());
                assert_eq!(projects(&mac), 1);
            }
            assert_eq!(mac.go_with(true, with_folders(&mac)), Ended::Well);
            assert_eq!(read(&mac.plist()), old);
            assert_all_undone(&mac);
        }
    }
}

/// The tests rely on it: an agent by hand could name the real program of whoever runs them.
#[test]
fn setup_service_the_pretend_launchd_starts_nothing_of_this_mac() {
    let start = |lines: &dyn Fn(&Mac) -> String| {
        let mac = Mac::new();
        by_hand(&mac, &lines(&mac));
        mac.agent().start().unwrap();
        mac
    };
    let agent = |program: &Path, home: &str| {
        let program = program.display();
        format!("<key>ProgramArguments</key><array><string>{program}</string></array>{home}")
    };
    // The end of the pretend launchd fails the test, also if it had not come to the start yet.
    let refused = |lines: &dyn Fn(&Mac) -> String| {
        let started = std::panic::AssertUnwindSafe(|| drop(start(lines)));
        let why = std::panic::catch_unwind(started).unwrap_err();
        why.downcast::<String>().unwrap()
    };
    let of_this_mac = "a test may not start a program of this Mac: ";
    let why = refused(&|_| agent(Path::new("/usr/bin/true"), ""));
    assert_eq!(*why, format!("{of_this_mac}/usr/bin/true"));
    let why = refused(&|_| agent(Path::new("/nowhere/jack-pilot"), ""));
    assert_eq!(*why, format!("{of_this_mac}/nowhere/jack-pilot"));
    let why = refused(&|mac| {
        let link = mac.root.join("link");
        std::os::unix::fs::symlink("/usr/bin/true", &link).unwrap();
        agent(&link, "")
    });
    assert!(why.starts_with(of_this_mac), "{why}");
    let why = refused(&|mac| {
        let home = "<key>HOME</key><string>/nowhere/home</string>";
        agent(&mac.source, home)
    });
    assert!(why.ends_with("with the home folder /nowhere/home"), "{why}");

    // One of the test runs, and not with the home folder of whoever runs the tests.
    let mac = start(&|mac| {
        let notes = mac.root.join("notes");
        let script = "#!/bin/sh\necho \"$HOME\" >\"$0.new\"\n/bin/mv \"$0.new\" \"$0.home\"\n";
        program(&notes, Some(script));
        agent(&notes, "")
    });
    let home = eventually("the program of the test", || {
        std::fs::read_to_string(mac.root.join("notes.home")).ok()
    });
    assert_eq!(home.trim_end(), mac.root.to_str().unwrap());
}

#[test]
fn setup_service_an_agent_made_by_hand_may_use_this_state_folder() {
    let mut mac = Mac::new();
    // As `jack-pilot run` does it with the usual folder: the plist says nothing of it.
    let (older, state) = (mac.root.join("older"), mac.folders.state.clone());
    // It has the lock for a while before it answers, and the undo comes to the folders in that time.
    let slow = STAND_IN.replace(
        "listening.listen(16)",
        "import time\ntime.sleep(2)\nlistening.listen(16)",
    );
    assert_ne!(slow, STAND_IN);
    let slowly = mac.root.join("slow-jack-pilot");
    program(&slowly, Some(&slow));
    let script = format!(
        "#!/bin/sh\nexec '{}' run --state '{}'\n",
        slowly.display(),
        state.display()
    );
    program(&older, Some(&script));
    let run = format!("<string>{}</string><string>run</string>", older.display());
    let old = by_hand(
        &mac,
        &format!("<key>ProgramArguments</key><array>{run}</array>"),
    );
    mac.agent().start().unwrap();
    let answers = || std::os::unix::net::UnixStream::connect(state.join("admin.sock")).ok();
    eventually("the older daemon", answers);

    mac.set_env(&ALL);
    mac.answers(FOLDERS_TOO);
    assert_eq!(mac.go_with(false, with_folders(&mac)), Ended::Well);
    mac.says(&["The daemon runs now, and it has to stop for a moment for this."]);
    mac.assert_answers();
    assert_eq!(projects(&mac), 1);
    assert_eq!(mac.go_with(true, with_folders(&mac)), Ended::Well);
    assert_eq!(read(&mac.plist()), old);
    assert_all_undone(&mac);
    eventually("the older daemon again", answers);
}

#[test]
fn setup_service_undo_goes_on_without_the_old_plist() {
    let mac = Mac::new();
    other_agent(&mac);
    mac.answers(FOLDERS_TOO);
    assert_eq!(mac.go_with(false, with_folders(&mac)), Ended::Well);
    let kept = mac.folders.state.join("setup-agent-1.plist");

    // It is there and can't be read: the person can still mend that.
    mode(&kept, 0o000);
    let error = mac.go_with(true, with_folders(&mac)).error();
    mode(&kept, 0o600);
    assert!(error.contains("cannot read"), "{error}");
    mac.assert_answers();

    std::fs::remove_file(&kept).unwrap();
    // Somebody else's agent does not go without a question.
    let ours = read(&mac.plist());
    std::fs::write(
        mac.plist(),
        ours.replace(
            "</dict>\n</plist>",
            "<key>Nice</key><integer>1</integer>\n</dict>\n</plist>",
        ),
    )
    .unwrap();
    assert_ne!(read(&mac.plist()), ours);
    mac.answers(&[("Remove it all the same?", "n"), ("Delete", "n")]);
    let ended = mac.go(true);
    assert!(matches!(ended, Ended::Refused(_)), "{ended:?}");
    assert!(mac.plist().exists());
    std::fs::write(mac.plist(), ours).unwrap();

    // Nothing is asked.
    mac.answers(&[]);
    assert_eq!(mac.go_with(true, with_folders(&mac)), Ended::Well);
    mac.says(&[
        "The older agent can't be put back, because the copy of its file is gone",
        "The daemon is off now",
    ]);
    assert!(!mac.plist().exists());
    assert_eq!(mac.agent().status().unwrap(), Status::NotInstalled);
    assert_all_undone(&mac);
}

#[test]
fn setup_service_says_only_once_that_a_run_was_stopped() {
    const STOPPED: &str = "The last run was stopped";
    for (others, point) in [
        (false, "after the model settings are saved"),
        (true, "after the model settings are saved"),
        (true, "before the model settings are saved"),
    ] {
        let mut mac = with_settings();
        mac.answers(ANYTHING);
        if others {
            assert_eq!(mac.go(false), Ended::Well);
            mac.set_env(&[("JACK_BASE_URL", URL), ("JACK_MODEL", OTHER)]);
        }
        mac.world.borrow_mut().stop_at = Some(point.into());
        assert_eq!(mac.go(false), Ended::Stopped);
        mac.world.borrow_mut().stop_at = None;
        assert_eq!(mac.go(false), Ended::Well);
        mac.says(&[STOPPED]);
        for _ in 0..2 {
            assert_eq!(mac.go(false), Ended::Well);
            assert!(!mac.said().contains(STOPPED), "{}", mac.said());
            mac.says(&["Already right"]);
        }
        // They still go only after a yes.
        mac.answers(&[(DELETE, "n")]);
        assert_eq!(mac.go(true), Ended::Well);
        assert!(mac.settings().exists());
        mac.answers(&[(DELETE, "y")]);
        assert_eq!(mac.go(true), Ended::Well);
        assert!(!mac.settings().exists());
    }
}

#[test]
fn setup_service_says_that_the_provider_is_not_kept() {
    let mut mac = Mac::new();
    let says = |mac: &Mac| mac.said().contains("JACK_PROVIDER");
    mac.answers(YES);
    for (at, env) in [&WITH_PROVIDER[..], &WITH_PROVIDER[3..]]
        .into_iter()
        .enumerate()
    {
        mac.set_env(env);
        assert_eq!(mac.go(false), Ended::Well);
        mac.says(&[
            "JACK_PROVIDER is set in this terminal, but the setup does not keep it",
            "sessions of the daemon may fail",
        ]);
        // The second time nothing is left to do, and it is said all the same.
        assert_eq!(mac.said().contains("Already right"), at == 1);
        assert_no_value("the provider", &mac, &[&mac.settings()]);
        assert!(!read(&mac.settings()).contains("rovider"));
    }
    for env in [&ALL[..], &[], &[("JACK_PROVIDER", " ")]] {
        mac.set_env(env);
        assert_eq!(mac.go(false), Ended::Well);
        assert!(!says(&mac), "{}", mac.said());
    }
    // Before anything is there, too.
    let mut mac = Mac::new();
    mac.set_env(&ALL);
    mac.answers(YES);
    assert_eq!(mac.go(false), Ended::Well);
    assert!(!says(&mac), "{}", mac.said());
}

#[test]
fn setup_service_starts_an_agent_that_was_left_stopped() {
    let mac = Mac::installed();
    // In the step of the folders, between the stop and the start.
    let shop = mac.root.join("home/shop-api");
    for folder in [&shop, &mac.folders.jack_config] {
        std::fs::create_dir_all(folder).unwrap();
    }
    let list = mac.folders.jack_config.join("trusted-workspaces.json");
    std::fs::write(list, json!([shop]).to_string()).unwrap();
    let steps = || -> Vec<Box<dyn Step>> { vec![Box::<ProjectFolders>::default(), mac.step()] };
    mac.answers(&[
        ("Their numbers", "1"),
        ("Full path of a folder", ""),
        (DO_IT, "y"),
    ]);
    mac.world.borrow_mut().stop_at = Some("before the change of config.json".into());
    assert_eq!(mac.go_with(false, steps()), Ended::Stopped);
    mac.says(&[
        "the daemon stays off until you log in again. If you run `jack-pilot setup",
        "again, it starts the daemon, or says how you can.",
    ]);
    assert_eq!(mac.agent().status().unwrap(), Status::NotLoaded);

    // The folder is not wanted any more, so the steps before have nothing to change.
    mac.answers(&[
        ("Their numbers", ""),
        ("Full path of a folder", ""),
        (DO_IT, "y"),
    ]);
    assert_eq!(mac.go_with(false, steps()), Ended::Well);
    mac.assert_answers();
    mac.says(&["daemon of that agent: now \"does not run\", then \"runs\""]);

    // The undo leaves that alone: the daemon ends with its agent.
    assert_eq!(mac.go_with(true, steps()), Ended::Well);
    assert_eq!(mac.agent().status().unwrap(), Status::NotInstalled);
}

#[test]
fn setup_service_sets_the_backup_mark_before_the_settings() {
    let mut mac = Mac::without_state();
    mac.set_env(&ALL);
    mac.answers(YES);
    let seen = Rc::new(Cell::new(None));
    let (dir, saw) = (mac.folders.state.clone(), seen.clone());
    mac.world.borrow_mut().meanwhile = Some((
        "before the model settings are saved".into(),
        Box::new(move || saw.set(Some(has_mark(&dir)))),
    ));
    assert_eq!(mac.go(false), Ended::Well);
    assert_eq!(seen.get(), Some(false), "the folder is not new");
    assert!(has_mark(&mac.folders.state));
    assert_eq!(kept(&mac)["api_key"], KEY);
    // It was asked once, and at that moment there was nothing of the settings.
    let asked = read(&mac.root.join("tools/tmutil-asked"));
    assert_eq!(asked.lines().count(), 1, "{asked}");
    let saw = read(&mac.root.join("tools/tmutil-saw"));
    assert!(saw.contains("setup.json"), "{saw}");
    assert!(!saw.contains("model."), "{saw}");
}

fn has_mark(dir: &Path) -> bool {
    let mut command = Command::new("/usr/bin/xattr");
    let out = command.arg(dir).output().unwrap();
    String::from_utf8_lossy(&out.stdout).contains(NO_BACKUP_MARK.to_str().unwrap())
}

#[test]
fn setup_service_keeps_an_old_agent_out_of_backups_too() {
    let mac = Mac::new();
    other_agent(&mac);
    unmark(&mac.folders.state);
    program(&mac.tmutil, Some(ENDS));
    mac.answers(YES);
    let error = mac.go(false).error();
    assert!(
        error.contains("left no mark") || error.contains("failed"),
        "{error}"
    );
    assert_no_value("no mark", &mac, &[&mac.plist()]);
}

#[test]
fn setup_service_the_agent_gets_this_home_and_the_folder_of_jack() {
    let mac = Mac::installed();
    let extract = |key: &str| {
        let mut command = Command::new("/usr/bin/plutil");
        command.args(["-extract", key, "raw", "-o", "-"]);
        let out = command.arg(mac.plist()).output().unwrap();
        String::from_utf8(out.stdout)
            .unwrap()
            .trim_end()
            .to_string()
    };
    let path = |name: &str| mac.root.join(name).to_str().unwrap().to_string();
    assert_eq!(extract("EnvironmentVariables.HOME"), path("home"));
    let first = format!("{}:", path("tools"));
    assert!(extract("EnvironmentVariables.PATH").starts_with(&first));
    assert_eq!(extract("ProgramArguments.0"), path("state/bin/jack-pilot"));
    assert_eq!(extract("ProgramArguments.3"), path("state"));
}

#[test]
fn setup_service_replaces_an_older_program() {
    let mac = Mac::installed();
    let older = std::fs::read(mac.copy()).unwrap();
    let started = mac.starts().len();
    let newer = format!("{STAND_IN}# newer\n");
    program(&mac.source, Some(&newer));
    assert_eq!(mac.go(false), Ended::Well);
    mac.says(&[
        "build of that copy",
        "Replacing the program",
        "can take a minute",
    ]);
    assert_eq!(read(&mac.copy()), newer);
    assert_ne!(std::fs::read(mac.copy()).unwrap(), older);
    assert_eq!(mac.starts().len(), started + 1);
    mac.assert_answers();

    // The older build is not kept, but the copy goes all the same.
    assert_eq!(mac.go(true), Ended::Well);
    mac.says(&["The older one was not kept"]);
    assert!(!mac.copy().exists() && !mac.plist().exists());
}

#[test]
fn setup_service_a_copy_that_was_cut_short_is_never_the_program() {
    let mac = Mac::new();
    mac.answers(YES);
    mac.world.borrow_mut().stop_at = Some("before the copy of the program gets its name".into());
    assert_eq!(mac.go(false), Ended::Stopped);
    assert!(!mac.copy().exists());
    let beside = || files(&mac.folders.state.join("bin")).len();
    assert_eq!(beside(), 1);
    // It is of this process, as that of another one would be.
    assert_eq!(mac.go(false), Ended::Well);
    assert_eq!(beside(), 1);
    assert_eq!(read(&mac.copy()), STAND_IN);
    mac.assert_answers();

    let mac = Mac::new();
    mac.answers(YES);
    mac.world.borrow_mut().stop_at = Some("before the copy of the program gets its name".into());
    assert_eq!(mac.go(false), Ended::Stopped);
    assert_eq!(mac.go(true), Ended::Well);
    assert!(!mac.folders.state.join("bin").exists());
}

#[test]
fn setup_service_waits_for_a_daemon_that_was_started_by_hand() {
    let mac = Mac::new();
    let mut by_hand = Command::new(&mac.source);
    by_hand.args(["run", "--state"]).arg(&mac.folders.state);
    let by_hand = start_to_stay(&mut by_hand).unwrap();
    let socket = mac.folders.state.join("admin.sock");
    eventually("the one started by hand", || {
        std::os::unix::net::UnixStream::connect(&socket).ok()
    });
    mac.answers(&[(DO_IT, "y"), (ENDED, "")]);
    mac.world.borrow_mut().meanwhile = Some((ENDED.into(), Box::new(move || drop(by_hand))));
    assert_eq!(mac.go(false), Ended::Well);
    mac.says(&["probably a daemon that you started by hand"]);
    mac.assert_answers();
}

#[test]
fn setup_service_says_what_the_firewall_may_ask() {
    let mac = Mac::new();
    for (state, says) in [
        (
            "Firewall is enabled. (State = 1) \n",
            Some("The firewall of macOS is on"),
        ),
        (
            "Firewall is blocking all non-essential incoming connections. (State = 2) \n",
            Some("blocks all incoming connections"),
        ),
        ("Firewall is disabled. (State = 0) \n", None),
    ] {
        mac.world.borrow_mut().firewall = state;
        mac.answers(&[(DO_IT, "n")]);
        assert_eq!(mac.go(false), Ended::Well);
        match says {
            Some(says) => mac.says(&[says, "the answer is Allow", "again after an update"]),
            None => assert!(!mac.said().contains("firewall"), "{}", mac.said()),
        }
    }
}

/// To every question of the step and of the frame.
const ANYTHING: &[(&str, &str)] = &[
    (KEEP, "y"),
    (REPLACE, "y"),
    (DO_IT, "y"),
    ("all the same?", "y"),
    (DELETE, "y"),
];

/// Some of the points, so that several tests can share the work and run beside each other.
fn stops_while_it_installs(part: usize) {
    let end = |mac: &Mac| {
        mac.assert_answers();
        let text = read(&mac.plist()).replace(mac.root.to_str().unwrap(), "");
        (text, read(&mac.copy()), kept(mac), mac.state_files())
    };
    let whole = with_settings();
    whole.answers(ANYTHING);
    assert_eq!(whole.go(false), Ended::Well);
    let (points, wanted) = (whole.points(), end(&whole));
    assert!(points > 20, "{points}");
    for number in (1..=points).filter(|n| n % PARTS == part) {
        let mac = with_settings();
        mac.answers(ANYTHING);
        mac.world.borrow_mut().stop_at_number = Some(number);
        assert_eq!(mac.go(false), Ended::Stopped, "{number}");
        assert_no_value(&format!("stop {number}"), &mac, &[&mac.settings()]);
        assert_eq!(mac.go(false), Ended::Well, "{number}");
        assert_eq!(end(&mac), wanted, "{number}");
    }
}

/// The same stops, and then at once back. And stops of the undo itself.
fn stops_and_goes_back(part: usize) {
    let whole = with_settings();
    whole.answers(ANYTHING);
    assert_eq!(whole.go(false), Ended::Well);
    let points = whole.points();
    assert_eq!(whole.go(true), Ended::Well);
    let (back, after) = (whole.points(), whole.state_files());
    assert!(back > 10, "{back}");
    let clean = |mac: &Mac, number: usize| {
        assert_eq!(mac.go(true), Ended::Well, "{number}");
        let status = mac.agent().status().unwrap();
        assert_eq!(status, Status::NotInstalled, "{number}");
        // Some are only there after a start of the daemon.
        let left = mac.state_files();
        assert!(
            left.iter().all(|name| after.contains(name)),
            "{number}: {left:?}"
        );
        assert_no_value(&format!("back from {number}"), mac, &[]);
    };
    for number in (1..=points).filter(|n| n % PARTS == part) {
        let mac = with_settings();
        mac.answers(ANYTHING);
        mac.world.borrow_mut().stop_at_number = Some(number);
        assert_eq!(mac.go(false), Ended::Stopped, "{number}");
        clean(&mac, number);
    }
    for number in (1..=back).filter(|n| n % PARTS == part) {
        let mac = with_settings();
        mac.answers(ANYTHING);
        assert_eq!(mac.go(false), Ended::Well);
        mac.world.borrow_mut().stop_at_number = Some(number);
        assert_eq!(mac.go(true), Ended::Stopped, "{number}");
        clean(&mac, number);
    }
}

const PARTS: usize = 4;

/// Each stop has a pretend Mac of its own, so the parts can run beside each other.
fn in_parts(run: fn(usize)) {
    std::thread::scope(|scope| {
        for part in 0..PARTS {
            scope.spawn(move || run(part));
        }
    });
}

#[test]
fn setup_service_ctrl_c_at_every_point_ends_the_same() {
    in_parts(stops_while_it_installs);
}

#[test]
fn setup_service_undo_after_ctrl_c_at_every_point_leaves_nothing() {
    in_parts(stops_and_goes_back);
}

#[test]
fn setup_service_undo_removes_what_was_half_written() {
    let mac = with_settings();
    mac.answers(ANYTHING);
    assert_eq!(mac.go(false), Ended::Well);
    let state = &mac.folders.state;
    // Of a process that has ended, as after a stop in the middle of a write.
    let half = ["model.tmp0", "setup-agent-1.tmp0", "bin/jack-pilot.new"];
    let kept = ["setup-agent-x.tmp0", "model.tmp", "bin/mine"];
    for name in half.iter().chain(&kept) {
        std::fs::write(state.join(name), "half").unwrap();
    }
    assert_eq!(mac.go(true), Ended::Well);
    for name in half {
        assert!(!state.join(name).exists(), "{name}");
    }
    for name in kept {
        assert!(state.join(name).exists(), "{name}");
    }
}

/// What an undo says of a daemon that a stopped setup left off, and of one that somebody may want off.
const LEFT_OFF: &str = "An earlier run of the setup was stopped while it had the daemon off.";
const STARTED: &str = "The daemon was started again.";
const IS_OFF: &str = "The daemon is off";
const HOW: &str = "To start it, log in again or run this:";

/// Keeps an agent that the setup can't tell from one of somebody else.
const UNDO_WITH_A_NO: &[(&str, &str)] = &[
    ("all the same?", "n"),
    ("Delete this copy", "n"),
    (DELETE, "y"),
];
const WITH_THE_FOLDERS: &[(&str, &str)] = &[
    ("Their numbers", "1"),
    ("Full path of a folder", ""),
    ("Change this list", "n"),
    ("all the same?", "y"),
    (KEEP, "y"),
    (DO_IT, "y"),
    (DELETE, "y"),
];

fn note(mac: &Mac) -> PathBuf {
    mac.folders.state.join("setup-stopped.json")
}

fn status(mac: &Mac) -> Status {
    mac.agent().status().unwrap()
}

/// Ends a run or an undo at this point, where the daemon is off.
fn stops_at(mac: &Mac, undoing: bool, point: &str) {
    mac.answers(WITH_THE_FOLDERS);
    mac.world.borrow_mut().stop_at = Some(point.into());
    let ended = mac.go_with(undoing, with_folders(mac));
    assert_eq!(ended, Ended::Stopped, "{point}: {}", mac.said());
    assert_eq!(status(mac), Status::NotLoaded, "{point}");
    assert_eq!(mode_of(&note(mac)), 0o600, "{point}");
    assert_not_in(point, &read(&note(mac)));
}

/// A Mac with an older agent on the state folder of the setup, and the text of its plist.
fn with_an_older_agent() -> (Mac, String) {
    let mut mac = Mac::new();
    Launchd::waits_for_the_daemon(&mac.root.join("tools"));
    let old = other_agent_on(&mac, mac.folders.state.clone());
    mac.assert_answers();
    mac.set_env(&ALL);
    (mac, old)
}

/// Stops the setup or its undo there, and then undoes it, with a yes or a no to the question about the agent.
fn undoes_after_a_stop((undoing, point, asks): (bool, &str, bool), no: bool) {
    let (mac, old) = with_an_older_agent();
    if undoing {
        mac.answers(WITH_THE_FOLDERS);
        assert_eq!(mac.go_with(false, with_folders(&mac)), Ended::Well);
    }
    stops_at(&mac, undoing, point);
    if no {
        mac.answers(UNDO_WITH_A_NO);
    }
    assert_eq!(mac.go_with(true, with_folders(&mac)), Ended::Well);
    let said = mac.said();
    assert_eq!(mac.asked("all the same?"), asks, "{point}: {said}");
    assert!(!said.contains(IS_OFF), "{point}: {said}");
    mac.assert_answers();
    assert_eq!(read(&mac.plist()), old, "{point}");
    assert!(!note(&mac).exists(), "{point}");
    // Or the undo of the agent started it already.
    let by_the_note = no && asks || point.contains("config.json");
    assert!(
        !by_the_note || said.contains(LEFT_OFF) && said.contains(STARTED),
        "{point}: {said}"
    );
    assert_no_value(point, &mac, &[&mac.plist(), &kept_plist(&mac)]);
    if !(no && asks) {
        assert_all_undone(&mac);
    }
}

#[test]
fn setup_undo_starts_a_daemon_that_a_stopped_setup_left_off() {
    // Whether the undo is what is stopped, where, and whether the undo after it is asked about the agent.
    let stops = [
        (false, "before the change of config.json", false),
        (false, "after the change of config.json", false),
        (false, "before the model settings are saved", false),
        (false, "after the stop of the older agent", true),
        (false, "after the write of the new plist", false),
        (true, "after the stop of the agent", false),
        (true, "before the old agent is started", true),
        (true, "before the change of config.json", false),
    ];
    std::thread::scope(|scope| {
        for part in stops.chunks(2) {
            scope.spawn(move || {
                for stop in part {
                    undoes_after_a_stop(*stop, false);
                    undoes_after_a_stop(*stop, true);
                }
            });
        }
    });

    // Without a record there is nothing to undo, and the daemon is off all the same.
    let (mac, old) = with_an_older_agent();
    stops_at(&mac, false, "before the change of config.json");
    std::fs::remove_file(mac.folders.state.join("setup.json")).unwrap();
    mac.answers(&[]);
    assert_eq!(mac.go_with(true, with_folders(&mac)), Ended::Well);
    mac.says(&[LEFT_OFF, STARTED]);
    mac.assert_answers();
    assert_eq!(read(&mac.plist()), old);
    assert!(!note(&mac).exists());

    // While the program of the agent is replaced.
    for point in [
        "after the stop of the older program",
        "after the change of the program",
    ] {
        let mac = Mac::installed();
        Launchd::waits_for_the_daemon(&mac.root.join("tools"));
        std::fs::write(&mac.source, format!("{STAND_IN}# newer\n")).unwrap();
        mac.answers(ANYTHING);
        mac.world.borrow_mut().stop_at = Some(point.into());
        assert_eq!(mac.go(false), Ended::Stopped);
        assert_eq!(status(&mac), Status::NotLoaded, "{point}");
        std::fs::remove_file(mac.folders.state.join("setup.json")).unwrap();
        assert_eq!(mac.go(true), Ended::Well);
        mac.says(&[LEFT_OFF, STARTED]);
        mac.assert_answers();
        assert!(!note(&mac).exists());
    }

    // It can't be started: that is said, with the command.
    let (mac, _) = with_an_older_agent();
    stops_at(&mac, false, "before the change of config.json");
    mac.arrange(&[("bootstrap-1", "exit 5")]);
    assert_eq!(mac.go_with(true, with_folders(&mac)), Ended::Well);
    mac.says(&[
        LEFT_OFF,
        "It could not be started again",
        HOW,
        " bootstrap ",
    ]);
    assert!(!mac
        .said()
        .contains("Nothing that the setup changed is left"));
    mac.arrange(&[]);
    assert_eq!(mac.go_with(true, with_folders(&mac)), Ended::Well);
    mac.says(&[LEFT_OFF, STARTED]);
    mac.assert_answers();
}

fn kept_plist(mac: &Mac) -> PathBuf {
    mac.folders.state.join("setup-agent-1.plist")
}

#[test]
fn setup_undo_starts_no_daemon_that_somebody_else_turned_off() {
    let undo = |mac: &Mac| {
        mac.answers(WITH_THE_FOLDERS);
        assert_eq!(mac.go_with(true, with_folders(mac)), Ended::Well);
    };
    // The undo says that it is off and how to start it, and starts nothing.
    let stays_off = |mac: &Mac, why: &str| {
        let starts = mac.starts().len();
        undo(mac);
        mac.says(&[IS_OFF, why, HOW, " bootstrap "]);
        let said = mac.said();
        assert!(!said.contains(STARTED), "{why}: {said}");
        assert_eq!(status(mac), Status::NotLoaded, "{why}");
        assert_eq!(mac.starts().len(), starts, "{why}");
        assert_all_undone(mac);
    };
    let stopped = || {
        let (mac, _) = with_an_older_agent();
        stops_at(&mac, false, "before the change of config.json");
        mac
    };

    // The setup never stopped it.
    let (mac, _) = with_an_older_agent();
    mac.agent().stop().unwrap();
    for _ in 0..2 {
        stays_off(&mac, "and the setup does not know why");
    }

    // The note is of another start of the Mac.
    let mac = stopped();
    mac.world.borrow_mut().boot = "0000AAAA-0000-0000-0000-000000000002\n";
    stays_off(&mac, "but this Mac was started again after that");
    assert!(!note(&mac).exists());

    // The daemon ran again, and then somebody turned it off.
    let mac = stopped();
    mac.agent().start().unwrap();
    mac.assert_answers();
    mac.agent().stop().unwrap();
    stays_off(&mac, "but the daemon ran again after that");
    assert!(!note(&mac).exists());

    // The setup was stopped before it had turned it off.
    let (mac, _) = with_an_older_agent();
    mac.answers(WITH_THE_FOLDERS);
    let written = format!("after the sync of {}", note(&mac).display());
    mac.world.borrow_mut().stop_at = Some(written);
    assert_eq!(mac.go_with(false, with_folders(&mac)), Ended::Stopped);
    mac.assert_answers();
    mac.agent().stop().unwrap();
    for _ in 0..2 {
        stays_off(&mac, "it was stopped before the daemon had ended");
        assert!(!mac
            .said()
            .contains("Nothing that the setup changed is left"));
    }

    // The Mac doesn't say which start it is, before or now.
    let mac = stopped();
    mac.world.borrow_mut().boot = "";
    stays_off(&mac, "this Mac does not say whether it was started again");

    // A note that nobody can read keeps the undo from nothing.
    let mac = stopped();
    std::fs::write(note(&mac), "{").unwrap();
    stays_off(&mac, "the note about it can't be used");

    // Beside a daemon that runs, the note only goes.
    let mac = stopped();
    mac.agent().start().unwrap();
    mac.assert_answers();
    std::fs::remove_file(mac.folders.state.join("setup.json")).unwrap();
    let starts = mac.starts().len();
    undo(&mac);
    assert!(!mac.said().contains("daemon"), "{}", mac.said());
    assert_eq!(mac.starts().len(), starts);
    assert!(matches!(status(&mac), Status::Running { .. }));
    assert!(!note(&mac).exists());

    // And with an agent that the undo removes.
    let mac = Mac::installed();
    Launchd::waits_for_the_daemon(&mac.root.join("tools"));
    stops_at(&mac, false, "before the change of config.json");
    let starts = mac.starts().len();
    undo(&mac);
    assert_eq!(status(&mac), Status::NotInstalled);
    assert_eq!(mac.starts().len(), starts);
    assert!(!note(&mac).exists());
    assert!(!mac.said().contains(LEFT_OFF), "{}", mac.said());
}
