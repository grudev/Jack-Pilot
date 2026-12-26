//! `jack-pilot doctor`: the built program with a home folder of its own, and the report with other programs in
//! place of the system's.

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

use common::{eventually, Setup, DAEMON, PATIENCE};
use jack_pilot::devices::Device;
use jack_pilot::doctor::{self, Outcome};
use jack_pilot::state::{State, NO_BACKUP_MARK};
use jack_pilot_proto::Fingerprint;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const IDS: [&str; 12] = [
    "macos",
    "jack",
    "model_settings",
    "key",
    "projects",
    "daemon",
    "listening",
    "devices",
    "filevault",
    "vpn",
    "remote_login",
    "sleep",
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

/// The checks of the JSON form, by their ids, with what holds for every report.
fn checks(command: &mut Command) -> Checks {
    let report: Value = serde_json::from_str(&output(command.arg("--json"))).unwrap();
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

#[test]
fn doctor_works_with_nothing_set_up() {
    let mac = Fresh::new();
    let found = checks(&mut mac.doctor());
    for id in [
        "jack",
        "model_settings",
        "key",
        "projects",
        "daemon",
        "devices",
    ] {
        assert_eq!(state(&found, id), "attention", "{id}");
    }
    assert!(text(&found, "model_settings").contains("JACK_BASE_URL and JACK_MODEL"));
    assert_eq!(state(&found, "listening"), "not_needed");

    // With Jack and its settings, the first thing to do is to start the daemon once.
    script(&mac.root.join("bin/jack"), "echo 'jack 1.2.3'");
    let mut command = mac.doctor();
    command.env("JACK_BASE_URL", "http://192.0.2.10");
    command.env("JACK_MODEL", "example");
    let found = checks(&mut command);
    assert_eq!(state(&found, "jack"), "ok");
    assert_eq!(text(&found, "jack"), "Found jack 1.2.3.");
    assert_eq!(state(&found, "model_settings"), "ok");
    let first = IDS.iter().find(|id| found[**id].get("next").is_some());
    // The checks before it can only speak of the system.
    assert_eq!(first, Some(&"key"), "{found:?}");
    let next = found["key"]["next"].as_str().unwrap();
    assert!(next.contains("jack-pilot run"), "{next}");

    // Only spaces are no value.
    let mut command = mac.doctor();
    command
        .env("JACK_BASE_URL", "  ")
        .env("JACK_MODEL", "example");
    let found = checks(&mut command);
    assert!(text(&found, "model_settings").starts_with("Missing here: JACK_BASE_URL;"));

    let shown = output(&mut mac.doctor());
    for line in ["Jack: ok", "Daemon: needs attention", "  Next: "] {
        assert!(shown.contains(line), "{shown}");
    }
    assert!(shown.contains("Listening addresses: not needed"), "{shown}");
    assert!(!shown.contains('\u{1b}'), "{shown}");
    assert!(!mac.home().join(".jack-pilot").exists());
    assert!(!mac.home().join("Library").exists());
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

    let found = checks(&mut doctor_of(&setup));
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
    let found = checks(&mut doctor_of(&setup));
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
    ] {
        std::fs::write(dir.join(name), secret).unwrap();
        mode(&dir.join(name), 0o600);
    }
    // A version that names the home folder, further on than the text is cut.
    script(&mac.root.join("bin/jack"), "echo \"jack 1.0 $HOME/x\"");

    let command = || {
        let mut command = mac.doctor();
        command
            .env("HOME", &home)
            .env("JACK_BASE_URL", "http://Fe0aUi-model-server")
            .env("JACK_API_KEY", "Jo2tMz-api-key")
            .env("JACK_MODEL", "Ck6yPs-model-name");
        command
    };
    // Each file was looked at.
    let found = checks(&mut command());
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
        "Fe0aUi-model-server",
        "Jo2tMz-api-key",
        "Ck6yPs-model-name",
        &key.to_string(),
        &key.short(),
        above.to_str().unwrap(),
        home.to_str().unwrap(),
    ]
    .map(String::from);
    let json = output(command().arg("--json"));
    let plain = output(&mut command());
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

#[test]
fn doctor_a_program_that_hangs_ends_in_time() {
    let mac = Fresh::new();
    let hangs = mac.root.join("bin/jack");
    // A child of its own, which holds the pipes too.
    script(&hangs, "/bin/sleep 1000\n:");
    // The real program, with the real limit.
    let (done, ended) = mpsc::channel();
    let mut command = mac.doctor();
    thread::spawn(move || done.send(checks(&mut command)));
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
