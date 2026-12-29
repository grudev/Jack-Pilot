//! For the tests of the step of `jack-pilot setup` that installs the launchd agent: a pretend launchd, and a
//! pretend terminal in front of it or of the real one.

use std::cell::RefCell;
use std::ffi::OsString;
use std::fs::Permissions;
use std::net::{SocketAddr, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::net::UnixStream;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::panic::{catch_unwind, resume_unwind, AssertUnwindSafe};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Output, Stdio};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime};

use anyhow::Result;
use jack_pilot::net::Present;
use jack_pilot::service::launchd::{Agent, Status};
use jack_pilot::setup::{self, Folders, Outside, Place, Programs, Service, Step};
use jack_pilot::state::NO_BACKUP_MARK;
use jack_pilot_proto::Fingerprint;

use super::{eventually, pretend_names, DAEMON};

/// Answers on the socket of the state folder like a daemon without devices.
pub const ANSWERS: &str = r#"#!/usr/bin/python3
import os, socket, sys
path = os.path.join(sys.argv[3], "admin.sock")
if os.path.exists(path):
    os.unlink(path)
listening = socket.socket(socket.AF_UNIX)
listening.bind(path)
listening.listen(16)
while True:
    client = listening.accept()[0]
    try:
        client.makefile("rb").readline()
        client.sendall(b'{"type":"devices","devices":[]}\n')
    except OSError:
        pass
    client.close()
"#;
pub const ENDS: &str = "#!/bin/sh\nexit 1\n";
pub const HANGS: &str = "#!/bin/sh\nexec /bin/sleep 600\n";
/// The pretend `launchctl`. What it knows is in files beside it, and [`Launchd`] runs the process.
pub const LAUNCHCTL: &str = r#"#!/bin/sh
cd "${0%/*}" || exit 99
echo "$1" >>calls
/usr/bin/env >>env
echo "$@" >>env
# What the test wants to happen at the n-th call.
for at in "at-$1-"*; do
  [ -e "$at" ] || break
  n=$(/usr/bin/grep -c "^$1\$" calls)
  [ "$at" = "at-$1-$n" ] && . "./$at" && break
done
case $1 in
print)
  { read -r has <loaded; } 2>/dev/null
  [ "$has" = "$2" ] || exit 113
  [ -e answer ] && exec /bin/cat answer
  pid=
  # Its file has no end of line.
  { read -r pid <pid; } 2>/dev/null
  if [ -n "$pid" ]; then
    printf '\tstate = running\n\tpid = %s\n' "$pid"
  else
    printf '\tstate = spawn scheduled\n'
  fi ;;
bootstrap)
  [ -e loaded ] && exit 5
  echo "$3" >plist
  name=${3##*/}
  echo "$2/${name%.plist}" >loaded
  : >start ;;
kickstart) [ -e pid ] || : >start ;;
bootout) /bin/rm -f start loaded ;;
esac
# See `Launchd::waits_for_the_daemon`.
case $1 in bootstrap | kickstart)
  n=0
  while [ -e waits ] && [ ! -e answers ] && [ $n -lt 1000 ]; do
    /bin/sleep 0.01
    n=$((n + 1))
  done ;;
esac
"#;
pub fn mode(path: &Path, mode: u32) {
    std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
}

/// A copy of the daemon outside of `target`, or another program in its place.
pub fn program(path: &Path, script: Option<&str>) {
    match script {
        Some(script) => std::fs::write(path, script).unwrap(),
        None => drop(std::fs::copy(DAEMON, path).unwrap()),
    }
    mode(path, 0o755);
}

/// With the mark that `tmutil` would leave, so that nothing starts it here.
pub fn private_state(dir: &Path) {
    mode(dir, 0o700);
    let marked = Command::new("/usr/bin/xattr")
        .args(["-w", NO_BACKUP_MARK.to_str().unwrap(), "test"])
        .arg(dir)
        .status()
        .unwrap();
    assert!(marked.success());
}

/// Ends with the test.
pub struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

