//! `jack-pilot setup`: the frame with two pretend steps on a pretend Mac, and the real program where it has to
//! refuse. No test here may start the real wizard in a way in which it would run.

mod common;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use anyhow::{ensure, Context, Result};
use common::{Window, DAEMON};
use jack_pilot::setup::{
    self, Change, Folders, Found, Outside, Place, Plan, Programs, Step, Thing, Undo, Value,
};
use serde_json::{json, Value as Json};

const LIMIT: Duration = Duration::from_secs(5);
/// Tells the copy of this test program that is called `jack` which folder to use.
const BELOW: &str = "JACK_PILOT_SETUP_TEST_FOLDER";
/// The question of the frame before it writes over what somebody else changed.
const OVER: &str = "all the same?";
const AWAY: &str = "when you are away?";

/// With this the run ends where it is, as with Ctrl-C.
struct Stopped;

type Answer = Box<dyn FnMut(&str) -> Option<String>>;

/// What the pretend Mac is and what happened on it.
struct World {
    /// The minutes until it sleeps, which only the pretend administrator changes.
    sleep: i64,
    /// Everything that happened, in order.
    events: Vec<String>,
    /// How many moments there were at which the run could have ended.
    moments: usize,
    /// At which of them it ends.
    stop_at: Option<usize>,
    answer: Option<Answer>,
    /// The terminal is gone.
    silent: bool,
    /// The administrator's password is not known.
    no_root: bool,
}

struct Mac {
    dir: tempfile::TempDir,
    world: Rc<RefCell<World>>,
}

struct Pretend(Rc<RefCell<World>>, PathBuf);

impl Pretend {
    fn moment(&self) {
        let mut world = self.0.borrow_mut();
        world.moments += 1;
        if world.stop_at == Some(world.moments) {
            drop(world);
            // Without the message of a panic.
            resume_unwind(Box::new(Stopped));
        }
    }

    fn note(&self, event: String) {
        self.0.borrow_mut().events.push(event);
    }
}

impl Outside for Pretend {
    fn say(&mut self, text: &str) -> Result<()> {
        self.moment();
        ensure!(!self.0.borrow().silent, "nobody can read this");
        self.note(format!("say {text}"));
        Ok(())
    }

    fn ask(&mut self, question: &str) -> Result<Option<String>> {
        self.moment();
        self.note(format!("ask {question}"));
        let mut answer = self.0.borrow_mut().answer.take().unwrap();
        let line = answer(question);
        self.0.borrow_mut().answer = Some(answer);
        self.moment();
        Ok(line)
    }

    fn run(&mut self, command: Command, _: Duration) -> Result<Output> {
        self.moment();
        assert_eq!(words(&command), ["/pretend/pmset", "-g"]);
        Ok(Output {
            status: ExitStatus::from_raw(0),
            stdout: self.0.borrow().sleep.to_string().into_bytes(),
            stderr: Vec::new(),
        })
    }

    fn run_here(&mut self, command: Command) -> Result<ExitStatus> {
        let words = words(&command);
        self.moment();
        // What a new program would find if this one ended now.
        let record = std::fs::read_to_string(self.1.join("state/setup.json")).unwrap_or_default();
        self.note(format!("record {record}"));
        self.note(format!("root {}", words.join("|")));
        if self.0.borrow().no_root {
            return Ok(ExitStatus::from_raw(1 << 8));
        }
        if words[..5] == ["/pretend/sudo", "--", "/pretend/pmset", "-c", "sleep"] {
            self.0.borrow_mut().sleep = words[5].parse().unwrap();
        }
        self.moment();
        Ok(ExitStatus::from_raw(0))
    }

    fn answers(&mut self, _: SocketAddr, _: Duration) -> bool {
        unreachable!("no step here asks the network")
    }

    fn now(&mut self) -> SystemTime {
        unreachable!("no step here asks for the time")
    }

    fn wait(&mut self, _: Duration) {
        unreachable!("no step here waits")
    }

    fn point(&mut self, what: &str) {
        self.note(format!("point {what}"));
        self.moment();
    }
}

fn words(command: &Command) -> Vec<String> {
    let words = std::iter::once(command.get_program()).chain(command.get_args());
    words.map(|w| w.to_str().unwrap().to_string()).collect()
}

/// A pretend step with a change that needs an administrator.
struct Sleep;

impl Step for Sleep {
    fn id(&self) -> &'static str {
        "sleep"
    }
    fn title(&self) -> &'static str {
        "Sleep"
    }
    fn check(&mut self, place: &mut Place) -> Result<Found> {
        let now = self.look(place, &Thing::named("sleep on power"))?;
        Ok(match now.as_number() {
            Some(0) => Found::AlreadyRight("The Mac stays awake on power.".into()),
            _ => Found::ToDo,
        })
    }
    fn explain(&self) -> String {
        "A sleeping Mac answers nobody.".into()
    }
    fn only_for_remote_access(&self) -> bool {
        true
    }
    fn plan(&mut self, _: &mut Place) -> Result<Plan> {
        let thing = Thing::named("sleep on power");
        Ok(Plan::Changes(vec![(thing, Value::number(0))]))
    }
    fn look(&mut self, place: &mut Place, _: &Thing) -> Result<Value> {
        let mut command = Command::new(&place.programs.pmset);
        command.arg("-g");
        let out = place.run(command, LIMIT)?;
        Ok(Value::number(String::from_utf8(out.stdout)?.parse()?))
    }
    fn make(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        set_sleep(place, &change.after)
    }
    fn undo(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        set_sleep(place, &change.before)
    }
    fn verify(&mut self, place: &mut Place) -> Result<()> {
        ensure!(matches!(self.check(place)?, Found::AlreadyRight(_)));
        Ok(())
    }
}

fn set_sleep(place: &mut Place, value: &Value) -> Result<()> {
    let minutes = value.as_number().context("not a number")?.to_string();
    let pmset = place.programs.pmset.clone();
    place.sudo(&pmset, &["-c", "sleep", &minutes])
}

/// A pretend step with two files: one that is there before and one that isn't.
struct Files;

const FILES: [(&str, &str); 2] = [("old.conf", "ours\n"), ("new.conf", "also ours\n")];

