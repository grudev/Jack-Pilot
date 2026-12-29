//! For the tests of the steps of `jack-pilot setup` that change the sleep setting and choose the project
//! folders: a pretend Mac with a `pmset`, a `sudo` and a Jack of its own.

use std::cell::RefCell;
use std::ffi::OsString;
use std::net::SocketAddr;
use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
use std::os::unix::process::ExitStatusExt;
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitStatus, Output};
use std::rc::Rc;
use std::time::{Duration, SystemTime};

use anyhow::Result;
use jack_pilot::net::Present;
use jack_pilot::service::launchd::{Agent, Status};
use jack_pilot::setup::{self, Folders, Outside, Place, Programs, Step};
use jack_pilot::state::NO_BACKUP_MARK;
use serde_json::{json, Value as Json};

use super::pretend_names;

/// A part of the question that is expected, and the answer.
pub type Answers<'a> = &'a [(&'a str, &'a str)];

/// With this the run ends where it is, as with Ctrl-C.
struct Stopped;

pub struct World {
    /// The minutes until it sleeps on power. `None` if `pmset` says nothing about it.
    pub power: Option<i64>,
    /// `None` for a Mac without a battery.
    pub battery: Option<i64>,
    /// `pmset -c` changes the other value too.
    pub mixes_up: bool,
    /// With this message.
    pub jack_fails: Option<&'static str>,
    /// What somebody else does at the first point with this name.
    pub meanwhile: Option<(String, Box<dyn FnOnce()>)>,
    answers: Vec<(String, String)>,
    /// Everything that happened, in order.
    events: Vec<String>,
    moments: usize,
    pub stop_at: Option<usize>,
}

pub struct Mac {
    /// Its real path.
    pub root: PathBuf,
    pub folders: Folders,
    programs: Programs,
    pub world: Rc<RefCell<World>>,
    _dir: Option<tempfile::TempDir>,
}

#[derive(Debug, PartialEq)]
pub enum Ended {
    Well,
    Stopped,
    Refused(String),
}

struct Pretend(Rc<RefCell<World>>);

impl Pretend {
    fn moment(&self, event: String) {
        let mut world = self.0.borrow_mut();
        world.events.push(event);
        world.moments += 1;
        if world.stop_at == Some(world.moments) {
            drop(world);
            // Without the message of a panic.
            resume_unwind(Box::new(Stopped));
        }
    }
}

fn words(command: &Command) -> Vec<String> {
    let words = std::iter::once(command.get_program()).chain(command.get_args());
    words.map(|w| w.to_str().unwrap().to_string()).collect()
}

/// What the program would find in its environment.
fn env_of(command: &Command, name: &str) -> Option<OsString> {
    let changed = command.get_envs().find(|(n, _)| *n == name);
    changed.map_or_else(
        || std::env::var_os(name),
        |(_, value)| value.map(Into::into),
    )
}

/// `jack --trust-workspace`, as the real one does it: it adds the folder in which it starts to the list in
/// `JACK_CONFIG_DIR`, else in `.jack` in `HOME`. By the path that the system gives to a program that asks where
/// it is: `canonicalize` can say another one.
pub fn trust_workspace(command: &Command) {
    let mut pwd = Command::new("/bin/pwd");
    pwd.arg("-P")
        .current_dir(command.get_current_dir().unwrap());
    let said = String::from_utf8(pwd.output().unwrap().stdout).unwrap();
    let folder = PathBuf::from(said.strip_suffix('\n').unwrap());
    assert!(folder.is_absolute());
    let config = env_of(command, "JACK_CONFIG_DIR").map(PathBuf::from);
    let home = || PathBuf::from(env_of(command, "HOME").unwrap()).join(".jack");
    let file = config.unwrap_or_else(home).join("trusted-workspaces.json");
    let list = std::fs::read(&file).unwrap_or(b"[]".into());
    let mut list: Vec<PathBuf> = serde_json::from_slice(&list).unwrap();
    if !list.contains(&folder) {
        list.push(folder);
    }
    write_list(&file, &list);
}

fn write_list(file: &Path, list: &[PathBuf]) {
    let text = serde_json::to_string_pretty(list).unwrap() + "\n";
    std::fs::write(file, text).unwrap();
}

impl Outside for Pretend {
    fn say(&mut self, text: &str) -> Result<()> {
        self.moment(format!("say {text}"));
        Ok(())
    }

    fn ask(&mut self, question: &str) -> Result<Option<String>> {
        self.moment(format!("ask {question}"));
        let mut world = self.0.borrow_mut();
        assert!(!world.answers.is_empty(), "unexpected: {question}");
        let (part, answer) = world.answers.remove(0);
        assert!(question.contains(&part), "{question} instead of {part}");
        Ok(Some(format!("{answer}\n")))
    }