/// Starts a program that stays while other threads of this test run commands.
pub fn start_to_stay(command: &mut Command) -> std::io::Result<Running> {
    // macOS cannot open a pipe and mark it close-on-exec in one step. In between, this program would get the
    // pipe of another thread's command, which then never ends.
    // SAFETY: the closure makes only system calls that are allowed between fork and exec.
    unsafe {
        command.pre_exec(|| {
            for fd in 3..libc::getdtablesize() {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
    command.spawn().map(Running)
}

/// A script by the program in its first line, as the system does it too. But then macOS doesn't check the file
/// first, which takes longer than most tests.
fn as_the_system_starts(program: &str) -> Command {
    let bytes = std::fs::read(program).unwrap_or_default();
    let may_run =
        std::fs::metadata(program).is_ok_and(|meta| meta.permissions().mode() & 0o100 != 0);
    let first = bytes.split(|byte| *byte == b'\n').next().unwrap();
    let by = first.strip_prefix(b"#!").filter(|_| may_run);
    match by.and_then(|by| std::str::from_utf8(by).ok()) {
        Some(by) if !by.contains(' ') => {
            let mut command = Command::new(by);
            command.arg(program);
            command
        }
        _ => Command::new(program),
    }
}

/// What launchd was told to start with the files in `dir`. `None` if the plist names no arguments.
///
/// The program really runs. So the test fails if it is not in the folder of the test, which is the one around
/// `dir`, and not the one that cargo built, or if its home folder would be another one.
fn told_to_start(dir: &Path) -> Option<Command> {
    let own = dir.parent().unwrap().canonicalize().unwrap();
    // What isn't there may be there on another Mac.
    let real = |path: &str| Path::new(path).canonicalize().unwrap_or(path.into());
    let plist = std::fs::read_to_string(dir.join("plist")).unwrap();
    let plist = std::fs::read_to_string(plist.trim_end()).unwrap_or_default();
    let texts = |part: &str| -> Vec<String> {
        let texts = part.split("<string>").skip(1);
        texts
            .map(|text| text.split("</string>").next().unwrap().into())
            .collect()
    };
    let arguments = plist.split("<array>").nth(1).unwrap_or_default();
    let arguments = texts(arguments.split("</array>").next().unwrap());
    let (program, arguments) = arguments.split_first()?;
    assert!(
        real(program).starts_with(&own) || real(program) == real(env!("CARGO_BIN_EXE_jack-pilot")),
        "a test may not start a program of this Mac: {program}"
    );
    // The real launchd gives the one of the user to an agent that names none.
    let home = plist.split("<key>HOME</key>").nth(1).map(texts);
    let home = home.map_or(own.clone(), |texts| texts[0].clone().into());
    assert!(
        real(home.to_str().unwrap()).starts_with(&own),
        "a test may not start {program} with the home folder {}",
        home.display()
    );
    let mut command = as_the_system_starts(program);
    command.args(arguments).env("HOME", home);
    Some(command)
}

/// What launchd does with the files of the pretend `launchctl` in `dir`.
pub fn pretend_launchd(dir: &Path, done: &AtomicBool) {
    let there = |name: &str| dir.join(name).exists();
    let gone = |name: &str| drop(std::fs::remove_file(dir.join(name)));
    let mut runs: Option<Running> = None;
    let mut socket = PathBuf::new();
    while !done.load(Ordering::SeqCst) {
        let ended = runs
            .as_mut()
            .is_some_and(|child| child.0.try_wait().unwrap().is_some());
        if ended || !there("loaded") {
            // Nobody may read the number of a process that has ended, or that it answers.
            gone("answers");
            gone("pid");
            runs = None;
        }
        if runs.is_none() && there("start") {
            gone("start");
            if let Some(mut command) = told_to_start(dir) {
                let state = command.get_args().skip_while(|arg| *arg != "--state");
                let state = state.map(PathBuf::from).nth(1).unwrap_or_default();
                socket = state.join("admin.sock");
                command
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null());
                if let Ok(child) = start_to_stay(&mut command) {
                    std::fs::write(dir.join("pid.new"), child.0.id().to_string()).unwrap();
                    std::fs::rename(dir.join("pid.new"), dir.join("pid")).unwrap();
                    runs = Some(child);
                }
            }
        }
        if runs.is_some()
            && there("waits")
            && !there("answers")
            && UnixStream::connect(&socket).is_ok()
        {
            std::fs::write(dir.join("answers"), "").unwrap();
        }
        thread::sleep(Duration::from_millis(2));
    }
    // The test ended before it was started. It is a mistake all the same.
    if there("start") {
        told_to_start(dir);
    }
}

/// Runs the pretend launchd of `dir` until it is dropped.
pub struct Launchd {
    done: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Launchd {
    /// `dir` gets the pretend `launchctl`.
    pub fn start(dir: &Path) -> Self {
        program(&dir.join("launchctl"), Some(LAUNCHCTL));
        Self::beside(dir)
    }

    /// From now on, `launchctl` returns from each start in `dir` only when the daemon answers, and so has the lock of
    /// its state folder. Without that, the setup sometimes takes the folder of a daemon that was just started, and
    /// then it doesn't stop it. Not for a program that never answers.
    pub fn waits_for_the_daemon(dir: &Path) {
        std::fs::write(dir.join("waits"), "").unwrap();
    }

    /// `dir` has the pretend `launchctl` already.
    pub fn beside(dir: &Path) -> Self {
        let done = Arc::new(AtomicBool::new(false));
        let thread = {
            let (dir, done) = (dir.to_path_buf(), done.clone());
            thread::spawn(move || pretend_launchd(&dir, &done))
        };
        Self {
            done,
            thread: Some(thread),
        }
    }
}

impl Drop for Launchd {
    fn drop(&mut self) {
        self.done.store(true, Ordering::SeqCst);
        let ended = self.thread.take().unwrap().join();
        // Or the test would pass although launchd refused something.
        if let (Err(why), false) = (ended, thread::panicking()) {
            resume_unwind(why);
        }
    }
}

/// Locks the state folder and answers on its socket like a daemon without devices. It listens nowhere: the
/// addresses that it names are in `listening` beside the state folder. In `starts` there, it notes for each
/// start whether there were model settings.
pub const STAND_IN: &str = r#"#!/usr/bin/python3
import fcntl, json, os, socket, sys, time
state = sys.argv[3]
beside = os.path.dirname(state)
folder = os.open(state, os.O_RDONLY)
# It tries for as long as the real one: the setup can have the folder locked just now, and without KeepAlive
# nothing starts this program again.
until = time.monotonic() + 2
while True:
    try:
        fcntl.flock(folder, fcntl.LOCK_EX | fcntl.LOCK_NB)
        break
    except BlockingIOError:
        if time.monotonic() >= until:
            raise
        time.sleep(0.05)
path = os.path.join(state, "admin.sock")
if os.path.exists(path):
    os.unlink(path)
listening = socket.socket(socket.AF_UNIX)
listening.bind(path)
with open(os.path.join(beside, "starts"), "a") as file:
    try:
        with open(os.path.join(state, "model.json")) as settings:
            file.write(json.load(settings).get("model", "no model") + "\n")
    except FileNotFoundError:
        file.write("nothing\n")
listening.listen(16)
while True:
    client = listening.accept()[0]
    try:
        asked = json.loads(client.makefile("rb").readline() or b"{}")
        if asked.get("type") == "status":
            with open(os.path.join(beside, "listening")) as file:
                answer = {"type": "status", "listening": json.load(file)}
        else:
            answer = {"type": "devices", "devices": []}
        client.sendall(json.dumps(answer).encode() + b"\n")
    except OSError:
        pass
    client.close()
"#;
/// Notes what is in the folder when it is asked, and sets the mark as the real one does.
pub const TMUTIL: &str = r#"#!/bin/sh
here=${0%/*}
echo "$@" >>"$here/tmutil-asked"
/bin/ls -A "$2" >>"$here/tmutil-saw"
/usr/bin/env >>"$here/env"
exec /usr/bin/xattr -w com.apple.metadata:com_apple_backup_excludeItem test "$2"
"#;
/// The real one, which notes its environment first.
const PLUTIL_TOO: &str = r#"#!/bin/sh
/usr/bin/env >>"${0%/*}/env"
echo "$@" >>"${0%/*}/env"
exec /usr/bin/plutil "$@"
"#;

/// With this the run ends where it is, as with Ctrl-C.
struct Stopped;

#[derive(Debug, PartialEq)]
pub enum Ended {
    Well,
    Stopped,
    Refused(String),
}

impl Ended {
    pub fn error(self) -> String {
        match self {
            Self::Refused(error) => error,
            other => panic!("{other:?}"),
        }
    }
}

type Hook = Box<dyn FnOnce()>;
type Pairing = Box<dyn FnMut() -> Result<Fingerprint>>;

#[derive(Default)]
pub struct World {
    /// A part of a question and its answer. Each can be asked any number of times, in any order.
    answers: Vec<(String, String)>,
    /// What this Mac has, for the wizard.
    pub present: Vec<Present>,
    /// Where nobody answers.
    pub silent: Vec<SocketAddr>,
    /// Whether the others are really asked.
    pub connects: bool,
    pub firewall: &'static str,
    /// In which run of the system this Mac is. Empty if it doesn't say so.
    pub boot: &'static str,
    /// What happens at the first point with this name.
    pub meanwhile: Option<(String, Hook)>,
    /// Pairs a device with the daemon of the test. Without it nothing may ask for that.
    pub pair: Option<Pairing>,
    /// Everything that happened, in order.
    events: Vec<String>,
    points: usize,
    /// Ends the run at the first point with this name, or at the one with this number.
    pub stop_at: Option<String>,
    pub stop_at_number: Option<usize>,
}

struct Terminal(Rc<RefCell<World>>);

impl Terminal {
    fn note(&self, event: String) {
        self.0.borrow_mut().events.push(event);
    }
}

impl Outside for Terminal {
    fn say(&mut self, text: &str) -> Result<()> {
        self.note(format!("say {text}"));
        Ok(())
    }

    fn ask(&mut self, question: &str) -> Result<Option<String>> {
        self.note(format!("ask {question}"));
        let hook = {
            let mut world = self.0.borrow_mut();
            let here = |(part, _): &(String, Hook)| question.contains(part.as_str());
            world.meanwhile.take_if(|hook| here(hook))
        };
        if let Some((_, act)) = hook {
            act();
        }
        let world = self.0.borrow();
        let answer = world.answers.iter().find(|(q, _)| question.contains(q));
        let (_, answer) = answer.unwrap_or_else(|| panic!("unexpected: {question}"));
        Ok(Some(format!("{answer}\n")))
    }

    fn ask_unseen(&mut self, question: &str) -> Result<Option<String>> {
        self.ask(question)
    }

    fn run(&mut self, command: Command, limit: Duration) -> Result<Output> {
        self.note(format!("run {command:?}"));
        assert!(limit <= Duration::from_secs(20));
        let program = command.get_program().to_str().unwrap();
        let said = match program.strip_prefix("/pretend/").unwrap() {
            "sw_vers" => "26.1\n",
            "fdesetup" => "FileVault is On.\n",
            "socketfilterfw" => self.0.borrow().firewall,
            "sysctl" => {
                let args: Vec<_> = command.get_args().collect();
                assert_eq!(args, ["-n", "kern.bootsessionuuid"]);
                self.0.borrow().boot
            }
            other => panic!("{other}"),
        };
        Ok(Output {
            status: ExitStatus::from_raw(0),
            stdout: said.into(),
            stderr: Vec::new(),
        })
    }

    fn run_here(&mut self, _: Command) -> Result<ExitStatus> {
        unreachable!("nothing here needs an administrator")
    }

    fn answers(&mut self, addr: SocketAddr, limit: Duration) -> bool {
        self.note(format!("connect {addr}"));
        let world = self.0.borrow();
        let really = || TcpStream::connect_timeout(&addr, limit).is_ok();
        !world.silent.contains(&addr) && (!world.connects || really())
    }

    fn addresses(&mut self) -> Result<Vec<Present>> {
        Ok(self.0.borrow().present.clone())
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
        agent.stop()
    }

    fn start_agent(&mut self, agent: &Agent) -> Result<()> {
        agent.start()
    }

    fn pair(&mut self, _: &Path) -> Result<Fingerprint> {
        self.note("pair".into());
        // Not borrowed meanwhile: what it does can look at this world.
        let mut pair = self.0.borrow_mut().pair.take().expect("a pairing");
        let paired = pair();
        self.0.borrow_mut().pair = Some(pair);
        paired
    }

    fn now(&mut self) -> SystemTime {
        SystemTime::now()
    }

    fn wait(&mut self, time: Duration) {
        thread::sleep(time);
    }

    fn point(&mut self, what: &str) {
        self.note(format!("point {what}"));
        let mut world = self.0.borrow_mut();
        world.points += 1;
        let hook = world.meanwhile.take_if(|(at, _)| at == what);
        let here = world.stop_at.as_deref() == Some(what);
        let stops = here || world.stop_at_number == Some(world.points);
        drop(world);
        if let Some((_, act)) = hook {
            act();
        }
        if stops {
            // Without the message of a panic.
            resume_unwind(Box::new(Stopped));
        }
    }
}

/// A wizard with a pretend terminal.
pub struct Wizard {
    pub folders: Folders,
    pub programs: Programs,
    /// What the agent gets a copy of.
    pub source: PathBuf,
    pub tmutil: PathBuf,
    /// The model settings of its terminal.
    pub env: Vec<(OsString, OsString)>,
    pub world: Rc<RefCell<World>>,
}

impl Wizard {
    pub fn new(folders: Folders, programs: Programs, source: PathBuf, tmutil: PathBuf) -> Self {
        // Whoever runs the tests may have real settings, and the stand-ins write down what they get.
        for name in [
            "JACK_BASE_URL",
            "JACK_MODEL",
            "JACK_API_KEY",
            "JACK_PROVIDER",
        ] {
            std::env::remove_var(name);
        }
        Self {
            folders,
            programs,
            source,
            tmutil,
            env: Vec::new(),
            world: Rc::new(RefCell::new(World {
                boot: "0000AAAA-0000-0000-0000-000000000001\n",
                ..World::default()
            })),
        }
    }

    pub fn set_env(&mut self, env: &[(&str, &str)]) {
        self.env = env.iter().map(|(n, v)| (n.into(), v.into())).collect();
    }

    pub fn answers(&self, answers: &[(&str, &str)]) {
        let answers = answers.iter();
        let answers = answers.map(|(q, a)| (q.to_string(), a.to_string()));
        self.world.borrow_mut().answers = answers.collect();
    }

    pub fn step(&self) -> Box<dyn Step> {
        let (source, tmutil) = (self.source.clone(), self.tmutil.clone());
        Box::new(Service::pretend(source, tmutil, self.env.clone()))
    }

    /// Only the step of the daemon.
    pub fn go(&self, undo: bool) -> Ended {
        self.go_with(undo, vec![self.step()])
    }

    pub fn go_with(&self, undo: bool, mut steps: Vec<Box<dyn Step>>) -> Ended {
        {
            let mut world = self.world.borrow_mut();
            world.events.clear();
            world.points = 0;
        }
        let outside = Box::new(Terminal(self.world.clone()));
        let mut place = Place::new(self.folders.clone(), self.programs.clone(), outside);
        let ended = catch_unwind(AssertUnwindSafe(|| {
            if undo {
                setup::undo(&mut place, &mut steps)
            } else {
                setup::run(&mut place, &mut steps)
            }
        }));
        let mut world = self.world.borrow_mut();
        (world.stop_at, world.stop_at_number) = (None, None);
        drop(world);
        match ended {
            Ok(Ok(())) => Ended::Well,
            Ok(Err(e)) => Ended::Refused(format!("{e:#}")),
            Err(end) if end.is::<Stopped>() => Ended::Stopped,
            Err(end) => resume_unwind(end),
        }
    }

    pub fn events(&self) -> Vec<String> {
        self.world.borrow().events.clone()
    }

    pub fn points(&self) -> usize {
        self.world.borrow().points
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

    pub fn asked(&self, part: &str) -> bool {
        let events = self.events();
        events
            .iter()
            .any(|e| e.starts_with("ask ") && e.contains(part))
    }

    pub fn says(&self, parts: &[&str]) {
        let said = self.said();
        for part in parts {
            assert!(said.contains(part), "without \"{part}\": {said}");
        }
    }

    pub fn agent(&self) -> Agent {
        Agent::named(
            &self.folders.label,
            self.folders.agents.clone(),
            self.programs.launchctl.clone(),
            self.programs.plutil.clone(),
        )
    }

    pub fn plist(&self) -> PathBuf {
        let name = format!("{}.plist", self.folders.label);
        self.folders.agents.join(name)
    }

    pub fn copy(&self) -> PathBuf {
        self.folders.state.join("bin/jack-pilot")
    }

    pub fn settings(&self) -> PathBuf {
        self.folders.state.join("model.json")
    }
}

/// A wizard with a pretend launchd too. The program that it installs is [`STAND_IN`].
pub struct Mac {
    pub wizard: Wizard,
    pub root: PathBuf,
    /// `None` for one that another process has.
    _launchd: Option<Launchd>,
    _dir: Option<tempfile::TempDir>,
}

impl std::ops::Deref for Mac {
    type Target = Wizard;

    fn deref(&self) -> &Wizard {
        &self.wizard
    }
}

impl std::ops::DerefMut for Mac {
    fn deref_mut(&mut self) -> &mut Wizard {
        &mut self.wizard
    }
}

impl Mac {
    /// Nothing is set up, and the daemon will listen on 10.77.0.10.
    pub fn new() -> Self {
        let mac = Self::without_state();
        std::fs::create_dir(&mac.folders.state).unwrap();
        private_state(&mac.folders.state);
        mac
    }

    /// Without a state folder either.
    pub fn without_state() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["home", "agents", "tools"] {
            std::fs::create_dir(root.join(folder)).unwrap();
        }
        program(&root.join("tools/jack"), Some(ENDS));
        program(&root.join("tools/tmutil"), Some(TMUTIL));
        program(&root.join("tools/plutil"), Some(PLUTIL_TOO));
        program(&root.join("jack-pilot"), Some(STAND_IN));
        let launchd = Launchd::start(&root.join("tools"));
        let mut mac = Self::at(&root);
        mac.listens_on(&["10.77.0.10:7433"]);
        mac._launchd = Some(launchd);
        mac._dir = Some(dir);
        mac
    }

    /// One that is there already, and whose launchd another process has.
    pub fn at(root: &Path) -> Self {
        let (mut folders, mut programs) = pretend_names(root);
        folders.label = "dev.jackpilot.test-pretend-service".into();
        programs.launchctl = root.join("tools/launchctl");
        programs.plutil = root.join("tools/plutil");
        programs.jack = Some(root.join("tools/jack"));
        let (source, tmutil) = (root.join("jack-pilot"), root.join("tools/tmutil"));
        let wizard = Wizard::new(folders, programs, source, tmutil);
        wizard.world.borrow_mut().present = vec![Present {
            interface: "utun4".into(),
            addr: "10.77.0.10".parse().unwrap(),
        }];
        Self {
            wizard,
            root: root.into(),
            _launchd: None,
            _dir: None,
        }
    }

    /// With the step done, and without model settings.
    pub fn installed() -> Self {
        let mac = Self::new();
        mac.answers(&[("Do this now?", "y")]);
        assert_eq!(mac.go(false), Ended::Well);
        mac
    }

    /// Where the daemon says that it listens.
    pub fn listens_on(&self, addrs: &[&str]) {
        let text = serde_json::to_string(addrs).unwrap();
        std::fs::write(self.root.join("listening"), text).unwrap();
    }

    /// What each start of the daemon found in `model.json`: the name of the model, or `nothing`.
    pub fn starts(&self) -> Vec<String> {
        let starts = std::fs::read_to_string(self.root.join("starts")).unwrap_or_default();
        starts.lines().map(Into::into).collect()
    }

    /// What the pretend `launchctl` does at the n-th call of a command from now on.
    pub fn arrange(&self, at: &[(&str, &str)]) {
        arrange(&self.root.join("tools"), at);
    }

    /// The daemon answers, and it is the agent's own.
    pub fn assert_answers(&self) {
        let agent = self.wizard.agent();
        let (launchctl, plutil) = (agent.launchctl, agent.plutil);
        let agent = Agent::installed(&agent.label, agent.folder, launchctl, plutil).unwrap();
        eventually("a daemon that answers", || agent.check(Duration::ZERO).ok());
    }

    /// The names of what is in the state folder.
    pub fn state_files(&self) -> Vec<String> {
        let files = std::fs::read_dir(&self.folders.state).unwrap();
        let names = files.map(|f| f.unwrap().file_name().into_string().unwrap());
        let mut names: Vec<_> = names.collect();
        names.sort();
        names
    }
}

/// Forgets the calls of the pretend `launchctl` in `dir`, and what was to happen at them.
pub fn arrange(dir: &Path, at: &[(&str, &str)]) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let entry = entry.unwrap();
        if entry.file_name().to_string_lossy().starts_with("at-") {
            std::fs::remove_file(entry.path()).unwrap();
        }
    }
    std::fs::write(dir.join("calls"), "").unwrap();
    for (call, line) in at {
        std::fs::write(dir.join(format!("at-{call}")), line).unwrap();
    }
}