fn files(place: &Place) -> Vec<(Thing, Value)> {
    let files = FILES.map(|(name, text)| {
        let thing = Thing::at("settings file", &place.folders.agents.join(name));
        (thing, Value::without_secret(text))
    });
    files.into()
}

fn put(place: &mut Place, change: &Change, value: &Value) -> Result<()> {
    let path = change.thing.path.as_ref().context("no path")?;
    match value.as_text() {
        Some(text) => place.write_private(path, text.as_bytes()),
        None => {
            ensure!(value.is_nothing());
            place.remove_file(path)
        }
    }
}

impl Step for Files {
    fn id(&self) -> &'static str {
        "files"
    }
    fn title(&self) -> &'static str {
        "Files"
    }
    fn check(&mut self, place: &mut Place) -> Result<Found> {
        for (thing, value) in files(place) {
            if !self.look(place, &thing)?.is(&value) {
                return Ok(Found::ToDo);
            }
        }
        Ok(Found::AlreadyRight("Both files are there.".into()))
    }
    fn explain(&self) -> String {
        "Jack Pilot needs two files.".into()
    }
    fn plan(&mut self, place: &mut Place) -> Result<Plan> {
        Ok(Plan::Changes(files(place)))
    }
    fn look(&mut self, _: &mut Place, thing: &Thing) -> Result<Value> {
        match std::fs::read_to_string(thing.path.as_ref().context("no path")?) {
            Ok(text) => Ok(Value::without_secret(text)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Value::nothing()),
            Err(e) => Err(e.into()),
        }
    }
    fn make(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        put(place, change, &change.after)
    }
    fn undo(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        put(place, change, &change.before)
    }
    fn verify(&mut self, place: &mut Place) -> Result<()> {
        ensure!(matches!(self.check(place)?, Found::AlreadyRight(_)));
        Ok(())
    }
}

/// What a run leaves behind: the files with their contents, and the minutes until sleep.
#[derive(Clone, Debug, PartialEq)]
struct State {
    files: BTreeMap<PathBuf, String>,
    sleep: i64,
}

#[derive(Debug, PartialEq)]
enum Ended {
    Well,
    Stopped,
    Refused(String),
}

impl Mac {
    /// As it is before the first run. It says yes to every question of the frame except to the one that would
    /// change the answer about being away.
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("agents")).unwrap();
        std::fs::write(dir.path().join("agents/old.conf"), "theirs\n").unwrap();
        let world = World {
            sleep: 1,
            events: Vec::new(),
            moments: 0,
            stop_at: None,
            answer: None,
            silent: false,
            no_root: false,
        };
        let mac = Self {
            dir,
            world: Rc::new(RefCell::new(world)),
        };
        mac.answers(|question| yes_if(!question.starts_with("Change this answer?")));
        mac
    }

    /// A new one in the same state.
    fn copy(state: &State) -> Self {
        let mac = Self::new();
        std::fs::remove_file(mac.path("agents/old.conf")).unwrap();
        for (path, text) in &state.files {
            let path = mac.path(path);
            let folder = path.parent().unwrap();
            if !folder.exists() {
                std::fs::create_dir(folder).unwrap();
                std::fs::set_permissions(folder, PermissionsExt::from_mode(0o700)).unwrap();
            }
            // The record names the files of the other one.
            let text = text.replace("ROOT", mac.dir.path().to_str().unwrap());
            std::fs::write(&path, text).unwrap();
            std::fs::set_permissions(&path, PermissionsExt::from_mode(0o600)).unwrap();
        }
        mac.world.borrow_mut().sleep = state.sleep;
        mac
    }

    fn path(&self, name: impl AsRef<Path>) -> PathBuf {
        self.dir.path().join(name)
    }

    fn answers(&self, answer: impl FnMut(&str) -> Option<String> + 'static) {
        self.world.borrow_mut().answer = Some(Box::new(answer));
    }

    fn place(&self) -> Place {
        let folders = Folders {
            state: self.path("state"),
            home: self.path("home"),
            agents: self.path("agents"),
            daemons: self.path("daemons"),
            sshd_config_d: self.path("sshd_config.d"),
            ssh_own: self.path("ssh_own"),
        };
        let program = |name: &str| Path::new("/pretend").join(name);
        let programs = Programs {
            sudo: program("sudo"),
            pmset: program("pmset"),
            launchctl: program("launchctl"),
            plutil: program("plutil"),
            sshd: program("sshd"),
            ssh_keygen: program("ssh-keygen"),
            install: program("install"),
            ping: program("ping"),
            open: program("open"),
            socketfilterfw: program("socketfilterfw"),
            jack: None,
        };
        let outside = Pretend(self.world.clone(), self.dir.path().into());
        Place::new(folders, programs, Box::new(outside))
    }

    fn go(&self, undo: bool, stop_at: Option<usize>, mut steps: Vec<Box<dyn Step>>) -> Ended {
        {
            let mut world = self.world.borrow_mut();
            (world.moments, world.stop_at) = (0, stop_at);
            world.events.clear();
        }
        let mut place = self.place();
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

    fn run(&self) -> Ended {
        self.go(false, None, both())
    }

    fn undo(&self) -> Ended {
        self.go(true, None, both())
    }

    fn state(&self) -> State {
        let mut files = BTreeMap::new();
        for folder in ["agents", "state"] {
            let Ok(entries) = std::fs::read_dir(self.path(folder)) else {
                continue;
            };
            for entry in entries {
                let path = entry.unwrap().path();
                let text = std::fs::read_to_string(&path).unwrap();
                let text = text.replace(self.dir.path().to_str().unwrap(), "ROOT");
                let path = path.strip_prefix(self.dir.path()).unwrap().to_path_buf();
                files.insert(path, text);
            }
        }
        let sleep = self.world.borrow().sleep;
        State { files, sleep }
    }

    /// Without what only the wizard uses.
    fn settings(&self) -> State {
        let mut state = self.state();
        state.files.retain(|path, _| path.starts_with("agents"));
        state
    }

    fn record(&self) -> Json {
        let bytes = std::fs::read(self.path("state/setup.json")).unwrap();
        serde_json::from_slice(&bytes).unwrap()
    }

    fn events(&self) -> Vec<String> {
        self.world.borrow().events.clone()
    }

    /// Everything that was shown or asked, with each line end and each group of spaces as one space.
    fn said(&self) -> String {
        let events = self.events();
        let shown = events
            .iter()
            .filter_map(|e| e.strip_prefix("say ").or(e.strip_prefix("ask ")));
        let words: Vec<_> = shown.flat_map(str::split_whitespace).collect();
        words.join(" ")
    }

    fn moments(&self) -> usize {
        self.world.borrow().moments
    }
}