    fn ask_unseen(&mut self, question: &str) -> Result<Option<String>> {
        self.ask(question)
    }

    fn run(&mut self, command: Command, limit: Duration) -> Result<Output> {
        let words = words(&command);
        self.moment(format!("run {}", words.join("|")));
        assert!(limit <= Duration::from_secs(20));
        let world = self.0.borrow();
        let mut out = Output {
            status: ExitStatus::from_raw(0),
            stdout: Vec::new(),
            stderr: Vec::new(),
        };
        match &words.iter().map(String::as_str).collect::<Vec<_>>()[..] {
            ["/pretend/pmset", "-g", "custom"] => {
                let part = |name: &str, minutes: Option<i64>| {
                    match minutes {
                    Some(n) => format!(
                        "{name}:\n Sleep On Power Button 1\n sleep                {n}\n displaysleep         2\n"
                    ),
                    None => String::new(),
                }
                };
                out.stdout = [
                    part("Battery Power", world.battery),
                    part("AC Power", world.power),
                ]
                .concat()
                .into();
            }
            [_, "--trust-workspace"] => match world.jack_fails {
                Some(why) => {
                    out.status = ExitStatus::from_raw(2 << 8);
                    out.stderr = why.into();
                }
                None => trust_workspace(&command),
            },
            other => panic!("{other:?}"),
        }
        drop(world);
        self.moment("ran".into());
        Ok(out)
    }

    fn run_here(&mut self, command: Command) -> Result<ExitStatus> {
        let words = words(&command);
        self.moment(format!("root {}", words.join("|")));
        let expected = ["/pretend/sudo", "--", "/pretend/pmset", "-c", "sleep"];
        assert_eq!(words[..5], expected);
        let minutes = Some(words[5].parse().unwrap());
        let mut world = self.0.borrow_mut();
        world.power = minutes;
        if world.mixes_up {
            world.battery = minutes;
        }
        drop(world);
        self.moment("ran as root".into());
        Ok(ExitStatus::from_raw(0))
    }

    fn answers(&mut self, _: SocketAddr, _: Duration) -> bool {
        unreachable!("these steps open no connection")
    }

    fn addresses(&mut self) -> Result<Vec<Present>> {
        unreachable!("these steps ask for no address")
    }

    fn agent(&mut self, _: &Agent) -> Result<Option<(Agent, Status)>> {
        Ok(None)
    }

    fn stop_agent(&mut self, _: &Agent) -> Result<()> {
        unreachable!("there is no agent")
    }

    fn start_agent(&mut self, _: &Agent) -> Result<()> {
        unreachable!("there is no agent")
    }

    fn now(&mut self) -> SystemTime {
        unreachable!("these steps don't ask for the time")
    }

    fn wait(&mut self, _: Duration) {
        unreachable!("these steps don't wait")
    }

    fn point(&mut self, what: &str) {
        self.moment(format!("point {what}"));
        let mut world = self.0.borrow_mut();
        if world.meanwhile.as_ref().is_some_and(|(at, _)| *at == what) {
            let (_, act) = world.meanwhile.take().unwrap();
            drop(world);
            act();
        }
    }
}

