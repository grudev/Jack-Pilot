//! `jack-pilot doctor`: the built program with a home folder of its own, and the report as the library makes
//! it.
//!
//! The built program gives each program that it starts, and the daemon, a short time. On a busy Mac that is
//! not always enough, so what depends on it is only looked at in the report of the library, with a long
//! limit: see [`checks`] and [`found`].

mod common;

use std::collections::BTreeMap;
use std::fs::Permissions;
use std::net::{Ipv4Addr, TcpListener};
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use common::ntfy::{Answer, Ntfy, TOKEN};
use common::{eventually, Setup, DAEMON, PATIENCE};
use jack_pilot::devices::Device;
use jack_pilot::doctor::{self, Outcome};
use jack_pilot::model::{self, Model};
use jack_pilot::state::{State, NO_BACKUP_MARK};
use jack_pilot_proto::Fingerprint;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const IDS: [&str; 13] = [
    "macos",
    "jack",
    "model_settings",
    "key",
    "projects",
    "daemon",
    "listening",
    "devices",
    "push",
    "filevault",
    "vpn",
    "remote_login",
    "sleep",
];

/// The checks that start a program or wait for an answer.
const TIMED: [&str; 7] = [
    "macos",
    "jack",
    "daemon",
    "listening",
    "filevault",
    "remote_login",
    "sleep",
];

const MODEL: [(&str, &str); 2] = [
    ("JACK_BASE_URL", "http://192.0.2.10"),
    ("JACK_MODEL", "example"),
];

type Checks = BTreeMap<String, Value>;

fn mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

fn script(path: &Path, body: &str) {
    std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
    mode(path, 0o755);
}

/// A state folder that no `tmutil` is started for.
fn state_folder(dir: &Path) {
    std::fs::create_dir_all(dir).unwrap();
    mode(dir, 0o700);
    let marked = Command::new("/usr/bin/xattr")
        .args(["-w", NO_BACKUP_MARK.to_str().unwrap(), "test"])
        .arg(dir)
        .status()
        .unwrap();
    assert!(marked.success());
}

/// A Mac on which nothing is set up: a home folder and an empty folder for `PATH`.
struct Fresh {
    root: PathBuf,
    _dir: tempfile::TempDir,
}

impl Fresh {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["alex", "bin"] {
            std::fs::create_dir(root.join(folder)).unwrap();
        }
        Self { root, _dir: dir }
    }

    fn home(&self) -> PathBuf {
        self.root.join("alex")
    }

    /// Without `--state`, so it looks into the home folder.
    fn doctor(&self) -> Command {
        let mut command = Command::new(DAEMON);
        command.arg("doctor").env_clear();
        command
            .env("HOME", self.home())
            .env("PATH", self.root.join("bin"));
        command
    }

    /// The same for the library.
    fn library(&self, env: &[(&str, &str)]) -> doctor::Setup {
        library(&self.root, self.home().join(".jack-pilot"), env)
    }

    /// A state folder in the home folder, with these projects in its config.
    fn projects(&self, home: &Path, projects: Vec<PathBuf>) -> PathBuf {
        let dir = home.join(".jack-pilot");
        state_folder(&dir);
        let mut state = State::open(&dir).unwrap();
        let mut config = state.config().clone();
        config.projects = projects;
        state.set_config(config).unwrap();
        dir
    }
}

/// Lets Jack of this home folder trust these folders.
fn trust(home: &Path, folders: &[PathBuf]) {
    std::fs::create_dir_all(home.join(".jack")).unwrap();
    let list = home.join(".jack/trusted-workspaces.json");
    std::fs::write(list, json!(folders).to_string()).unwrap();
}

/// What a command wrote. It has to succeed, and to say nothing beside the report.
fn output(command: &mut Command) -> String {
    let out = command.output().unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{}: {errors}", out.status);
    assert_eq!(errors, "");
    String::from_utf8(out.stdout).unwrap()
}

/// What the built program finds, without the checks that its short limit can spoil: a test that asks for one
/// of them fails always and not only on a busy Mac.
fn checks(command: &mut Command) -> Checks {
    let mut all = all_checks(&output(command.arg("--json")));
    all.retain(|id, _| !TIMED.contains(&id.as_str()));
    all
}

/// What the library finds with a long limit.
fn found(mut setup: doctor::Setup) -> Checks {
    assert!(setup.limit >= PATIENCE, "too short for a busy Mac");
    all_checks(&doctor::report(&mut setup).json().unwrap())
}