fn both() -> Vec<Box<dyn Step>> {
    vec![Box::new(Files), Box::new(Sleep)]
}

fn yes_if(yes: bool) -> Option<String> {
    Some(if yes { "y\n" } else { "n\n" }.into())
}

/// A Mac on which the wizard ran to its end.
fn set_up() -> Mac {
    let mac = Mac::new();
    assert_eq!(mac.run(), Ended::Well);
    mac
}

#[test]
fn setup_ctrl_c_at_every_point_ends_the_same() {
    let end = set_up().state();
    assert_eq!(end.sleep, 0);
    assert_eq!(end.files[Path::new("agents/old.conf")], "ours\n");
    let mut states = Vec::new();
    for at in 1.. {
        let mac = Mac::new();
        if mac.go(false, Some(at), both()) == Ended::Well {
            println!("{} points", at - 1);
            break;
        }
        let stopped = mac.state();
        if states.last() != Some(&stopped) {
            states.push(stopped);
        }
        assert_eq!(mac.run(), Ended::Well, "after a stop at {at}");
        // Nobody else changed anything, so nobody is asked about it.
        assert!(!mac.said().contains(OVER), "{at}: {}", mac.said());
        assert_eq!(mac.state(), end, "after a stop at {at}");
    }
    // Among them are those with the change planned and not made, and made and not marked.
    let has = |sleep: i64, progress: &str| {
        states.iter().any(|state| {
            let record = state.files.get(Path::new("state/setup.json"));
            let record: Json = serde_json::from_str(record.map_or("{}", String::as_str)).unwrap();
            let last = &record["changes"][2];
            state.sleep == sleep && last["step"] == "sleep" && last["progress"] == progress
        })
    };
    assert!(has(1, "planned") && has(0, "planned") && has(0, "made"));
    assert!(!has(1, "made"));
}

/// Each file and folder with what a write would change.
fn stamps(mac: &Mac) -> Vec<(PathBuf, u64, i64, i64, i64)> {
    let mut stamps = Vec::new();
    for folder in ["", "agents", "state"] {
        let folder = mac.path(folder);
        let entries = std::fs::read_dir(&folder).unwrap();
        let entries = entries.map(|entry| entry.unwrap().path());
        for path in entries.chain([folder.clone()]) {
            let m = std::fs::symlink_metadata(&path).unwrap();
            stamps.push((path, m.ino(), m.mtime_nsec(), m.ctime(), m.ctime_nsec()));
        }
    }
    stamps.sort();
    stamps
}

#[test]
fn setup_a_second_run_changes_nothing() {
    let mac = set_up();
    let (state, before) = (mac.state(), stamps(&mac));
    assert_eq!(mac.run(), Ended::Well);
    assert_eq!(mac.state(), state);
    assert_eq!(stamps(&mac), before);
    let events = mac.events();
    let quiet = |e: &String| e.starts_with("say ") || e.starts_with("ask ");
    assert!(events.iter().all(quiet), "{events:?}");
    let said = mac.said();
    for line in ["Both files are there.", "The Mac stays awake on power."] {
        assert!(said.contains(&format!("Already right: {line}")), "{said}");
    }
}

#[test]
fn setup_undo_restores_everything_and_twice_is_harmless() {
    let original = Mac::new().settings();
    let end = set_up().state();
    for at in 1.. {
        let mac = Mac::copy(&end);
        assert_eq!(mac.state(), end);
        let ended = mac.go(true, Some(at), both());
        if ended == Ended::Stopped {
            assert_eq!(mac.undo(), Ended::Well, "after a stop at {at}");
        }
        assert!(!mac.said().contains(OVER), "{at}: {}", mac.said());
        assert_eq!(mac.settings(), original, "after a stop at {at}");
        assert!(!mac.path("state/setup.json").exists());

        if ended == Ended::Well {
            println!("{} points", at - 1);
            // The newest first.
            let events = mac.events();
            let place = |what: &str| events.iter().position(|e| e.contains(what)).unwrap();
            assert!(place("root ") < place("removal of"));
            let agents = mac.path("agents");
            let new = place(&format!("removal of {}", agents.join("new.conf").display()));
            assert!(new < place(&format!("write of {}", agents.join("old.conf").display())));

            let before = stamps(&mac);
            assert_eq!(mac.undo(), Ended::Well);
            assert!(mac.said().contains("nothing to undo"), "{}", mac.said());
            assert_eq!(stamps(&mac), before);
            // And it can be set up again, with the question that was forgotten.
            assert_eq!(mac.run(), Ended::Well);
            assert!(mac.said().contains(AWAY));
            assert_eq!(mac.state(), end);
            break;
        }
    }
    // Also if somebody took the lock for a stale file.
    let mac = Mac::copy(&end);
    std::fs::remove_file(mac.path("state/setup.lock")).unwrap();
    assert_eq!(mac.undo(), Ended::Well);
    assert_eq!(mac.settings(), original);
    // Where no wizard ever was, nothing is created either.
    let mac = Mac::new();
    assert_eq!(mac.undo(), Ended::Well);
    assert!(!mac.path("state").exists());
}

