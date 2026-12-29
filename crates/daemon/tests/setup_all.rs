//! All steps of `jack-pilot setup` together on one pretend Mac, and stopped at every point, as Ctrl-C could.
//!
//! The Mac is the one of `common/ssh.rs`, with the pretend launchd of `common/service.rs`. Its daemon is a stand-in
//! that knows no device test. So the last step pairs a device, and the answer to "Try again?" is no.
//!
//! What is left out, in each round:
//! - a stop at a point where the Mac is as it was at the point before. It would leave the same Mac.
//! - on the Mac with an older agent, each stop of a kind that was there before in the same round. Two are of one kind if
//!   the same was just done, and launchd has the daemon or not, the note of its stop is there or not, and the copy of
//!   the older agent is there or not, in both. So of the changes of `config.json` in the undo only the first is tried,
//!   and few of the commands for SSH and of the writes of the record. On the Mac without an older agent none is left out.
//!
//! And of the stops with another run of the setup, only each seventh is tried: the tests of the single steps try them
//! all.

mod common;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsString;
use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};
use std::rc::Rc;
use std::sync::{Arc, Condvar, LazyLock, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Result;
use common::ntfy::{Ntfy, TOKEN};
use common::service::{mode, private_state, program, Launchd, ENDS, LAUNCHCTL, STAND_IN, TMUTIL};
use common::ssh::{usual, Ended, Mac, Stopped, NEW};
use common::{eventually, folders::trust_workspace};
use jack_pilot::net::Present;
use jack_pilot::service::launchd::{Agent, Status};
use jack_pilot::setup::{
    self, Folders, Outside, PairDevice, Place, Programs, ProjectFolders, PushServer, Service,
    Sleep, Ssh, Step, System, WireGuard,
};
use jack_pilot_proto::Fingerprint;
use serde_json::{json, Value as Json};
use tempfile::TempDir;

/// Invented model settings, a key in the plist of the older agent, and the token for push. None may be said or
/// written elsewhere.
const SECRETS: [&str; 6] = [
    "url-of-the-model",
    "name-of-the-model",
    "key-of-the-model",
    "provider-of-the-model",
    "key-of-the-older-agent",
    TOKEN,
];
/// What a change of each step looks like. A run without one of them has not done everything.
const NEEDED: [&str; 10] = [
    "ask Do you know this key",
    "point after the change of config.json",
    "root /bin/mv|",
    "after pmset",
    "after trust",
    "after the token was typed",
    "point after the model settings are saved",
    "point after the copy of the program got its name",
    "point after the agent is installed",
    "pair",
];
/// How the undo ends if it left nothing.
const NOTHING: [&str; 2] = [
    "Nothing that the setup changed is left to undo.",
    "There is nothing to undo",
];

/// At most so many pretend Macs at a time in all tests of this file.
const MACS: usize = 3;
static FREE: (Mutex<usize>, Condvar) = (Mutex::new(MACS), Condvar::new());

struct Turn;

impl Turn {
    fn wait() -> Self {
        let mut free = FREE.0.lock().unwrap_or_else(PoisonError::into_inner);
        while *free == 0 {
            free = FREE.1.wait(free).unwrap_or_else(PoisonError::into_inner);
        }
        *free -= 1;
        Self
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        *FREE.0.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        FREE.1.notify_one();
    }
}

/// The programs of all pretend Macs, until the last of these Macs is gone.
static PROGRAMS: Mutex<Weak<TempDir>> = Mutex::new(Weak::new());

/// macOS checks each new file at its first start, and that takes longer than all the rest of a run. So each Mac has
/// links to the same files. Nothing may write to one of them.
fn shared_programs() -> Arc<TempDir> {
    let mut shared = PROGRAMS.lock().unwrap_or_else(PoisonError::into_inner);
    if let Some(there) = shared.upgrade() {
        return there;
    }
    let new = Arc::new(tempfile::tempdir().unwrap());
    // One that finds the folder locked for 2 s ends, and launchd starts it again until it gets the lock. This one
    // waits for the lock without a limit.
    let daemon = STAND_IN.replace("fcntl.LOCK_EX | fcntl.LOCK_NB", "fcntl.LOCK_EX");
    assert_ne!(daemon, STAND_IN);
    for (name, script) in [
        ("jack", ENDS),
        ("tmutil", TMUTIL),
        ("launchctl", LAUNCHCTL),
        ("jack-pilot", &daemon),
    ] {
        program(&new.path().join(name), Some(script));
    }
    *shared = Arc::downgrade(&new);
    new
}

/// One push server for all pretend Macs. It takes every message.
static NTFY: LazyLock<Ntfy> = LazyLock::new(Ntfy::open);

#[derive(Clone)]
struct Outer {
    ssh: Mac,
    root: PathBuf,
    /// The minutes until it sleeps on power.
    power: Rc<Cell<i64>>,
}

fn words(command: &Command) -> Vec<String> {
    let words = std::iter::once(command.get_program()).chain(command.get_args());
    words.map(|w| w.to_str().unwrap().to_string()).collect()
}

fn printed(text: &str) -> Output {
    Output {
        status: ExitStatus::from_raw(0),
        stdout: text.into(),
        stderr: Vec::new(),
    }
}

impl Outer {
    /// For the pretend system part of launchd, which knows its program by another name.
    fn for_the_system(&self, words: &[String]) -> Command {
        let ours = self.root.join("tools/launchctl");
        let named = words.iter().map(|word| {
            if Path::new(word) == ours {
                "/pretend/launchctl"
            } else {
                word
            }
        });
        let mut named = named.map(OsString::from);
        let mut command = Command::new(named.next().unwrap());
        command.args(named);
        command
    }
}

impl Outside for Outer {
    fn say(&mut self, text: &str) -> Result<()> {
        self.ssh.say(text)
    }

    fn ask(&mut self, question: &str) -> Result<Option<String>> {
        self.ssh.ask(question)
    }

    fn ask_unseen(&mut self, question: &str) -> Result<Option<String>> {
        self.ssh.moment(&format!("ask {question}"));
        self.ssh.moment("after the token was typed");
        Ok(Some(format!("{TOKEN}\n")))
    }

    fn run(&mut self, command: Command, limit: Duration) -> Result<Output> {
        let words = words(&command);
        for (name, value) in command.get_envs() {
            let value = value.unwrap_or_default().to_string_lossy();
            assert!(!SECRETS.iter().any(|s| value.contains(s)), "{name:?}");
        }
        let args: Vec<_> = words[1..].iter().map(String::as_str).collect();
        let said = match (words[0].as_str(), &args[..]) {
            ("/pretend/sw_vers", _) => "26.1\n".into(),
            ("/pretend/fdesetup", _) => "FileVault is On.\n".into(),
            ("/pretend/socketfilterfw", _) => "Firewall is enabled. (State = 1)\n".into(),
            ("/pretend/ping", _) => String::new(),
            ("/pretend/sysctl", ["-n", "kern.bootsessionuuid"]) => {
                format!("{}\n", self.ssh.world.borrow().boot)
            }
            ("/pretend/pmset", ["-g", "custom"]) => {
                let power = self.power.get();
                format!("Battery Power:\n sleep 1\nAC Power:\n sleep {power}\n")
            }
            (jack, ["--trust-workspace"]) if Path::new(jack) == self.root.join("tools/jack") => {
                self.ssh.moment("before trust");
                trust_workspace(&command);
                self.ssh.moment("after trust");
                String::new()
            }
            _ => {
                let command = self.for_the_system(&words);
                return Outside::run(&mut self.ssh, command, limit);
            }
        };
        Ok(printed(&said))
    }

    fn run_here(&mut self, command: Command) -> Result<ExitStatus> {
        let words = words(&command);
        if words[2] == "/pretend/pmset" {
            assert_eq!(words[3..5], ["-c", "sleep"]);
            self.ssh.moment("before pmset");
            self.power.set(words[5].parse()?);
            self.ssh.moment("after pmset");
            return Ok(ExitStatus::from_raw(0));
        }
        let command = self.for_the_system(&words);
        self.ssh.run_here(command)
    }

    fn answers(&mut self, addr: SocketAddr, limit: Duration) -> bool {
        // The addresses of the daemon are invented.
        addr.port() != 22 || Outside::answers(&mut self.ssh, addr, limit)
    }

    fn addresses(&mut self) -> Result<Vec<Present>> {
        self.ssh.addresses()
    }

    /// As the real terminal does it.
    fn agent(&mut self, named: &Agent) -> Result<Option<(Agent, Status)>> {
        let status = named.status()?;
        if status == Status::NotInstalled {
            return Ok(None);
        }
        let (launchctl, plutil) = (named.launchctl.clone(), named.plutil.clone());
        let agent = Agent::installed(&named.label, named.folder.clone(), launchctl, plutil)?;
        Ok(Some((agent, status)))
    }

    fn stop_agent(&mut self, agent: &Agent) -> Result<()> {
        self.ssh.moment("before the stop of the daemon");
        let stopped = agent.stop();
        self.ssh.moment("after the stop of the daemon");
        stopped
    }

    fn start_agent(&mut self, agent: &Agent) -> Result<()> {
        self.ssh.moment("before the start of the daemon");
        let started = agent.start();
        self.ssh.moment("after the start of the daemon");
        started
    }

    fn now(&mut self) -> SystemTime {
        self.ssh.now()
    }

    fn wait(&mut self, time: Duration) {
        // The way back counts pretend seconds, and the daemon needs real time.
        if time == Duration::from_secs(1) {
            self.ssh.wait(time);
            return;
        }
        // All of these are for a daemon that was just started, so they end as soon as it answers.
        let end = Instant::now() + time;
        let socket = self.root.join("state/admin.sock");
        while Instant::now() < end && UnixStream::connect(&socket).is_err() {
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn point(&mut self, what: &str) {
        self.ssh.point(what);
    }

    fn account(&mut self) -> Result<(String, u32)> {
        self.ssh.account()
    }

    fn networks(&mut self) -> Result<Vec<(Present, u8)>> {
        self.ssh.networks()
    }

    fn own_program(&mut self) -> Result<PathBuf> {
        self.ssh.own_program()
    }

    fn parent(&mut self) -> Result<i32> {
        self.ssh.parent()
    }

    fn process(&mut self, pid: i32) -> Result<(i32, PathBuf, SystemTime)> {
        self.ssh.process(pid)
    }

    fn ssh_connection(&mut self) -> Result<Option<OsString>> {
        self.ssh.ssh_connection()
    }

    /// The list is the daemon's, but this one keeps none.
    fn pair(&mut self, state: &Path) -> Result<Fingerprint> {
        self.ssh.moment("pair");
        let device = Fingerprint([7; 32]);
        let list = json!({"version": 1, "devices": [{
            "fingerprint": device.to_string(), "name": "phone", "paired_at": 1, "paired_by": "dev",
            "last_seen": null
        }]});
        let path = state.join("devices.json");
        std::fs::write(&path, list.to_string())?;
        mode(&path, 0o600);
        self.ssh.moment("after the pairing");
        Ok(device)
    }
}

/// A Mac for all steps, with a folder for the projects and a Jack.
struct World {
    /// The first field, because fields are dropped in this order: it ends before `outer` deletes the folder in which
    /// it writes.
    _launchd: Launchd,
    outer: Outer,
    folders: Folders,
    programs: Programs,
    /// What the person answers to "... all the same?", and whether the copy of the older agent can go.
    writes_over: Rc<Cell<bool>>,
    /// Whether the folder was typed in this run.
    typed: Rc<Cell<bool>>,
    _programs: Arc<TempDir>,
    _turn: Turn,
}

/// The files with their rights, the sleep setting, and whether launchd has the way back.
type State = (BTreeMap<PathBuf, (u32, Option<Vec<u8>>)>, i64, bool);

/// Everything that the setup can change.
#[derive(Clone, Debug, PartialEq)]
struct Picture {
    ssh: Vec<String>,
    power: i64,
    trusted: Json,
    projects: Json,
    listen: Json,
    push: Json,
    agents: Vec<(String, String)>,
    /// Whether launchd has the daemon.
    runs: bool,
    /// The names in the state folder, without those that a daemon and an unused record leave.
    own: Vec<String>,
}

const PLAIN: [&str; 7] = [
    "admin.sock",
    "audit.log",
    "config.json",
    "daemon.log",
    "devices.json",
    "setup.json",
    "setup.lock",
];

/// What was just done, without what differs each time: the text of a sentence, and the folder of a file.
fn kind_of(event: &str) -> String {
    if event.starts_with("say ") {
        return "say".into();
    }
    match event.split_once(" /") {
        Some((done, path)) => format!("{done} {}", path.rsplit('/').next().unwrap()),
        None => event.into(),
    }
}

fn json_of(path: &Path) -> Json {
    let bytes = std::fs::read(path).unwrap_or_default();
    serde_json::from_slice(&bytes).unwrap_or_default()
}

impl World {
    /// With an agent on the same state folder that somebody made by hand, or without one.
    fn new(older: bool) -> Self {
        let turn = Turn::wait();
        let ssh = Mac::at_its_real_path();
        let root: PathBuf = ssh.path("").components().collect();
        // The program takes some paths as they really are. So each path has only one name here, whoever says it.
        assert_eq!(root, root.canonicalize().unwrap());
        for folder in ["agents", "tools", "home/.jack", "home/shop-api", "older"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        std::fs::remove_file(root.join("state/config.json")).unwrap();
        private_state(&root.join("state"));
        let programs = shared_programs();
        for path in [
            "tools/jack",
            "tools/tmutil",
            "tools/launchctl",
            "jack-pilot",
            "older/jack-pilot",
        ] {
            let name = Path::new(path).file_name().unwrap();
            std::fs::hard_link(programs.path().join(name), root.join(path)).unwrap();
        }
        std::fs::write(root.join("listening"), "[\"10.77.0.10:47600\"]").unwrap();
        // Or the points would have other numbers in each run.
        Launchd::waits_for_the_daemon(&root.join("tools"));
        let launchd = Launchd::beside(&root.join("tools"));

        let (mut folders, mut names) = ssh.names();
        folders.label = "dev.jackpilot.test-pretend-all".into();
        folders.jack_config = root.join("home/.jack");
        names.launchctl = root.join("tools/launchctl");
        names.plutil = "/usr/bin/plutil".into();
        names.jack = Some(root.join("tools/jack"));
        let world = Self {
            outer: Outer {
                ssh,
                root,
                power: Rc::new(Cell::new(10)),
            },
            folders,
            programs: names,
            writes_over: Rc::new(Cell::new(true)),
            typed: Rc::default(),
            _launchd: launchd,
            _programs: programs,
            _turn: turn,
        };
        world.answers();
        if older {
            world.install_the_older_one();
        }
        world
    }

    fn answers(&self) {
        let (typed, writes_over) = (self.typed.clone(), self.writes_over.clone());
        let shop = self.outer.root.join("home/shop-api");
        let config = self.folders.state.join("config.json");
        self.outer.ssh.answers(move |question| {
            assert!(!question.starts_with("Press Enter when"), "{question}");
            let is = |start: &str| question.starts_with(start);
            let has = || {
                json_of(&config)["projects"]
                    .to_string()
                    .contains("shop-api")
            };
            let no = is("Try again?")
                || is("Change this list") && has()
                || question.contains("all the same?") && !writes_over.get()
                || question.starts_with("Delete this copy") && !writes_over.get();
            let answer = match question {
                _ if no => "n",
                _ if is("Change this list") => "y",
                _ if is("Full path of a folder") && !typed.replace(true) => shop.to_str().unwrap(),
                _ if is("Full path of a folder") => "",
                _ if is("Address of your ntfy server") => return Some(NTFY.origin()),
                _ => return usual(question),
            };
            Some(answer.into())
        });
    }

    fn install_the_older_one(&self) {
        let (label, state) = (&self.folders.label, self.folders.state.display());
        let older = self.outer.root.join("older/jack-pilot");
        let key = SECRETS[4];
        let text = format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<plist version=\"1.0\">\n<dict>\n\
             <key>Label</key><string>{label}</string>\n\
             <key>ProgramArguments</key><array><string>{}</string><string>run</string>\
             <string>--state</string><string>{state}</string></array>\n\
             <key>EnvironmentVariables</key><dict><key>JACK_API_KEY</key><string>{key}</string></dict>\n\
             <key>RunAtLoad</key><true/>\n<key>KeepAlive</key><true/>\n</dict>\n</plist>\n",
            older.display()
        );
        std::fs::write(self.plist(), text).unwrap();
        self.agent().start().unwrap();
        self.settles();
    }

    fn plist(&self) -> PathBuf {
        let name = format!("{}.plist", self.folders.label);
        self.folders.agents.join(name)
    }

    fn agent(&self) -> Agent {
        Agent::named(
            &self.folders.label,
            self.folders.agents.clone(),
            self.programs.launchctl.clone(),
            self.programs.plutil.clone(),
        )
    }

    /// Until a daemon that launchd has answers.
    fn settles(&self) {
        if self.runs() {
            let socket = self.folders.state.join("admin.sock");
            eventually("the daemon", || UnixStream::connect(&socket).ok());
        }
    }

    fn runs(&self) -> bool {
        self.outer.root.join("tools/loaded").exists()
    }

    /// In the order of the setup.
    fn steps(&self) -> Vec<Box<dyn Step>> {
        let root = &self.outer.root;
        let url = format!("http://{}.invalid", SECRETS[0]);
        let env = [
            ("JACK_BASE_URL", url.as_str()),
            ("JACK_MODEL", SECRETS[1]),
            ("JACK_API_KEY", SECRETS[2]),
            ("JACK_PROVIDER", SECRETS[3]),
        ];
        let env = env.map(|(name, value)| (name.into(), value.into()));
        let service = Service::pretend(
            root.join("jack-pilot"),
            root.join("tools/tmutil"),
            env.into(),
        );
        vec![
            Box::new(System::default()),
            Box::new(WireGuard),
            Box::new(Ssh),
            Box::new(Sleep),
            Box::new(ProjectFolders::default()),
            Box::new(PushServer::pretend(root.join("tools/tmutil"))),
            Box::new(service),
            Box::new(PairDevice::pretend(Duration::ZERO, Duration::ZERO)),
        ]
    }

    fn go(&self, undo: bool, stop_at: Option<usize>) -> Ended {
        let ssh = &self.outer.ssh;
        ssh.fresh(stop_at);
        self.typed.set(false);
        ssh.confirms_soon();
        let outside = Box::new(self.outer.clone());
        let mut place = Place::new(self.folders.clone(), self.programs.clone(), outside);
        let mut steps = self.steps();
        let ended = catch_unwind(AssertUnwindSafe(|| {
            if undo {
                setup::undo(&mut place, &mut steps)
            } else {
                setup::run(&mut place, &mut steps)
            }
        }));
        match ended {
            Ok(Ok(())) => Ended::Well,
            Ok(Err(e)) => Ended::Refused(format!("{e:#}")),
            Err(end) if end.is::<Stopped>() => Ended::Stopped,
            Err(end) => resume_unwind(end),
        }
    }

    fn run(&self) {
        assert_eq!(self.go(false, None), Ended::Well, "{}", self.said());
    }

    fn said(&self) -> String {
        self.outer.ssh.said()
    }

    /// Everything that a stop leaves here for the next run.
    fn state(&self) -> impl Fn(&Mac) -> State {
        let (root, power) = (self.outer.root.clone(), self.outer.power.clone());
        move |ssh| {
            let mut files = BTreeMap::new();
            let mut folders = vec![root.clone()];
            while let Some(folder) = folders.pop() {
                for entry in std::fs::read_dir(folder).unwrap() {
                    let path = entry.unwrap().path();
                    let name = path.strip_prefix(&root).unwrap();
                    // What the pretend programs note for themselves. `loaded` says whether launchd has the daemon.
                    let notes = ["starts", "way-back-with-the-pretend-clock"];
                    let of_tools = name.starts_with("tools") && !name.ends_with("loaded");
                    let Ok(meta) = path.symlink_metadata() else {
                        continue;
                    };
                    if of_tools && !meta.is_dir() || notes.iter().any(|note| name.ends_with(note)) {
                        continue;
                    }
                    let bytes = meta.is_file().then(|| std::fs::read(&path).ok()).flatten();
                    files.insert(name.to_path_buf(), (meta.permissions().mode(), bytes));
                    if meta.is_dir() {
                        folders.push(path);
                    }
                }
            }
            (files, power.get(), ssh.world.borrow().loaded)
        }
    }

    /// Runs to the end. Returns the points at which the Mac is another one than at the point before, by their
    /// numbers. With an older agent only the first one of each kind.
    fn points(&self, undo: bool, older: bool) -> Vec<(usize, String)> {
        let found = Rc::new(RefCell::new(Vec::new()));
        let (state, points) = (self.state(), found.clone());
        let (mut last, mut number, mut kinds) = (None, 0, BTreeSet::new());
        self.outer.ssh.watch(move |ssh, event| {
            number += 1;
            let now = state(ssh);
            if last.as_ref() == Some(&now) {
                return;
            }
            let has = |name: &str| now.0.contains_key(Path::new(name));
            let daemon = [
                "tools/loaded",
                "state/setup-stopped.json",
                "state/setup-agent-1.plist",
            ];
            let kind = (kind_of(event), daemon.map(has));
            if kinds.insert(kind) || !older {
                points.borrow_mut().push((number, event.to_string()));
            }
            last = Some(now);
        });
        assert_eq!(self.go(undo, None), Ended::Well, "{}", self.said());
        self.outer.ssh.watch(|_, _| ());
        found.take()
    }

    fn picture(&self) -> Picture {
        let state = &self.folders.state;
        let config = json_of(&state.join("config.json"));
        let or_none = |list: &Json| {
            if list.is_null() {
                json!([])
            } else {
                list.clone()
            }
        };
        let names = |folder: &Path| {
            let entries = std::fs::read_dir(folder).unwrap();
            let names = entries.map(|e| e.unwrap().file_name().into_string().unwrap());
            let mut names: Vec<_> = names.collect();
            names.sort();
            names
        };
        let agents = names(&self.folders.agents).into_iter().map(|name| {
            let text = std::fs::read_to_string(self.folders.agents.join(&name)).unwrap();
            (name, text)
        });
        let mut own = names(state);
        own.retain(|name| !PLAIN.contains(&name.as_str()));
        let ssh = self.outer.ssh.listing().into_iter();
        Picture {
            ssh: ssh
                .map(|(path, (mode, bytes))| {
                    let text = String::from_utf8_lossy(&bytes);
                    format!("{} {mode:o} {text}", path.display())
                })
                .collect(),
            power: self.outer.power.get(),
            trusted: or_none(&json_of(
                &self.folders.jack_config.join("trusted-workspaces.json"),
            )),
            projects: or_none(&config["projects"]),
            listen: or_none(&config["listen"]["addresses"]),
            push: config["push"].clone(),
            agents: agents.collect(),
            runs: self.runs(),
            own,
        }
    }

    /// Nothing invented as a secret is said or written, but in the files that are for it.
    fn assert_no_secret(&self) {
        for event in self.outer.ssh.events() {
            assert!(!SECRETS.iter().any(|s| event.contains(s)), "{event}");
        }
        let mut folders = vec![self.outer.root.clone()];
        while let Some(folder) = folders.pop() {
            for entry in std::fs::read_dir(folder).unwrap() {
                let path = entry.unwrap().path();
                let Ok(meta) = path.symlink_metadata() else {
                    continue;
                };
                if meta.is_dir() {
                    folders.push(path);
                } else if meta.is_file() {
                    let name = path.file_name().unwrap().to_str().unwrap();
                    let kept = ["model.json", "push-token"].contains(&name)
                        || name.starts_with("setup-agent-");
                    if kept {
                        assert_eq!(meta.permissions().mode() & 0o77, 0, "{name}");
                    }
                    // The stand-in notes in `starts` what it has read.
                    let text = std::fs::read(&path).unwrap_or_default();
                    let text = String::from_utf8_lossy(&text);
                    let clean = !SECRETS.iter().any(|s| text.contains(s));
                    let may_have = kept || name == "starts" || path == self.plist();
                    assert!(clean || may_have, "{}", path.display());
                }
            }
        }
    }

    /// The last run did something in each step.
    fn assert_all_steps(&self) {
        let events = self.outer.ssh.events();
        for needed in NEEDED {
            let has = events.iter().any(|event| event.starts_with(needed));
            assert!(has, "{needed}: {events:#?}");
        }
    }

    /// Everything is set up.
    fn assert_done(&self) {
        let now = self.picture();
        assert_eq!((now.power, now.runs), (0, true), "{now:?}");
        assert!(now.projects.to_string().contains("shop-api"), "{now:?}");
        assert_eq!(now.trusted.as_array().unwrap().len(), 1, "{now:?}");
        assert_eq!(now.listen, json!(["10.77.0.10"]));
        assert_eq!(self.outer.ssh.conf().as_deref(), Some(NEW));
        assert_eq!(now.push, json!({ "server": NTFY.origin() }));
        for kept in ["model.json", "push-token"] {
            assert!(now.own.contains(&kept.into()), "{now:?}");
        }
        assert!(!now.own.contains(&"setup-ssh".into()), "{now:?}");
        assert!(!now.own.contains(&"setup-stopped.json".into()), "{now:?}");
    }

    /// The command among what was shown that has this in it, as the administrator of the pretend Mac takes it.
    fn shown_command(&self, part: &str) -> Option<String> {
        let events = self.outer.ssh.events();
        let mut lines = events.iter().filter_map(|e| e.strip_prefix("say  "));
        let line = lines.find(|line| line.contains(part))?;
        Some(line.trim().into())
    }

    /// Everything is as it was before the setup, or the undo has said what isn't and what to do. That is done here
    /// too, and then all has to be as before. Returns whether something was left.
    fn assert_undone(&self, before: &Picture) -> bool {
        self.settles();
        let (now, said) = (self.picture(), self.said());
        assert!(!now.own.contains(&"setup-ssh".into()), "{said}");
        let mut rest = now.clone();
        rest.ssh.clone_from(&before.ssh);
        rest.runs = before.runs;
        rest.own.retain(|name| name != "setup-stopped.json");
        assert_eq!(rest, *before, "{said}");

        let ends_with_nothing = NOTHING.iter().any(|end| said.contains(end));
        let (off, files) = (now.runs != before.runs, now.ssh != before.ssh);
        assert!(!(ends_with_nothing && (off || files)), "{said}");
        // A note is only there for a daemon that is off.
        assert!(off || now.own == before.own, "{now:?} {said}");
        if off {
            assert!(before.runs && said.contains("The daemon is off."), "{said}");
            let command = self.shown_command(" bootstrap ").expect(&said);
            let mut words = command.split(' ');
            let mut command = Command::new(words.next().unwrap());
            assert!(command.args(words).status().unwrap().success());
        }
        if files {
            if said.contains("The way back of SSH is still there, and it removes itself") {
                self.outer.ssh.later(400);
            } else {
                for path in self.outer.ssh.listing().keys() {
                    let ours = !path.starts_with("sshd_config.d") && *path != Path::new("daemons");
                    let path = self.outer.root.join(path);
                    let named = said.contains(&format!("{} ", path.display()));
                    assert!(!ours || named, "{} is not named: {said}", path.display());
                }
                let command = self.shown_command("/bin/rm -d -f").expect(&said);
                let words = command.strip_prefix("/pretend/sudo -- ").unwrap();
                assert!(self
                    .outer
                    .ssh
                    .runs_late(&format!("root {}", words.replace(' ', "|"))));
            }
        }
        self.settles();
        let mut end = self.picture();
        end.own.retain(|name| name != "setup-stopped.json");
        assert_eq!(end, *before, "{said}");
        off || files
    }
}

fn points_of(undo: bool, older: bool) -> Vec<(usize, String)> {
    let mac = World::new(older);
    if undo {
        mac.run();
    }
    let points = mac.points(undo, older);
    if !undo {
        mac.assert_all_steps();
    }
    let least = if undo {
        20
    } else if older {
        25
    } else {
        50
    };
    let few = points.len() < least;
    assert!(!few, "only {}: {points:#?}", points.len());
    points
}

/// Does this for each point, each time with a new Mac, and names all the points that are bad. Returns for how many
/// it was `true`.
fn at_each(what: &str, points: &[(usize, String)], check: impl Fn(usize) -> bool + Sync) -> usize {
    let (next, results) = (Mutex::new(0..points.len()), Mutex::new((0, Vec::new())));
    std::thread::scope(|scope| {
        for _ in 0..MACS {
            scope.spawn(|| loop {
                let Some(at) = next.lock().unwrap().next() else {
                    break;
                };
                let (number, event) = &points[at];
                let checked = catch_unwind(AssertUnwindSafe(|| check(*number)));
                let mut results = results.lock().unwrap();
                match checked {
                    Ok(counts) => results.0 += usize::from(counts),
                    Err(_) => results.1.push(format!("{number}: {event}")),
                }
            });
        }
    });
    let (counted, mut bad) = results.into_inner().unwrap();
    bad.sort();
    println!(
        "{what}: {} points, {} bad, true at {counted}",
        points.len(),
        bad.len()
    );
    assert!(bad.is_empty(), "{what}: {bad:#?}");
    counted
}

#[test]
fn setup_all_steps_go_together() {
    for older in [false, true] {
        let mac = World::new(older);
        let before = mac.picture();
        mac.run();
        mac.assert_all_steps();
        mac.assert_no_secret();
        mac.assert_done();
        let done = mac.picture();

        mac.run();
        assert_eq!(mac.picture(), done, "a second run changed something");
        mac.assert_no_secret();

        assert_eq!(mac.go(true, None), Ended::Well);
        assert!(!mac.assert_undone(&before), "{}", mac.said());
        assert!(mac.said().contains(NOTHING[0]), "{}", mac.said());
        mac.assert_no_secret();
    }
}

#[test]
fn setup_all_a_stop_anywhere_is_mended_by_another_run() {
    for older in [false, true] {
        let points: Vec<_> = points_of(false, older).into_iter().step_by(7).collect();
        at_each("stop, run", &points, |at| {
            let mac = World::new(older);
            let before = mac.picture();
            assert_eq!(mac.go(false, Some(at)), Ended::Stopped);
            mac.assert_no_secret();
            // A confirmation that was stopped can end a run too, and then the next one does the rest.
            let mut runs = 0;
            loop {
                runs += 1;
                mac.run();
                if !mac.said().contains("the setup stopped here") {
                    break;
                }
                assert!(runs < 4, "{}", mac.said());
                mac.outer.ssh.later(400);
            }
            mac.assert_no_secret();
            mac.assert_done();
            assert_eq!(mac.go(true, None), Ended::Well);
            mac.assert_undone(&before)
        });
    }
}

#[test]
fn setup_all_a_stop_anywhere_leaves_nothing_unsaid_after_an_undo() {
    for older in [false, true] {
        let points = points_of(false, older);
        let left = at_each("stop, undo", &points, |at| {
            let mac = World::new(older);
            let before = mac.picture();
            assert_eq!(mac.go(false, Some(at)), Ended::Stopped);
            assert_eq!(mac.go(true, None), Ended::Well, "{}", mac.said());
            mac.assert_no_secret();
            mac.assert_undone(&before)
        });
        // The files of a way back, or an agent that nobody can tell about.
        let least = if older { 1 } else { 5 };
        assert!(left >= least, "{left}");

        // While the older agent is replaced, its plist can't be told from one of somebody else, and the person can
        // answer no. That leaves the change and not the daemon.
        if older {
            let is_note = |event: &str| event.ends_with("setup-stopped.json");
            let last = points
                .iter()
                .rposition(|(_, event)| is_note(event))
                .unwrap();
            let stop = |event: &str| event.ends_with("after the stop of the older agent");
            let at = points
                .iter()
                .position(|(_, event)| stop(event))
                .unwrap_or(last - 4);
            let asked = at_each(
                "stop, undo with a no",
                &points[at.min(last - 4)..=last],
                |at| {
                    let mac = World::new(older);
                    let before = mac.picture();
                    assert_eq!(mac.go(false, Some(at)), Ended::Stopped);
                    mac.writes_over.set(false);
                    assert_eq!(mac.go(true, None), Ended::Well);
                    let said = mac.said();
                    assert!(mac.runs() || said.contains("The daemon is off."), "{said}");
                    let asked = said.contains("all the same?");
                    assert!(!asked || !said.contains(NOTHING[0]), "{said}");
                    // The older agent can still be there, and then a yes would remove it.
                    if mac.picture().agents != before.agents {
                        mac.writes_over.set(true);
                        assert_eq!(mac.go(true, None), Ended::Well);
                    }
                    mac.assert_undone(&before);
                    asked
                },
            );
            assert!(asked > 0);
        }

        let points = points_of(true, older);
        at_each("stop of the undo, undo", &points, |at| {
            let mac = World::new(older);
            let before = mac.picture();
            mac.run();
            assert_eq!(mac.go(true, Some(at)), Ended::Stopped);
            assert_eq!(mac.go(true, None), Ended::Well, "{}", mac.said());
            mac.assert_no_secret();
            mac.assert_undone(&before)
        });
    }
}