/// The checks of the JSON form, by their ids, with what holds for every report.
fn all_checks(json: &str) -> Checks {
    let report: Value = serde_json::from_str(json).unwrap();
    assert_eq!(report["version"], 1);
    let checks = report["checks"].as_array().unwrap();
    let ids: Vec<_> = checks.iter().map(|c| c["id"].as_str().unwrap()).collect();
    assert_eq!(ids, IDS);
    for check in checks {
        let state = check["state"].as_str().unwrap();
        assert!(
            ["ok", "attention", "not_needed"].contains(&state),
            "{check}"
        );
        assert_eq!(check.get("next").is_some(), state == "attention", "{check}");
        for field in ["title", "text"] {
            assert!(!check[field].as_str().unwrap().is_empty(), "{check}");
        }
    }
    let by_id = checks
        .iter()
        .map(|c| (c["id"].as_str().unwrap().into(), c.clone()));
    by_id.collect()
}

fn state(checks: &Checks, id: &str) -> String {
    checks[id]["state"].as_str().unwrap().into()
}

fn text(checks: &Checks, id: &str) -> String {
    checks[id]["text"].as_str().unwrap().into()
}

/// `doctor` for the state folder of the setup, with the environment of its daemon.
fn doctor_of(setup: &Setup) -> Command {
    setup.daemon_command("doctor", &[])
}

/// The same for the library.
fn library_of(setup: &Setup) -> doctor::Setup {
    library(&setup.root, setup.root.join("state"), &MODEL)
}

/// What `doctor` looks at with this folder's `alex` as the home folder and its `bin` as `PATH`, and with this
/// environment. Nothing of the owner's Mac but the programs of the system.
fn library(root: &Path, state: PathBuf, env: &[(&str, &str)]) -> doctor::Setup {
    let mut setup = doctor::Setup::real(state).unwrap();
    setup.home = Some(root.join("alex"));
    setup.agents = root.join("alex/Library/LaunchAgents");
    setup.env = env.iter().map(|(n, v)| (n.into(), v.into())).collect();
    setup.jack = Some(root.join("bin/jack")).filter(|jack| jack.exists());
    setup.limit = PATIENCE;
    setup
}

#[test]
fn doctor_works_with_nothing_set_up() {
    let mac = Fresh::new();
    let wrong = ["model_settings", "key", "projects", "devices"];
    let built = checks(&mut mac.doctor());
    let all = found(mac.library(&[]));
    for id in wrong {
        assert_eq!(built[id], all[id], "{id}");
    }
    for id in wrong.into_iter().chain(["jack", "daemon"]) {
        assert_eq!(state(&all, id), "attention", "{id}");
    }
    assert!(text(&all, "model_settings").contains("JACK_BASE_URL and JACK_MODEL"));
    assert_eq!(state(&all, "listening"), "not_needed");

    // With Jack and its settings, the first thing to do is to start the daemon once.
    script(&mac.root.join("bin/jack"), "echo 'jack 1.2.3'");
    let all = found(mac.library(&MODEL));
    assert_eq!(state(&all, "jack"), "ok");
    assert_eq!(text(&all, "jack"), "Found jack 1.2.3.");
    assert_eq!(state(&all, "model_settings"), "ok");
    let first = IDS.iter().find(|id| all[**id].get("next").is_some());
    // The checks before it can only speak of the system.
    assert_eq!(first, Some(&"key"), "{all:?}");
    let next = all["key"]["next"].as_str().unwrap();
    assert!(next.contains("jack-pilot run"), "{next}");

    // Only spaces are no value.
    let mut command = mac.doctor();
    command
        .env("JACK_BASE_URL", "  ")
        .env("JACK_MODEL", "example");
    let found = checks(&mut command);
    assert!(text(&found, "model_settings").starts_with("Missing here: JACK_BASE_URL;"));

    let library = doctor::report(&mut mac.library(&[])).text();
    assert!(library.contains("Jack: ok"), "{library}");
    for shown in [library, output(&mut mac.doctor())] {
        for line in [
            "Daemon: needs attention",
            "  Next: ",
            "Listening addresses: not needed",
        ] {
            assert!(shown.contains(line), "{shown}");
        }
        assert!(!shown.contains('\u{1b}'), "{shown}");
    }
    assert!(!mac.home().join(".jack-pilot").exists());
    assert!(!mac.home().join("Library").exists());
}