#[test]
fn setup_the_record_is_on_disk_before_each_change() {
    let mac = set_up();
    let events = mac.events();
    let place = |from: usize, what: &str| {
        let found = events[from..].iter().position(|e| e.contains(what));
        from + found.unwrap_or_else(|| panic!("no {what} after {from} in {events:#?}"))
    };
    let mut at = 0;
    for name in ["old.conf", "new.conf"] {
        let synced = place(at, "after the sync of");
        assert!(events[synced].ends_with("setup.json"), "{}", events[synced]);
        let change = place(
            at,
            &format!("before the write of {}", mac.path("agents").display()),
        );
        assert!(events[change].ends_with(name) && synced < change);
        // Up to its mark.
        at = place(change, "after a change");
        at = place(at, "after the sync of");
        assert!(events[at].ends_with("setup.json"));
        at += 1;
    }

    // What the pretend administrator saw in the file, right before its command changed anything.
    let root = place(0, "root /pretend/sudo");
    let record: Json =
        serde_json::from_str(events[root - 1].strip_prefix("record ").unwrap()).unwrap();
    let last = record["changes"].as_array().unwrap().last().unwrap();
    let planned = json!({
        "step": "sleep",
        "progress": "planned",
        "name": "sleep on power",
        "before": {"number": 1},
        "after": {"number": 0},
    });
    assert_eq!(*last, planned);
    let meta = std::fs::metadata(mac.path("state/setup.json")).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let meta = std::fs::metadata(mac.path("state")).unwrap();
    assert_eq!(meta.permissions().mode() & 0o777, 0o700);
}

/// Files of this process can't get longer than this. A write stops there, and the next one fails.
fn limit_files(most: libc::rlim_t) {
    let mut limit = libc::rlimit {
        rlim_cur: 0,
        rlim_max: 0,
    };
    // SAFETY: the place is valid during both calls.
    unsafe {
        assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut limit), 0);
        limit.rlim_cur = most.min(limit.rlim_max);
        assert_eq!(libc::setrlimit(libc::RLIMIT_FSIZE, &limit), 0);
    }
}

#[test]
fn setup_a_cut_record_can_be_read_again() {
    // In a process of its own, because the limit is for all files of a process.
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", "with_little_space", "--ignored", "--nocapture"]);
    let out = child.env(BELOW, "yes").output().unwrap();
    let said = String::from_utf8_lossy(&out.stdout);
    assert!(out.status.success() && said.contains("1 passed"), "{said}");
    assert!(said.contains("every length was cut"), "{said}");
}

#[test]
#[ignore = "runs in a process of its own, started by the test above"]
fn with_little_space() {
    if std::env::var_os(BELOW).is_none() {
        return;
    }
    // SAFETY: it only takes numbers. Without this, a write beyond the limit would end the process.
    unsafe { libc::signal(libc::SIGXFSZ, libc::SIG_IGN) };
    let sleep = || -> Vec<Box<dyn Step>> { vec![Box::new(Sleep)] };
    let no = |question: &str| yes_if(question.contains(AWAY));
    // With a record that is there already, which must not get lost.
    let mac = Mac::new();
    mac.answers(no);
    assert_eq!(mac.go(false, None, sleep()), Ended::Well);
    let before = mac.state();
    assert_eq!(mac.record()["remote_access"], json!(true));
    let mut cut = Vec::new();
    for most in 0.. {
        let mac = Mac::copy(&before);
        limit_files(most);
        let ended = mac.go(false, None, sleep());
        limit_files(libc::RLIM_INFINITY);
        if ended == Ended::Well {
            assert_eq!(mac.world.borrow().sleep, 0);
            break;
        }
        // The change was not made without its record.
        assert_eq!(mac.world.borrow().sleep, 1);
        for (path, text) in mac.state().files {
            if path.to_str().unwrap().contains("setup.tmp") {
                cut.push(text.len() as u64);
            }
        }
        // The next run reads the record and removes the rest. That it also gets to the end is shown by the
        // test that stops at every point.
        mac.answers(no);
        assert_eq!(mac.go(false, None, sleep()), Ended::Well, "{most}");
        assert!(mac.said().contains("You said that you will need"), "{most}");
        assert_eq!(mac.state(), before, "{most}");
    }
    assert!(cut.len() > 100 && cut.iter().copied().eq(0..cut.len() as u64));
    println!("every length was cut: {}", cut.len());
}

#[test]
fn setup_a_record_that_cannot_be_read_stops_the_wizard_and_stays() {
    let end = set_up().state();
    let whole = &end.files[Path::new("state/setup.json")];
    let newer = whole.replace("\"version\": 1", "\"version\": 2");
    for bad in ["", "{", &whole[..whole.len() / 2], &newer] {
        let mac = Mac::copy(&end);
        std::fs::write(mac.path("state/setup.json"), bad).unwrap();
        mac.world.borrow_mut().sleep = 7;
        let before = mac.state();
        for undo in [false, true] {
            let Ended::Refused(error) = mac.go(undo, None, both()) else {
                panic!("it went on with {bad:?}");
            };
            let file = mac.path("state/setup.json").display().to_string();
            assert!(error.contains(&file), "{error}");
            assert!(error.contains("move the file away"), "{error}");
            assert_eq!(mac.state(), before);
        }
    }

    // Also not through a symlink, neither to read nor to write.
    let mac = Mac::copy(&end);
    let (file, other) = (mac.path("state/setup.json"), mac.path("elsewhere.json"));
    std::fs::rename(&file, &other).unwrap();
    symlink(&other, &file).unwrap();
    let Ended::Refused(error) = mac.undo() else {
        panic!("it followed a symlink");
    };
    assert!(error.contains("is a symlink"), "{error}");
    assert_eq!(mac.world.borrow().sleep, 0);
}