impl Mac {
    /// It sleeps after a minute, and Jack has no list of trusted folders yet.
    pub fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        // In a folder of its own, so that one can be above it and not above the home folder.
        let state = root.join("own/state");
        let mut private = std::fs::DirBuilder::new();
        private.mode(0o700).recursive(true).create(&state).unwrap();
        // The mark that `tmutil` would leave, so that nothing starts it here.
        let mut mark = Command::new("/usr/bin/xattr");
        mark.args(["-w", NO_BACKUP_MARK.to_str().unwrap(), "test"]);
        assert!(mark.arg(&state).status().unwrap().success());
        std::fs::create_dir_all(root.join("home/.jack")).unwrap();
        let mut mac = Self::at(&root, &state, &root.join("home"));
        mac._dir = Some(dir);
        mac
    }

    /// With folders that are there already.
    pub fn at(root: &Path, state: &Path, home: &Path) -> Self {
        let (mut folders, mut programs) = pretend_names(root);
        folders.state = state.into();
        folders.home = home.into();
        folders.jack_config = home.join(".jack");
        programs.jack = Some("/pretend/jack".into());
        let world = World {
            power: Some(1),
            battery: Some(1),
            mixes_up: false,
            jack_fails: None,
            meanwhile: None,
            answers: Vec::new(),
            events: Vec::new(),
            moments: 0,
            stop_at: None,
        };
        Self {
            root: root.into(),
            folders,
            programs,
            world: Rc::new(RefCell::new(world)),
            _dir: None,
        }
    }

    /// A new folder below the root, by its full path.
    pub fn folder(&self, name: &str) -> PathBuf {
        let folder = self.root.join(name);
        std::fs::create_dir_all(&folder).unwrap();
        folder
    }

    pub fn place(&self, outside: Box<dyn Outside>) -> Place {
        Place::new(self.folders.clone(), self.programs.clone(), outside)
    }

    pub fn go(&self, undo: bool, step: impl Step + 'static, answers: Answers) -> Ended {
        {
            let mut world = self.world.borrow_mut();
            let answers = answers.iter();
            world.answers = answers
                .map(|(q, a)| (q.to_string(), a.to_string()))
                .collect();
            world.events.clear();
            world.moments = 0;
        }
        let mut place = self.place(Box::new(Pretend(self.world.clone())));
        let mut steps: Vec<Box<dyn Step>> = vec![Box::new(step)];
        let ended = catch_unwind(AssertUnwindSafe(|| {
            if undo {
                setup::undo(&mut place, &mut steps)
            } else {
                setup::run(&mut place, &mut steps)
            }
        }));
        let ended = match ended {
            Ok(Ok(())) => Ended::Well,
            Ok(Err(e)) => return Ended::Refused(format!("{e:#}")),
            Err(end) if end.is::<Stopped>() => return Ended::Stopped,
            Err(end) => resume_unwind(end),
        };
        let left = &self.world.borrow().answers;
        assert!(left.is_empty(), "never asked: {left:?}");
        for line in self.shown() {
            // A path is one word, however long.
            let long = line.contains(self.root.to_str().unwrap());
            assert!(line.chars().count() <= 80 || long, "{line}");
        }
        ended
    }

    /// Does this at the first point with this name.
    pub fn meanwhile(&self, point: impl Into<String>, act: impl FnOnce() + 'static) {
        self.world.borrow_mut().meanwhile = Some((point.into(), Box::new(act)));
    }

    pub fn events(&self) -> Vec<String> {
        self.world.borrow().events.clone()
    }

    /// Each line that was shown, as it was, without the questions.
    pub fn shown(&self) -> Vec<String> {
        let events = self.events();
        let shown = events.iter().filter_map(|e| e.strip_prefix("say "));
        shown.flat_map(str::lines).map(Into::into).collect()
    }

    /// Everything that was shown or asked, with each line end and each group of spaces as one space.
    pub fn said(&self) -> String {
        let events = self.events();
        let shown = events
            .iter()
            .filter_map(|e| e.strip_prefix("say ").or(e.strip_prefix("ask ")));
        let words: Vec<_> = shown.flat_map(str::split_whitespace).collect();
        words.join(" ")
    }

    pub fn says(&self, parts: &[&str]) {
        let said = self.said();
        for part in parts {
            assert!(said.contains(part), "without \"{part}\": {said}");
        }
    }

    /// Where these happened, which has to be in this order.
    pub fn in_order(&self, parts: &[&str]) {
        let events = self.events();
        let mut from = 0;
        for part in parts {
            let at = events[from..].iter().position(|e| e.contains(part));
            from += at.unwrap_or_else(|| panic!("no \"{part}\" after {from}: {events:#?}")) + 1;
        }
    }

    /// The projects in `config.json`. None without the file.
    pub fn projects(&self) -> Vec<PathBuf> {
        let Ok(bytes) = std::fs::read(self.folders.state.join("config.json")) else {
            return Vec::new();
        };
        let mut config: Json = serde_json::from_slice(&bytes).unwrap();
        serde_json::from_value(config["projects"].take()).unwrap()
    }

    /// As a person would write it.
    pub fn set_projects(&self, projects: &[PathBuf]) {
        let path = self.folders.state.join("config.json");
        let config = json!({ "version": 1, "projects": projects });
        std::fs::write(&path, config.to_string()).unwrap();
        std::fs::set_permissions(&path, PermissionsExt::from_mode(0o600)).unwrap();
    }

    pub fn trust_file(&self) -> PathBuf {
        self.folders.jack_config.join("trusted-workspaces.json")
    }

    pub fn trust(&self, list: &[PathBuf]) {
        write_list(&self.trust_file(), list);
    }

    /// Whom Jack trusts. Nobody without the file.
    pub fn trusted(&self) -> Vec<PathBuf> {
        match std::fs::read(self.trust_file()) {
            Ok(bytes) => serde_json::from_slice(&bytes).unwrap(),
            Err(_) => Vec::new(),
        }
    }

    pub fn has_record(&self) -> bool {
        self.folders.state.join("setup.json").exists()
    }
}