#[test]
fn doctor_says_whether_the_file_with_model_settings_can_be_used() {
    let mac = Fresh::new();
    let dir = mac.projects(&mac.home(), Vec::new());
    let file = dir.join("model.json");
    let look = |env: &[(&str, &str)]| {
        let found = checks(mac.doctor().envs(env.iter().copied()));
        (
            state(&found, "model_settings"),
            text(&found, "model_settings"),
        )
    };
    let (state, said) = look(&[]);
    assert_eq!(state, "attention");
    assert!(
        said.starts_with("Missing here: JACK_BASE_URL and JACK_MODEL"),
        "{said}"
    );
    let (state, said) = look(&MODEL);
    assert_eq!(state, "ok");
    assert!(said.contains("does not get them"), "{said}");
    assert!(said.contains("`jack-pilot setup`"), "{said}");

    let kept = Model::new(
        Some("http://127.0.0.1:9".into()),
        Some("test-model".into()),
        None,
    );
    model::save(&dir, &kept.unwrap()).unwrap();
    let with_file = look(&[]);
    assert_eq!(with_file.0, "ok");
    assert!(with_file.1.contains("also one that starts at login"));
    // Or a corrected file would seem to count at once.
    assert!(with_file.1.contains("reads it only at its start"));
    assert_eq!(look(&MODEL), with_file);
    for damaged in ["not JSON", r#"{"version": 1, "other": "x"}"#] {
        std::fs::write(&file, damaged).unwrap();
        for env in [&[][..], &MODEL] {
            let (state, said) = look(env);
            assert_eq!(state, "attention");
            assert!(said.starts_with("model.json is damaged"), "{said}");
        }
    }

    let refused = |what: &str| {
        let (state, said) = look(&MODEL);
        assert_eq!(state, "attention", "{what}");
        assert!(
            said.starts_with("model.json is not a file of yours"),
            "{what}: {said}"
        );
        assert!(!said.contains(mac.root.to_str().unwrap()), "{what}: {said}");
    };
    mode(&file, 0o640);
    refused("open to others");
    mode(&file, 0o600);
    let second = mac.root.join("second");
    std::fs::hard_link(&file, &second).unwrap();
    refused("a hard link");
    std::fs::remove_file(&file).unwrap();
    symlink(&second, &file).unwrap();
    refused("a symlink");
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    mode(&file, 0o700);
    refused("a folder");

    // Then it is the folder that has to be mended.
    mode(&dir, 0o755);
    let found = checks(&mut mac.doctor());
    assert_eq!(text(&found, "model_settings"), text(&found, "key"));

    // Nothing can be said about a file in a folder that can't be reached, whether there is one or not.
    let above = mac.root.join("above");
    std::fs::create_dir_all(above.join("state")).unwrap();
    mode(&above, 0o000);
    let found = checks(mac.doctor().arg("--state").arg(above.join("state")));
    mode(&above, 0o700);
    assert_eq!(text(&found, "model_settings"), "This could not be checked.");
    for part in ["state", "text", "next"] {
        assert_eq!(found["model_settings"][part], found["key"][part], "{part}");
    }
}

#[test]
fn doctor_names_model_settings_that_are_missing_in_the_file() {
    const VALUES: [&str; 3] = ["http://127.0.0.1:9/Zt4kPw", "model-Rq8vLs", "key-Nd2cXf"];
    let mac = Fresh::new();
    let dir = mac.projects(&mac.home(), Vec::new());
    for (kept, missing) in [
        ([true, false, false], &["JACK_MODEL"][..]),
        ([false, true, true], &["JACK_BASE_URL"]),
        ([false, false, true], &["JACK_BASE_URL", "JACK_MODEL"]),
        ([true, true, false], &[]),
    ] {
        let value = |at: usize| kept[at].then(|| VALUES[at].to_string());
        let kept = Model::new(value(0), value(1), value(2)).unwrap();
        model::save(&dir, &kept).unwrap();
        // What is set in this terminal doesn't help a daemon that starts at login.
        for env in [&[][..], &MODEL] {
            let found = checks(mac.doctor().envs(env.iter().copied()));
            let said = text(&found, "model_settings");
            for name in ["JACK_BASE_URL", "JACK_MODEL"] {
                assert_eq!(said.contains(name), missing.contains(&name), "{said}");
            }
            assert!(!said.contains("JACK_API_KEY"), "{said}");
            if missing.is_empty() {
                assert_eq!(state(&found, "model_settings"), "ok");
            } else {
                assert_eq!(state(&found, "model_settings"), "attention");
                let next = found["model_settings"]["next"].as_str().unwrap();
                assert!(next.contains("`jack-pilot setup`"), "{next}");
            }
            let plain = output(mac.doctor().envs(env.iter().copied()));
            for value in VALUES {
                let all = found["model_settings"].to_string() + &plain;
                assert!(!all.contains(value), "a value is shown");
            }
        }
    }
}