#[test]
fn setup_a_change_by_the_user_is_shown_and_asked_about() {
    let end = set_up().state();
    let after_the_user = || {
        let mac = Mac::copy(&end);
        mac.world.borrow_mut().sleep = 5;
        std::fs::write(mac.path("agents/new.conf"), "mine\n").unwrap();
        mac
    };
    let answer = |mac: &Mac, over: bool| {
        mac.answers(move |question| {
            yes_if(!question.starts_with("Change this") && (over || !question.contains(OVER)))
        });
    };
    let new = |mac: &Mac| std::fs::read_to_string(mac.path("agents/new.conf")).unwrap();

    for over in [true, false] {
        let mac = after_the_user();
        answer(&mac, over);
        assert_eq!(mac.run(), Ended::Well);
        let said = mac.said();
        assert!(
            said.contains("sleep on power: The setup set it to 0 before. Now it is 5,"),
            "{said}"
        );
        assert!(said.contains("Now it is \"mine\\u000a\","), "{said}");
        assert_eq!(said.matches(OVER).count(), 2, "{said}");
        if over {
            // Each value that was there is still known, so undoing goes back through all of them.
            assert_eq!(mac.settings(), {
                let mut state = end.clone();
                state.files.retain(|path, _| path.starts_with("agents"));
                state
            });
            assert_eq!(mac.record()["changes"].as_array().unwrap().len(), 5);
        } else {
            assert_eq!((mac.world.borrow().sleep, new(&mac)), (5, "mine\n".into()));
            assert_eq!(
                mac.state().files[Path::new("state/setup.json")],
                end.files[Path::new("state/setup.json")]
            );
        }
    }

    let original = Mac::new().settings();
    for over in [true, false] {
        let mac = after_the_user();
        answer(&mac, over);
        assert_eq!(mac.undo(), Ended::Well);
        let said = mac.said();
        assert!(
            said.contains("sleep on power: now 5, and before the setup 1."),
            "{said}"
        );
        assert_eq!(said.matches(OVER).count(), 2, "{said}");
        if over {
            assert_eq!(mac.settings(), original);
            assert!(!mac.path("state/setup.json").exists());
        } else {
            assert_eq!((mac.world.borrow().sleep, new(&mac)), (5, "mine\n".into()));
            // What nobody else had changed is undone all the same, and the others stay known.
            let old = std::fs::read_to_string(mac.path("agents/old.conf")).unwrap();
            assert_eq!(old, "theirs\n");
            let left = mac.record()["changes"].as_array().unwrap().clone();
            let left: Vec<_> = left.iter().map(|c| c["step"].as_str().unwrap()).collect();
            assert_eq!(left, ["files", "sleep"]);
            // A yes later still brings the old values back.
            answer(&mac, true);
            assert_eq!(mac.undo(), Ended::Well);
            assert_eq!(mac.settings(), original);
        }
    }
}

/// After a stop at the moment at which the change of `sleep` is planned and not made yet.
fn in_doubt() -> State {
    let stopped = (1..)
        .map(|at| {
            let mac = Mac::new();
            assert_eq!(mac.go(false, Some(at), both()), Ended::Stopped);
            mac
        })
        .find(|mac| {
            let record = std::fs::read_to_string(mac.path("state/setup.json")).unwrap_or_default();
            record.contains("\"step\": \"sleep\"")
        });
    let stopped = stopped.unwrap().state();
    assert_eq!(stopped.sleep, 1);
    stopped
}

#[test]
fn setup_a_change_by_the_user_while_one_is_in_doubt_is_asked_about() {
    let stopped = in_doubt();
    for over in [true, false] {
        let mac = Mac::copy(&stopped);
        mac.world.borrow_mut().sleep = 5;
        mac.answers(move |question| {
            yes_if(!question.starts_with("Change this") && (over || !question.contains(OVER)))
        });
        assert_eq!(mac.run(), Ended::Well);
        let said = mac.said();
        assert!(
            said.contains("stopped while it changed sleep on power from 1 to 0. Now it is 5."),
            "{said}"
        );
        assert_eq!(said.matches(OVER).count(), 1, "{said}");
        assert_eq!(mac.world.borrow().sleep, if over { 0 } else { 5 });
        let changes = mac.record()["changes"].as_array().unwrap().clone();
        let before: Vec<_> = changes[2..]
            .iter()
            .map(|c| (&c["before"]["number"], &c["progress"]))
            .collect();
        let (made, planned) = (json!("made"), json!("planned"));
        let (one, five) = (json!(1), json!(5));
        if over {
            assert_eq!(before, [(&one, &made), (&five, &made)]);
        } else {
            assert_eq!(before, [(&one, &planned)]);
        }
    }
}

/// Runs one command as an administrator, with arguments that could deceive.
struct Root(Vec<OsString>);

impl Step for Root {
    fn id(&self) -> &'static str {
        "root"
    }
    fn title(&self) -> &'static str {
        "Root"
    }
    fn check(&mut self, place: &mut Place) -> Result<Found> {
        place.sudo(Path::new(&self.0[0]), &self.0[1..])?;
        Ok(Found::NotNeeded("It is only for this test.".into()))
    }
    fn explain(&self) -> String {
        unreachable!()
    }
    fn plan(&mut self, _: &mut Place) -> Result<Plan> {
        unreachable!()
    }
    fn look(&mut self, _: &mut Place, _: &Thing) -> Result<Value> {
        unreachable!()
    }
    fn make(&mut self, _: &mut Place, _: &Change) -> Result<()> {
        unreachable!()
    }
    fn undo(&mut self, _: &mut Place, _: &Change) -> Result<()> {
        unreachable!()
    }
    fn verify(&mut self, _: &mut Place) -> Result<()> {
        unreachable!()
    }
}

#[test]
fn setup_shows_each_root_command_in_full_before_it_runs() {
    let mac = set_up();
    let shows_then_runs = |mac: &Mac, shown: &str, run: &str| {
        let events = mac.events();
        let root: Vec<_> = (0..events.len())
            .filter(|i| events[*i].starts_with("root "))
            .collect();
        assert_eq!(root.len(), 1);
        assert_eq!(events[root[0]], format!("root {run}"));
        // The event between the two is what the pretend one reads itself.
        let said = &events[root[0] - 2];
        assert!(
            said.starts_with("say ") && said.lines().any(|l| l.trim() == shown),
            "{said}"
        );
    };
    let sudo = "/pretend/sudo -- /pretend/pmset -c sleep";
    let run = "/pretend/sudo|--|/pretend/pmset|-c|sleep";
    shows_then_runs(&mac, &format!("{sudo} 0"), &format!("{run}|0"));
    assert_eq!(mac.undo(), Ended::Well);
    shows_then_runs(&mac, &format!("{sudo} 1"), &format!("{run}|1"));

    let command = |words: &[&str]| -> Vec<Box<dyn Step>> {
        vec![Box::new(Root(words.iter().map(OsString::from).collect()))]
    };
    let odd = command(&["/bin/echo", "two words; id", "a\u{1b}[2Kb"]);
    assert_eq!(mac.go(false, None, odd), Ended::Well);
    shows_then_runs(
        &mac,
        r"/pretend/sudo -- /bin/echo 'two words; id' $'a\x1b[2Kb'",
        "/pretend/sudo|--|/bin/echo|two words; id|a\u{1b}[2Kb",
    );

    // What isn't named by its full path, or can't be shown, doesn't run.
    let ran = |mac: &Mac| mac.events().iter().any(|e| e.starts_with("root "));
    let Ended::Refused(error) = mac.go(false, None, command(&["echo", "x"])) else {
        panic!("it ran something from the PATH");
    };
    assert!(
        error.contains("echo is not the full path of a program"),
        "{error}"
    );
    assert!(!ran(&mac));
    mac.world.borrow_mut().silent = true;
    let ended = mac.go(false, None, command(&["/bin/echo", "x"]));
    assert!(matches!(ended, Ended::Refused(_)) && !ran(&mac));
}

#[test]
fn setup_a_no_changes_nothing() {
    let mac = Mac::new();
    // Only the small letter is a yes, and the end of the input is a no.
    for no in [
        Some("n\n"),
        Some("\n"),
        Some("yes\n"),
        Some("Y\n"),
        Some("y"),
        None,
    ] {
        mac.answers(move |_| no.map(String::from));
        let before = mac.settings();
        assert_eq!(mac.run(), Ended::Well);
        assert_eq!(mac.settings(), before);
        assert!(
            mac.said().contains("Files: skipped. You did not say yes."),
            "{}",
            mac.said()
        );
        assert!(
            mac.said().contains("Sleep: skipped. It is only needed"),
            "{}",
            mac.said()
        );
        assert_eq!(
            mac.record(),
            json!({"version": 1, "remote_access": false, "changes": []})
        );
    }
}

#[test]
fn setup_asks_about_being_away_once_and_the_answer_can_be_changed() {
    let mac = Mac::new();
    mac.answers(|question| yes_if(!question.contains(AWAY)));
    let two = || -> Vec<Box<dyn Step>> { vec![Box::new(Sleep), Box::new(Sleep)] };
    assert_eq!(mac.go(false, None, two()), Ended::Well);
    assert_eq!(mac.said().matches(AWAY).count(), 1, "{}", mac.said());
    assert_eq!(mac.world.borrow().sleep, 1);

    // The next run shows it. Here the answer to every question is yes, also to the one whether to change it.
    mac.answers(|_| yes_if(true));
    assert_eq!(mac.run(), Ended::Well);
    let said = mac.said();
    assert!(
        said.contains("You said that you will not need to reach this Mac"),
        "{said}"
    );
    assert!(!said.contains(AWAY), "{said}");
    assert_eq!(mac.world.borrow().sleep, 0);
    assert_eq!(mac.record()["remote_access"], json!(true));
}

/// Can't be undone, or only after a question.
struct Lasting(bool);

impl Step for Lasting {
    fn id(&self) -> &'static str {
        "sleep"
    }
    fn title(&self) -> &'static str {
        "Lasting"
    }
    fn check(&mut self, _: &mut Place) -> Result<Found> {
        unreachable!()
    }
    fn explain(&self) -> String {
        unreachable!()
    }
    fn plan(&mut self, _: &mut Place) -> Result<Plan> {
        unreachable!()
    }
    fn look(&mut self, place: &mut Place, thing: &Thing) -> Result<Value> {
        Sleep.look(place, thing)
    }
    fn make(&mut self, _: &mut Place, _: &Change) -> Result<()> {
        unreachable!()
    }
    fn before_undo(&mut self, _: &mut Place, _: &Change) -> Result<Undo> {
        Ok(match self.0 {
            true => Undo::Stay("Do it by hand.".into()),
            false => Undo::Ask("Really this one?".into()),
        })
    }
    fn undo(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        Sleep.undo(place, change)
    }
    fn verify(&mut self, _: &mut Place) -> Result<()> {
        unreachable!()
    }
}

#[test]
fn setup_a_step_can_ask_before_its_undo_or_refuse_it() {
    let end = set_up().state();
    // Stays or asks, the answer, and then the minutes and whether the change is still in the record.
    for (stays, yes, sleep, known) in [
        (true, true, 0, false),
        (false, true, 1, false),
        (false, false, 0, true),
    ] {
        let mac = Mac::copy(&end);
        mac.answers(move |question| yes_if(yes || !question.starts_with("Really")));
        let steps: Vec<Box<dyn Step>> = vec![Box::new(Files), Box::new(Lasting(stays))];
        assert_eq!(mac.go(true, None, steps), Ended::Well);
        assert_eq!(mac.said().contains("this stays. Do it by hand."), stays);
        assert_eq!(mac.world.borrow().sleep, sleep);
        assert_eq!(mac.path("state/setup.json").exists(), known);
    }

    // A step that this version doesn't have.
    let mac = Mac::copy(&end);
    assert_eq!(mac.go(true, None, vec![Box::new(Files)]), Ended::Well);
    assert!(
        mac.said().contains("does not know the step \"sleep\""),
        "{}",
        mac.said()
    );
    assert_eq!(mac.world.borrow().sleep, 0);
    assert_eq!(mac.record()["changes"].as_array().unwrap().len(), 1);
}

#[test]
fn setup_a_second_wizard_waits_or_refuses() {
    let mac = Rc::new(Mac::new());
    let other = Mac {
        dir: tempfile::tempdir().unwrap(),
        world: Mac::new().world,
    };
    // While the first one waits for an answer, a second one starts for the same state folder.
    let (state, seen) = (mac.path("state"), Rc::new(RefCell::new(Vec::new())));
    let (errors, asks) = (seen.clone(), mac.path("agents/old.conf"));
    mac.answers(move |question| {
        for undo in [false, true] {
            let mut place = other.place();
            place.folders.state.clone_from(&state);
            let ended = if undo {
                setup::undo(&mut place, &mut both())
            } else {
                setup::run(&mut place, &mut both())
            };
            let error = format!("{:#}", ended.unwrap_err());
            errors.borrow_mut().push(error);
        }
        assert!(asks.exists());
        yes_if(!question.starts_with("Change this"))
    });
    assert_eq!(mac.run(), Ended::Well);
    let errors = seen.borrow();
    assert!(errors.len() >= 6);
    for error in errors.iter() {
        assert!(
            error.contains("another setup is already running"),
            "{error}"
        );
    }
    assert_eq!(mac.state(), set_up().state());
    // With the end of the first one the way is free, also if it was stopped.
    mac.answers(|question| yes_if(!question.starts_with("Change this")));
    assert_eq!(mac.go(false, Some(3), both()), Ended::Stopped);
    assert_eq!(mac.run(), Ended::Well);
}