#[test]
fn doctor_tells_an_unknown_format_from_a_damaged_file() {
    let mac = Fresh::new();
    let dir = mac.projects(&mac.home(), Vec::new());
    for (content, starts, next) in [
        (
            r#"{"version": 2, "other": "x"}"#,
            "model.json has a format that this version of jack-pilot does not know",
            "Use the version that wrote it.",
        ),
        (
            r#"{"version": 1, "other": "x"}"#,
            "model.json is damaged",
            "Correct model.json",
        ),
        ("{", "model.json is damaged", "Correct model.json"),
    ] {
        std::fs::write(dir.join("model.json"), content).unwrap();
        mode(&dir.join("model.json"), 0o600);
        let found = checks(&mut mac.doctor());
        assert_eq!(state(&found, "model_settings"), "attention");
        let said = text(&found, "model_settings");
        assert!(said.starts_with(starts), "{said}");
        let advice = found["model_settings"]["next"].as_str().unwrap();
        assert!(advice.starts_with(next), "{advice}");
        assert!(advice.contains("`jack-pilot setup`"), "{advice}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_works_with_the_daemon_stopped() {
    let mut setup = Setup::new(json!([])).await;
    // It leaves its socket behind.
    setup.kill_daemon();
    let state_dir = setup.root.join("state");
    let devices = State::open(&state_dir).unwrap().devices();
    let phone = Device::new(Fingerprint([7; 32]), "Phone".into(), "alex".into());
    devices.add(phone).unwrap();
    drop(devices);

    let built = checks(&mut doctor_of(&setup));
    let found = found(library_of(&setup));
    for id in ["model_settings", "key", "projects", "devices"] {
        assert_eq!(built[id], found[id], "{id}");
    }
    for id in ["jack", "model_settings", "key", "projects", "devices"] {
        assert_eq!(state(&found, id), "ok", "{id}: {found:?}");
    }
    assert_eq!(text(&found, "devices"), "1 device is paired.");
    assert_eq!(
        text(&found, "projects"),
        "2 project folders are listed: shop-api, docs."
    );
    assert_eq!(state(&found, "daemon"), "attention");
    assert_eq!(state(&found, "listening"), "attention");
    // It did not take the folder.
    State::open(&state_dir).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_sees_a_running_daemon() {
    let setup = Setup::new(json!([])).await;
    let found = found(library_of(&setup));
    assert_eq!(state(&found, "daemon"), "ok", "{found:?}");
    assert_eq!(state(&found, "listening"), "ok", "{found:?}");
    assert_eq!(
        text(&found, "listening"),
        format!("The daemon listens on {}.", setup.daemon_addr())
    );
    assert_eq!(state(&found, "key"), "ok");
    assert_eq!(text(&found, "devices"), "No device is paired.");
}

/// Everything that can be told about a file or folder and what is in it.
fn snapshot(path: &Path, into: &mut BTreeMap<PathBuf, String>) {
    let Ok(meta) = std::fs::symlink_metadata(path) else {
        into.insert(path.into(), "not there".into());
        return;
    };
    let hash = meta.is_file().then(|| std::fs::read(path).ok()).flatten();
    let hash = hash.map(|bytes| Sha256::digest(bytes).to_vec());
    let about = format!(
        "{:o} {} {} {}.{} {}.{} {hash:?}",
        meta.mode(),
        meta.uid(),
        meta.size(),
        meta.mtime(),
        meta.mtime_nsec(),
        meta.ctime(),
        meta.ctime_nsec(),
    );
    into.insert(path.into(), about);
    if meta.is_dir() {
        for entry in std::fs::read_dir(path).into_iter().flatten() {
            snapshot(&entry.unwrap().path(), into);
        }
    }
}

/// Runs both formats and compares what is in the folders before and after.
fn changes_nothing(folders: &[PathBuf], command: impl Fn() -> Command) {
    let look = || {
        let mut all = BTreeMap::new();
        for folder in folders {
            snapshot(folder, &mut all);
        }
        all
    };
    let before = look();
    output(&mut command());
    output(command().arg("--json"));
    assert_eq!(before, look());
}

#[tokio::test(flavor = "multi_thread")]
async fn doctor_changes_nothing() {
    let mac = Fresh::new();
    let ssh = PathBuf::from("/etc/ssh");
    let state_dir = mac.home().join(".jack-pilot");
    let agents = mac.home().join("Library/LaunchAgents");
    // What is not there is not there afterwards either.
    let folders = [state_dir.clone(), agents, ssh.clone()];
    changes_nothing(&folders, || mac.doctor());
    assert!(!state_dir.exists());

    let mut setup = Setup::new(json!([])).await;
    let state_dir = setup.root.join("state");
    let agents = setup.root.join("alex/Library/LaunchAgents");
    std::fs::create_dir_all(&agents).unwrap();
    std::fs::write(agents.join("dev.example.other.plist"), "<plist/>").unwrap();
    let folders = [
        state_dir.clone(),
        agents,
        ssh,
        setup.root.join("alex/.jack"),
    ];
    // The last thing that a daemon writes after its start.
    eventually("the logs are looked through", || {
        state_dir.join("cleaning.json").exists().then_some(())
    });
    changes_nothing(&folders, || doctor_of(&setup));
    setup.kill_daemon();
    // What a killed daemon leaves stays where it is: only a start removes it.
    std::fs::write(state_dir.join("devices.tmp4242"), "half").unwrap();
    changes_nothing(&folders, || doctor_of(&setup));

    // Neither is what is wrong repaired.
    mode(&state_dir, 0o755);
    changes_nothing(&folders, || doctor_of(&setup));
    let found = checks(&mut doctor_of(&setup));
    for id in ["key", "projects", "devices"] {
        assert_eq!(state(&found, id), "attention", "{id}: {found:?}");
    }
}

#[test]
fn doctor_shows_no_secret_in_either_format() {
    let mac = Fresh::new();
    let home = mac.root.join("Qx7vJd-user");
    let above = mac.root.join("Zk3pWm-parent");
    let shop = above.join("shop");
    std::fs::create_dir_all(&shop).unwrap();
    trust(&home, &[shop.clone(), "/Hs6nRt-trusted".into()]);
    let settings = json!({ "token": "Vb2kLc-jack-setting" }).to_string();
    std::fs::write(home.join(".jack/settings.json"), settings).unwrap();

    let dir = mac.projects(&home, vec![shop]);
    let state_of_dir = State::open(&dir).unwrap();
    let key = Fingerprint([0xc5; 32]);
    let device = Device::new(key, "Nw8dFy-device".into(), "Gm4sQa-person".into());
    state_of_dir.devices().add(device).unwrap();
    drop(state_of_dir);
    for (name, secret) in [
        ("identity.key", "Ty9hBv-private-key"),
        ("identity.crt", "Lp5cXn-crt-body"),
        ("pairing.txt", "jackpilot:pair?Rd1gKw-pairing-code"),
        ("model.json", "Uw7eDc-kept-llm-values"),
    ] {
        std::fs::write(dir.join(name), secret).unwrap();
        mode(&dir.join(name), 0o600);
    }
    // A version that names the home folder, further on than the text is cut.
    let jack = mac.root.join("bin/jack");
    script(&jack, &format!("echo 'jack 1.0 {}/x'", home.display()));
    // The first start of a new file takes longest, and the built program does not wait long.
    assert!(Command::new(&jack).status().unwrap().success());

    let env = [
        ("JACK_BASE_URL", "http://Fe0aUi-model-server"),
        ("JACK_API_KEY", "Jo2tMz-api-key"),
        ("JACK_MODEL", "Ck6yPs-model-name"),
    ];
    let command = || {
        let mut command = mac.doctor();
        command.env("HOME", &home).envs(env);
        command
    };
    let library = || {
        let mut setup = mac.library(&env);
        setup.state = dir.clone();
        setup.home = Some(home.clone());
        setup.agents = home.join("Library/LaunchAgents");
        setup
    };
    // Each file was looked at.
    let found = found(library());
    assert_eq!(text(&found, "jack"), "Found jack 1.0 ~/x.");
    assert_eq!(
        text(&found, "projects"),
        "1 project folder is listed: shop."
    );
    assert_eq!(state(&found, "key"), "ok");
    assert_eq!(text(&found, "devices"), "1 device is paired.");

    let secrets = [
        "Qx7vJd-user",
        "Zk3pWm-parent",
        "Hs6nRt-trusted",
        "Vb2kLc-jack-setting",
        "Nw8dFy-device",
        "Gm4sQa-person",
        "Ty9hBv-private-key",
        "Lp5cXn-crt-body",
        "Rd1gKw-pairing-code",
        "Uw7eDc-kept-llm-values",
        "Fe0aUi-model-server",
        "Jo2tMz-api-key",
        "Ck6yPs-model-name",
        &key.to_string(),
        &key.short(),
        above.to_str().unwrap(),
        home.to_str().unwrap(),
    ]
    .map(String::from);
    let report = doctor::report(&mut library());
    let json = output(command().arg("--json")) + &report.json().unwrap();
    let plain = output(&mut command()) + &report.text();
    for secret in &secrets {
        let chars: Vec<char> = secret.chars().collect();
        for part in chars.windows(8) {
            let part: String = part.iter().collect();
            assert!(!json.contains(&part), "{part:?} of {secret}: {json}");
            assert!(!plain.contains(&part), "{part:?} of {secret}: {plain}");
        }
    }
}

#[test]
fn doctor_shows_names_of_projects_and_no_paths() {
    let mac = Fresh::new();
    let home = mac.home();
    let folders = [
        home.join("work/shop"),
        home.join("old/shop"),
        mac.root.join("srv/docs"),
        home.join("untrusted"),
    ];
    for folder in &folders {
        std::fs::create_dir_all(folder).unwrap();
    }
    trust(&home, &folders[..3]);
    // A second way to the first one, which is one project all the same.
    symlink(&folders[0], mac.root.join("link")).unwrap();
    let gone = mac.root.join("disk/login-fix");
    let mut listed = folders.to_vec();
    listed.extend([mac.root.join("link"), gone.clone()]);
    let dir = mac.projects(&home, listed);

    let found = checks(&mut mac.doctor());
    assert_eq!(state(&found, "projects"), "attention");
    assert_eq!(
        text(&found, "projects"),
        "5 project folders are listed; missing: login-fix; not trusted by Jack: untrusted."
    );
    let next = found["projects"]["next"].as_str().unwrap();
    assert!(next.contains("Start `jack` once"), "{next}");
    assert!(
        next.contains("out of the list with `jack-pilot setup`"),
        "{next}"
    );
    for format in [&["--json"][..], &[]] {
        let shown = output(mac.doctor().args(format));
        for path in [&mac.root, &home, &dir] {
            assert!(!shown.contains(path.to_str().unwrap()), "{shown}");
        }
    }

    // All of them there and trusted: the names that tell them apart.
    std::fs::create_dir_all(&gone).unwrap();
    trust(&home, &[&folders[..], &[gone]].concat());
    let found = checks(&mut mac.doctor());
    assert_eq!(state(&found, "projects"), "ok");
    assert_eq!(
        text(&found, "projects"),
        "5 project folders are listed: work/shop, old/shop, docs, untrusted, login-fix."
    );
}

#[test]
fn doctor_never_advises_to_trust_a_home_folder() {
    let mac = Fresh::new();
    let home = mac.home();
    let shop = mac.root.join("srv/shop");
    std::fs::create_dir_all(&shop).unwrap();
    trust(&home, std::slice::from_ref(&shop));
    let cases = [
        (vec![home.clone()], "~"),
        (vec![mac.root.clone()], ""),
        (vec![shop, home.clone()], "~"),
        // Above every home folder on this Mac, the second one only by way of a firmlink.
        (vec!["/".into()], "/"),
        (vec!["/System/Volumes/Data".into()], "Data"),
    ];
    for (listed, name) in cases {
        mac.projects(&home, listed);
        let found = checks(&mut mac.doctor());
        assert_eq!(state(&found, "projects"), "attention");
        let said = text(&found, "projects");
        assert!(said.contains("cannot be a project"), "{said}");
        assert!(said.ends_with(&format!("{name}.")), "{said}");
        assert!(!said.contains("not trusted"), "{said}");
        assert!(!said.contains(mac.root.to_str().unwrap()), "{said}");
        let next = found["projects"]["next"].as_str().unwrap();
        assert!(!next.contains("trust"), "{next}");
        assert!(next.contains("folders inside it"), "{next}");
    }
}

#[test]
fn doctor_points_to_the_setup_for_what_it_does() {
    let mac = Fresh::new();
    let home = mac.home();
    mac.projects(&home, Vec::new());
    let found = checks(&mut mac.doctor());
    let next = found["projects"]["next"].as_str().unwrap();
    assert!(next.contains("`jack-pilot setup`"), "{next}");

    // By its second path, trust would not help: Jack writes down the first one.
    let shop = home.join("shop");
    std::fs::create_dir(&shop).unwrap();
    let second = Path::new("/System/Volumes/Data").join(shop.strip_prefix("/").unwrap());
    assert!(second.is_dir(), "{}", second.display());
    trust(&home, &[shop]);
    mac.projects(&home, vec![second]);
    let found = checks(&mut mac.doctor());
    assert!(text(&found, "projects").contains("not trusted by Jack: shop"));
    let next = found["projects"]["next"].as_str().unwrap();
    assert!(
        next.contains("only by another path: `jack-pilot setup`"),
        "{next}"
    );
    assert!(!next.contains("Start `jack`"), "{next}");

    let mut setup = mac.library(&[]);
    setup.pmset = mac.root.join("bin/pmset");
    script(&setup.pmset, "printf 'AC Power:\\n sleep 1\\n'");
    let found = doctor::report(&mut setup);
    let sleep = found.checks.iter().find(|c| c.id == "sleep").unwrap();
    let next = sleep.next.as_deref().unwrap();
    assert!(next.contains("`jack-pilot setup`"), "{next}");
}

#[test]
fn doctor_push_says_what_is_wrong_without_the_token() {
    let mac = Fresh::new();
    let dir = mac.projects(&mac.home(), Vec::new());
    let ntfy = Ntfy::open();
    let configure = |push: Value| {
        let config = json!({ "version": 1, "push": push });
        std::fs::write(dir.join("config.json"), config.to_string()).unwrap();
    };
    let file = dir.join("push-token");
    let write_token = |token: &str| {
        std::fs::write(&file, token).unwrap();
        mode(&file, 0o600);
    };
    // Every answer is looked at: nothing of what is secret or tells where somebody works is in one.
    let look = || {
        let found = found(mac.library(&[]));
        let all = json!(found).to_string();
        let port = ntfy.port.to_string();
        for hidden in [
            TOKEN,
            "tk_",
            "ntfy.example",
            &port,
            mac.root.to_str().unwrap(),
        ] {
            assert!(!all.contains(hidden), "{hidden} in {all}");
        }
        for request in ntfy.requests() {
            assert!(!all.contains(request.topic()), "{all}");
        }
        let next = found["push"].get("next").map(|n| n.as_str().unwrap());
        let next = next.unwrap_or_default().to_string();
        (state(&found, "push"), text(&found, "push"), next)
    };

    let (is, said, _) = look();
    assert_eq!(is, "not_needed", "{said}");
    // A token alone is no push.
    write_token(TOKEN);
    assert_eq!(look().0, "not_needed");

    let good = json!({ "server": ntfy.origin() });
    configure(good.clone());
    for status in [200, 507] {
        ntfy.next([Answer::Status(status)]);
        let (is, said, _) = look();
        assert_eq!(is, "ok", "{said}");
        assert!(said.contains("only the server and the token"), "{said}");
        assert!(said.contains("not a phone"), "{said}");
    }
    let sent = ntfy.requests();
    assert_eq!(sent.len(), 2, "one message for each report");
    assert_ne!(sent[0].topic(), sent[1].topic());

    let attention = |what: &str, says: &str, does: &str| {
        let (is, said, next) = look();
        assert_eq!(is, "attention", "{what}: {said}");
        assert!(said.contains(says), "{what}: {said}");
        assert!(next.contains(does), "{what}: {next}");
    };
    for status in [401, 403] {
        ntfy.next([Answer::Status(status)]);
        attention(
            "refused",
            "does not take the access token",
            "begin with `up`",
        );
    }
    for (answer, says) in [
        (Answer::Status(404), "may not be an ntfy server"),
        (Answer::Status(500), "status 500"),
        (Answer::Raw("hello\r\n\r\n".into()), "could not talk"),
    ] {
        ntfy.next([answer]);
        attention(says, says, "this Mac reaches it");
    }

    // From here on nothing is sent.
    let before = ntfy.connections();
    write_token("two words");
    attention("no token", "can't be an access token", "`jack-pilot setup`");
    write_token(TOKEN);
    mode(&file, 0o644);
    attention("open to others", "not a file of yours", "chmod 600");
    std::fs::remove_file(&file).unwrap();
    symlink(mac.root.join("elsewhere"), &file).unwrap();
    attention("a link", "not a file of yours", "chmod 600");
    std::fs::remove_file(&file).unwrap();
    attention("no file", "no file push-token", "`jack-pilot setup`");
    write_token(TOKEN);

    let public = ["ntfy", "sh"].join(".");
    let by_hand = "Correct the part `push`";
    for (push, says) in [
        (json!({ "server": "http://ntfy.example.internal" }), "http"),
        (
            json!({ "server": format!("https://{public}") }),
            "your own server",
        ),
        (
            json!({ "server": format!("https://{TOKEN}@ntfy.example.internal") }),
            "user name",
        ),
        (
            json!({ "server": ntfy.origin(), "token": TOKEN }),
            "nothing else",
        ),
        (json!(TOKEN), "needs a `server`"),
    ] {
        configure(push);
        attention(says, says, by_hand);
    }
    let ca_file = mac.root.join("ca.pem");
    configure(json!({ "server": "https://ntfy.example.internal", "ca_file": ca_file }));
    attention("no CA file", "`ca_file`", "PEM file");
    assert_eq!(ntfy.connections(), before);

    std::fs::write(dir.join("config.json"), "{").unwrap();
    attention("a damaged config", "could not be checked", "config.json");
}

#[test]
fn doctor_blames_the_folder_that_is_open_to_others() {
    let mac = Fresh::new();
    let dir = mac.projects(&mac.home(), Vec::new());
    mode(&dir, 0o755);
    let found = checks(&mut mac.doctor());
    for id in ["projects", "vpn"] {
        assert_eq!(state(&found, id), "attention", "{id}");
        assert_eq!(text(&found, id), text(&found, "key"), "{id}");
        assert_eq!(found[id]["next"], found["key"]["next"], "{id}");
    }

    // A config that is at fault itself is still named.
    mode(&dir, 0o700);
    std::fs::write(dir.join("config.json"), "{").unwrap();
    let found = checks(&mut mac.doctor());
    for id in ["projects", "vpn"] {
        let next = found[id]["next"].as_str().unwrap();
        assert!(next.contains("config.json"), "{id}: {next}");
    }
}

/// The report with other programs in place of the system's, and nothing of the owner's Mac.
fn setup_with(mac: &Fresh, program: &Path, limit: u64) -> doctor::Setup {
    let mut setup = doctor::Setup::real(mac.home().join(".jack-pilot")).unwrap();
    setup.home = Some(mac.home());
    setup.agents = mac.home().join("Library/LaunchAgents");
    setup.ssh_file = mac.root.join("no-ssh-file");
    for slot in [
        &mut setup.sw_vers,
        &mut setup.fdesetup,
        &mut setup.pmset,
        &mut setup.launchctl,
        &mut setup.plutil,
    ] {
        *slot = program.into();
    }
    setup.jack = Some(program.into());
    setup.limit = Duration::from_secs(limit);
    setup
}

/// A `jack` that takes longer than the built program waits, as a new one does on a busy Mac.
#[test]
fn doctor_tests_do_not_depend_on_the_load() {
    let mac = Fresh::new();
    let jack = mac.root.join("bin/jack");
    script(&jack, "/bin/sleep 6\necho 'jack 1.2.3'");
    let (built, all) = thread::scope(|scope| {
        let built = scope.spawn(|| checks(&mut mac.doctor()));
        let all = found(mac.library(&MODEL));
        (built.join().unwrap(), all)
    });
    assert_eq!(text(&all, "jack"), "Found jack 1.2.3.");
    // Nobody can ask the built program for what depends on the time.
    for id in TIMED {
        assert!(!built.contains_key(id), "{id}");
    }
    assert_eq!(built.len() + TIMED.len(), IDS.len());
}

#[test]
fn doctor_a_program_that_hangs_ends_in_time() {
    let mac = Fresh::new();
    let hangs = mac.root.join("bin/jack");
    // A child of its own, which holds the pipes too.
    script(&hangs, "/bin/sleep 1000\n:");
    // The real program, with the real limit, which is what this is about.
    let (done, ended) = mpsc::channel();
    let mut command = mac.doctor();
    thread::spawn(move || done.send(all_checks(&output(command.arg("--json")))));
    let found = ended.recv_timeout(PATIENCE).expect("it does not end");
    assert_eq!(text(&found, "jack"), "This could not be checked.");
    assert_eq!(state(&found, "jack"), "attention");
    assert_eq!(state(&found, "devices"), "attention");

    // Every program of the system hangs, or says more than anybody reads, or fails.
    let endless = mac.root.join("bin/endless");
    script(&endless, "exec /usr/bin/yes");
    let fails = mac.root.join("bin/fails");
    script(&fails, "echo 'FileVault is On.'\nexit 1");
    let nobody = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    // The one that fails gets the time, so that it is not the limit that ends it.
    for (program, limit) in [(&hangs, 1), (&endless, 1), (&fails, 30)] {
        let mut setup = setup_with(&mac, program, limit);
        setup.ssh = nobody.local_addr().unwrap();
        let (done, ended) = mpsc::channel();
        thread::spawn(move || done.send(doctor::report(&mut setup)));
        let report = ended.recv_timeout(PATIENCE).expect("it does not end");

        let ids: Vec<_> = report.checks.iter().map(|c| c.id).collect();
        assert_eq!(ids, IDS);
        let check = |id| report.checks.iter().find(|c| c.id == id).unwrap();
        for id in ["macos", "filevault", "sleep"] {
            assert_eq!(check(id).state, Outcome::Attention, "{id}");
            assert_eq!(check(id).text, "This could not be checked.", "{id}");
        }
        // `yes` answers `--version` with a line.
        if program != &endless {
            assert_eq!(check("jack").text, "This could not be checked.");
        }
        let daemon = &check("daemon").text;
        assert!(daemon.contains("could not be checked"), "{daemon}");
    }
}