#[test]
fn setup_the_daemon_does_not_disturb_it() {
    let end = set_up().state();
    let mac = Mac::copy(&end);
    let state = mac.path("state");
    let mut mark = Command::new("/usr/bin/xattr");
    let name = jack_pilot::state::NO_BACKUP_MARK.to_str().unwrap();
    mark.args(["-w", name, "test"]).arg(&state);
    assert!(mark.status().unwrap().success());
    // It removes what it left half-written itself, but nothing of the wizard, which may be writing now.
    std::fs::write(state.join("setup.tmp1"), "{").unwrap();
    let daemon = jack_pilot::state::State::open(&state).unwrap();
    assert!(state.join("setup.tmp1").exists());
    assert_eq!(mac.run(), Ended::Well);
    assert!(!state.join("setup.tmp1").exists());
    assert_eq!(mac.undo(), Ended::Well);
    assert_eq!(mac.settings(), Mac::new().settings());
    drop(daemon);
}

/// The real program in a terminal window, by a shell script. `$0` is the program, and `$1` the state folder in
/// an empty home folder.
fn real(script: &str, home: &Path) -> (ExitStatus, String) {
    let mut shell = Command::new("/bin/sh");
    shell.args(["-c", script, DAEMON]).arg(home.join("state"));
    shell.current_dir(home).env("HOME", home);
    Window::open(shell).end()
}

#[test]
fn setup_refuses_a_pipe() {
    let home = tempfile::tempdir().unwrap();
    for script in [
        r#"set -o pipefail; "$0" setup --state "$1" | cat"#,
        r#"set -o pipefail; "$0" setup | cat"#,
        r#""$0" setup --state "$1" </etc/hosts"#,
        r#"set -o pipefail; echo y | "$0" setup --state "$1""#,
        r#"set -o pipefail; "$0" setup --undo --state "$1" | cat"#,
    ] {
        let (status, said) = real(script, home.path());
        assert!(!status.success(), "{script}: {said}");
        assert!(said.contains("only runs in a terminal"), "{script}: {said}");
        assert!(said.contains("changes settings of this Mac"), "{said}");
        assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
    }
}

#[test]
fn setup_refuses_below_jack() {
    let (home, folder) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let jack = folder.path().join("jack");
    std::fs::copy(std::env::current_exe().unwrap(), &jack).unwrap();
    let mut command = Command::new(jack);
    command
        .args(["--exact", "parent_of_a_shell", "--ignored", "--nocapture"])
        .env("HOME", home.path())
        .env(BELOW, home.path());
    let (status, said) = Window::open(command).end();
    assert!(!status.success(), "{said}");
    assert!(said.contains("does not run from Jack"), "{said}");
    assert!(said.contains("changes settings of this Mac"), "{said}");
    assert_eq!(std::fs::read_dir(home.path()).unwrap().count(), 0);
}

#[test]
#[ignore = "runs in a copy of this program, started by the test above"]
fn parent_of_a_shell() {
    let Some(home) = std::env::var_os(BELOW) else {
        return;
    };
    // The way of a shell tool. With something left to do, the shell stays between the two.
    let mut shell = Command::new("/bin/sh");
    shell.args(["-c", r#""$0" setup --state "$1"; code=$?; exit $code"#]);
    let state = Path::new(&home).join("state");
    let status = shell.arg(DAEMON).arg(state).status().unwrap();
    std::process::exit(status.code().unwrap_or(1));
}

#[test]
fn setup_fits_in_80_columns() {
    let mac = set_up();
    let mut events = mac.events();
    assert_eq!(mac.undo(), Ended::Well);
    events.extend(mac.events());
    let root = mac.dir.path().to_str().unwrap();
    for line in events
        .iter()
        .filter_map(|e| e.strip_prefix("say "))
        .flat_map(str::lines)
    {
        // A path is one word, however long.
        assert!(line.chars().count() <= 80 || line.contains(root), "{line}");
    }
    assert!(mac.moments() > 0);
}

#[test]
fn setup_a_failed_command_stops_and_the_next_run_goes_on() {
    let (original, end) = (Mac::new().settings(), set_up().state());
    let command = "/pretend/sudo -- /pretend/pmset -c sleep";
    let mac = Mac::new();
    let fails = |undo: bool, minutes: u32| {
        mac.world.borrow_mut().no_root = true;
        let Ended::Refused(error) = mac.go(undo, None, both()) else {
            panic!("it did not notice");
        };
        assert!(error.contains(&format!("{command} {minutes}")), "{error}");
        assert!(error.contains("To go on, run `jack-pilot setup"), "{error}");
        mac.world.borrow_mut().no_root = false;
    };
    fails(false, 0);
    assert!(mac.said().contains("Files: changed settings file"));
    assert_eq!(mac.run(), Ended::Well);
    assert_eq!(mac.state(), end);
    fails(true, 1);
    assert_eq!(mac.state(), end);
    assert_eq!(mac.undo(), Ended::Well);
    assert_eq!(mac.settings(), original);
}

#[test]
fn setup_a_choice_is_only_what_was_typed() {
    let mac = Mac::new();
    let mut place = mac.place();
    let options = ["shop-api", "docs\u{202e}\n", "site"].map(String::from);
    let typed = |lines: &[&str]| {
        let mut lines: Vec<_> = lines.iter().rev().map(ToString::to_string).collect();
        mac.answers(move |_| lines.pop());
    };
    typed(&["4\n", "1 2\n", "x\n", "2\n"]);
    assert_eq!(place.choose("Which one?", &options).unwrap(), Some(1));
    assert!(mac.events().contains(&r"say   2. docs\u202e\u000a".into()));
    typed(&["1 9\n", "3, 1\n"]);
    let several = place.choose_several("Which ones?", &options).unwrap();
    assert_eq!(several, [0, 2]);
    typed(&["\n"]);
    assert_eq!(place.choose("Which one?", &options).unwrap(), None);
    // The end of the input.
    typed(&[]);
    assert!(place
        .choose_several("Which ones?", &options)
        .unwrap()
        .is_empty());
    typed(&["  192.0.2.10 \n"]);
    assert_eq!(
        place.ask_line("Its address?").unwrap().unwrap(),
        "192.0.2.10"
    );
}

#[test]
fn setup_an_undo_does_not_claim_a_change_that_is_in_doubt() {
    let mac = Mac::copy(&in_doubt());
    mac.world.borrow_mut().sleep = 5;
    mac.answers(|question| yes_if(!question.contains(OVER)));
    assert_eq!(mac.undo(), Ended::Well);
    let said = mac.said();
    assert!(
        said.contains("The setup was about to set it to 0."),
        "{said}"
    );
    assert!(!said.contains("The setup set it to 0"), "{said}");
    assert_eq!(mac.world.borrow().sleep, 5);

    // One that was made is called so.
    let mac = set_up();
    mac.world.borrow_mut().sleep = 5;
    mac.answers(|question| yes_if(!question.contains(OVER)));
    assert_eq!(mac.undo(), Ended::Well);
    assert!(
        mac.said().contains("The setup set it to 0 before."),
        "{}",
        mac.said()
    );
}

/// While the first question with these words is open, somebody else sets the minutes. That one gets a yes, and
/// the later ones with the words of [`OVER`] get `over`.
fn meanwhile(mac: &Mac, words: &'static str, minutes: i64, over: bool) {
    let (world, mut open) = (mac.world.clone(), true);
    mac.answers(move |question| {
        if open && question.contains(words) {
            open = false;
            world.borrow_mut().sleep = minutes;
            return yes_if(true);
        }
        yes_if(!question.starts_with("Change this") && (over || open || !question.contains(OVER)))
    });
}

#[test]
fn setup_a_change_during_a_question_of_an_undo_is_shown_and_asked_about() {
    let end = set_up().state();
    // The question of the step, about the value of the setup, and the one of the frame, about another value.
    for (words, sleep, asked) in [("Really", 0, 1), (OVER, 5, 2)] {
        for over in [true, false] {
            let mac = Mac::copy(&end);
            mac.world.borrow_mut().sleep = sleep;
            meanwhile(&mac, words, 42, over);
            let steps: Vec<Box<dyn Step>> = vec![Box::new(Files), Box::new(Lasting(false))];
            assert_eq!(mac.go(true, None, steps), Ended::Well);
            let said = mac.said();
            assert!(
                said.contains(&format!("It was {sleep} a moment ago. Now it is 42.")),
                "{said}"
            );
            assert_eq!(said.matches(OVER).count(), asked, "{said}");
            assert_eq!(mac.world.borrow().sleep, if over { 1 } else { 42 });
            assert_eq!(mac.path("state/setup.json").exists(), !over);
        }
        // Somebody else brings the old value back: nothing is left to do.
        let mac = Mac::copy(&end);
        mac.world.borrow_mut().sleep = sleep;
        meanwhile(&mac, words, 1, false);
        let steps: Vec<Box<dyn Step>> = vec![Box::new(Files), Box::new(Lasting(false))];
        assert_eq!(mac.go(true, None, steps), Ended::Well);
        assert!(!mac.events().iter().any(|e| e.starts_with("root ")));
        assert!(!mac.path("state/setup.json").exists());
    }
}

#[test]
fn setup_a_change_during_each_question_of_a_run_is_shown_and_asked_about() {
    for over in [true, false] {
        let mac = Mac::new();
        let world = mac.world.clone();
        let mut asked = 0;
        mac.answers(move |question| {
            if question.starts_with("Do this") {
                world.borrow_mut().sleep = 5;
            }
            if question.contains(OVER) {
                asked += 1;
                if asked == 1 {
                    world.borrow_mut().sleep = 42;
                }
                return yes_if(asked == 1 || over);
            }
            yes_if(true)
        });
        let ended = mac.go(false, None, vec![Box::new(Sleep)]);
        let said = mac.said();
        assert!(
            said.contains("It was 1 a moment ago. Now it is 5,"),
            "{said}"
        );
        assert!(
            said.contains("It was 5 a moment ago. Now it is 42,"),
            "{said}"
        );
        if over {
            assert_eq!((ended, mac.world.borrow().sleep), (Ended::Well, 0));
            // The record knows the value that was really there.
            assert_eq!(mac.record()["changes"][0]["before"], json!({"number": 42}));
        } else {
            assert!(matches!(ended, Ended::Refused(_)));
            assert_eq!(mac.world.borrow().sleep, 42);
            assert_eq!(mac.record()["changes"], json!([]));
        }
    }
}

#[test]
fn setup_a_no_to_a_change_made_meanwhile_stops_in_the_middle_of_the_step() {
    let mac = Mac::new();
    let new = mac.path("agents/new.conf");
    let theirs = new.clone();
    mac.answers(move |question| {
        if question.starts_with("Do this") {
            std::fs::write(&theirs, "mine\n").unwrap();
        }
        yes_if(!question.contains(OVER))
    });
    let Ended::Refused(error) = mac.run() else {
        panic!("it went on");
    };
    assert!(
        error.contains("has changed meanwhile, and you kept that"),
        "{error}"
    );
    let old = std::fs::read_to_string(mac.path("agents/old.conf")).unwrap();
    assert_eq!(old, "ours\n");
    assert_eq!(std::fs::read_to_string(&new).unwrap(), "mine\n");
    // The earlier change is in the record, and the one that was not made isn't.
    let changes = mac.record()["changes"].as_array().unwrap().clone();
    assert_eq!(changes.len(), 1);
    assert!(changes[0]["path"].as_str().unwrap().ends_with("old.conf"));
    assert_eq!(changes[0]["progress"], "made");
    // So it can be undone, and what somebody else wrote stays.
    assert_eq!(mac.undo(), Ended::Well);
    let old = std::fs::read_to_string(mac.path("agents/old.conf")).unwrap();
    assert_eq!(old, "theirs\n");
    assert_eq!(std::fs::read_to_string(&new).unwrap(), "mine\n");
}
