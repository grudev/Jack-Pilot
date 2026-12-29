//! For tests with the real daemon and the real terminal client: a daemon with a stand-in for Jack, a door
//! in front of it, terminals, and the client's program.

#![allow(dead_code)] // No test uses all of it.

use std::fs::{File, OpenOptions, Permissions};
use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, Command, ExitStatus, Stdio};
use std::ptr::null_mut;
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use jack_pilot::cli;
use jack_pilot::jack::guard::Limits;
use jack_pilot::setup::{Folders, Programs};
use jack_pilot::state::{State, NO_BACKUP_MARK};
use jack_pilot_proto::tls::server_config;
use jack_pilot_proto::{Identity, PairingCode};
use serde_json::{json, Value};
use tokio::io::{copy, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::{accept_hdr_async, WebSocketStream};

pub mod folders;
pub mod ntfy;
pub mod phone;
pub mod real_jack;
pub mod service;
pub mod ssh;

pub const DAEMON: &str = env!("CARGO_BIN_EXE_jack-pilot");
const FAKE_JACK: &str = include_str!("../fake_jack/jack.py");
/// Runs the one above, and lets a test decide when a turn goes on.
const JACK: &str = include_str!("jack.py");
/// What the client calls itself.
pub const DEVICE: &str = "Test terminal";
/// Only reached when something is broken.
pub const PATIENCE: Duration = Duration::from_secs(60);
/// The first build of the client on a slow machine.
const BUILD_TIME: Duration = Duration::from_secs(15 * 60);
/// So many times in a row a port is in use only if the program itself is the reason.
const STARTS: usize = 20;

/// How long tests wait for git that are about something else. A daemon waits 20 s for one check of its guard before
/// a start, so the check ends before that. The guard gives up on a hanging question 7 s later than the installed
/// one, up to three times in a start that the installed one would let through: so a start waits 21 s longer.
pub const PATIENT: Limits = Limits {
    question: Duration::from_secs(10),
    all_questions: Duration::from_secs(18),
    call: Duration::from_secs(19),
    before_a_start: Duration::from_secs(11 + 3 * 7),
};

/// Writes a `jack-pilot` into `dir` that has the limits of [`PATIENT`]. The installed one refuses too soon for a
/// test when this Mac is busy. It is this program of tests, see [`as_jack_pilot`].
pub fn patient_pilot(dir: &Path) -> PathBuf {
    let program = dir.join("patient-jack-pilot");
    let tests = std::env::current_exe().unwrap();
    // The third descriptor is the real output: the program of tests writes lines of its own.
    let text = format!(
        "#!/bin/sh\n[ \"$1\" = known ] && exit\nexec '{}' --exact common::as_jack_pilot --nocapture \
         --test-threads=1 -- \"$0\" \"$@\" 3>&1 >/dev/null\n",
        tests.display()
    );
    std::fs::write(&program, text).unwrap();
    std::fs::set_permissions(&program, Permissions::from_mode(0o700)).unwrap();
    // macOS can look at a new program for many seconds before its first start.
    let mut first = Command::new(&program);
    assert!(wait_for(&mut start(first.arg("known")), PATIENCE).success());
    program
}

/// Tests nothing. With arguments after `--`, this program is the `jack-pilot` of [`patient_pilot`].
#[test]
fn as_jack_pilot() {
    let args = std::env::args_os().skip_while(|arg| arg != "--").skip(1);
    let args: Vec<_> = args.collect();
    if args.is_empty() {
        return;
    }
    std::io::stdout().flush().unwrap();
    // SAFETY: only system calls. Nothing else uses the third descriptor.
    unsafe {
        assert_eq!(libc::dup2(3, 1), 1);
        libc::close(3);
    }
    std::process::exit(cli::main_with_limits(args, PATIENT).into());
}

/// Collected output of a process.
pub type Said = Arc<Mutex<Vec<u8>>>;

/// Held while a process starts. `openpty` cannot mark its two ends as not for children, so for a moment
/// a child of another test would get them, and a terminal would not end with its own command.
static STARTING: Mutex<()> = Mutex::new(());

fn start(command: &mut Command) -> Child {
    let _starting = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
    keep_other_files_away(command);
    command.spawn().unwrap()
}

/// macOS cannot open a pipe and mark it close-on-exec in one step. In between, a daemon that starts here would
/// get the pipe of a command that another test runs, and who reads that pipe would wait for the daemon's end.
/// The lock doesn't help: not every command is started with it.
fn keep_other_files_away(command: &mut Command) {
    // SAFETY: the closure makes only system calls that are allowed between fork and exec.
    unsafe {
        command.pre_exec(|| {
            for fd in 3..libc::getdtablesize() {
                libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
            }
            Ok(())
        });
    }
}

fn wait_for(child: &mut Child, time: Duration) -> ExitStatus {
    let deadline = Instant::now() + time;
    loop {
        if let Some(status) = child.try_wait().unwrap() {
            return status;
        }
        if Instant::now() > deadline {
            let _ = child.kill();
            panic!("it does not end");
        }
        thread::sleep(Duration::from_millis(5));
    }
}

/// Collects what comes, until the other end is closed.
fn collect(mut from: impl Read + Send + 'static) -> Said {
    let said = Said::default();
    let all = said.clone();
    thread::spawn(move || {
        let mut some = [0; 4096];
        while let Ok(n @ 1..) = from.read(&mut some) {
            all.lock().unwrap().extend_from_slice(&some[..n]);
        }
    });
    said
}

/// Under load, a terminal of macOS sometimes sends more than one `\r` in front of a `\n`.
pub fn text(said: &Said) -> String {
    let mut text = String::from_utf8_lossy(&said.lock().unwrap()).into_owned();
    while text.contains("\r\n") {
        text = text.replace("\r\n", "\n");
    }
    text
}

/// Waits until there is something, and returns it.
pub fn eventually<T>(what: &str, mut look: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + PATIENCE;
    loop {
        if let Some(found) = look() {
            return found;
        }
        assert!(Instant::now() < deadline, "never: {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

/// When the process with this number started, or `None` if there is none. Both together are one process and
/// no other.
pub fn started(pid: u32) -> Option<(u64, u64)> {
    // SAFETY: the struct has only numbers, for which zero is valid.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    let buffer = (&raw mut info).cast();
    // SAFETY: the buffer is valid for `size` bytes.
    let filled = unsafe { libc::proc_pidinfo(pid as i32, libc::PROC_PIDTBSDINFO, 0, buffer, size) };
    let runs = filled == size && info.pbi_status != libc::SZOMB;
    runs.then_some((info.pbi_start_tvsec, info.pbi_start_tvusec))
}

pub fn until(said: &Said, what: &str) {
    let deadline = Instant::now() + PATIENCE;
    while !text(said).contains(what) {
        assert!(
            Instant::now() < deadline,
            "never said: {what}: {}",
            text(said)
        );
        thread::sleep(Duration::from_millis(5));
    }
}

/// The program of the terminal client, built from the current sources.
///
/// Cargo builds the programs of a package only for the tests of that package. So this asks cargo for the
/// client alone, with the same profile and in the same target folder. That leaves the daemon's program
/// as it is, and running daemons need it. Cargo puts the client in place anew each time, and another test
/// program may be starting it right then, so all of them use a copy that only changes with its content.
pub fn client_program() -> &'static Path {
    static PROGRAM: OnceLock<PathBuf> = OnceLock::new();
    PROGRAM.get_or_init(build_client)
}

pub fn build_client() -> PathBuf {
    let profile_dir = Path::new(DAEMON).parent().unwrap();
    let target = profile_dir.parent().unwrap();
    let profile = match profile_dir.file_name().unwrap().to_str().unwrap() {
        "debug" => "dev",
        other => other,
    };
    let copies = Path::new(env!("CARGO_TARGET_TMPDIR"));
    let copy = copies.join("jack-pilot-client");
    std::fs::create_dir_all(copies).unwrap();
    let mut options = OpenOptions::new();
    options.create(true).truncate(false).write(true);
    let lock = options.open(copies.join("jack-pilot-client.lock")).unwrap();
    lock.lock().unwrap();

    let cargo = std::env::var_os("CARGO").unwrap_or_else(|| env!("CARGO").into());
    let mut build = Command::new(cargo);
    build.current_dir(env!("CARGO_MANIFEST_DIR"));
    build.args(["build", "--locked", "--quiet", "-p", "jack-pilot-client"]);
    build
        .args(["--profile", profile, "--target-dir"])
        .arg(target);
    // What cargo tells a test about its package. A build script that looks at it would run again, here and
    // then in the next build outside.
    for (name, _) in std::env::vars_os() {
        let about_package = [
            "CARGO_PKG_",
            "CARGO_MANIFEST_",
            "CARGO_BIN_",
            "CARGO_CRATE_",
        ];
        let name = name.to_string_lossy();
        if about_package.iter().any(|start| name.starts_with(start)) {
            build.env_remove(&*name);
        }
    }
    build.stdin(Stdio::null()).stdout(Stdio::null());
    let mut build = start(build.stderr(Stdio::piped()));
    let errors = collect(build.stderr.take().unwrap());
    let status = wait_for(&mut build, BUILD_TIME);
    assert!(status.success(), "no client: {}", text(&errors));

    let new = std::fs::read(profile_dir.join("jack-pilot-client")).unwrap();
    if std::fs::read(&copy).ok().as_ref() != Some(&new) {
        let fresh = copies.join("jack-pilot-client.new");
        std::fs::write(&fresh, new).unwrap();
        std::fs::set_permissions(&fresh, Permissions::from_mode(0o755)).unwrap();
        std::fs::rename(&fresh, &copy).unwrap();
    }
    copy
}

/// A command in a terminal window of its own.
pub struct Window {
    child: Child,
    keys: File,
    pub said: Said,
}

impl Window {
    pub fn open(mut command: Command) -> Self {
        let _starting = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
        let (mut master, mut slave) = (0, 0);
        let mut size = libc::winsize {
            ws_row: 60,
            ws_col: 120,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // SAFETY: the places are valid for their types, and the other two may be null.
        let opened =
            unsafe { libc::openpty(&mut master, &mut slave, null_mut(), null_mut(), &mut size) };
        assert_eq!(opened, 0);
        for fd in [master, slave] {
            // SAFETY: it only sets a flag of a descriptor that was just opened.
            let marked = unsafe { libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) };
            assert_eq!(marked, 0);
        }
        // SAFETY: both were just opened, and nothing else owns them.
        let (master, slave) = unsafe { (File::from_raw_fd(master), OwnedFd::from_raw_fd(slave)) };
        let end = || Stdio::from(slave.try_clone().unwrap());
        command.stdin(end()).stdout(end()).stderr(end());
        // SAFETY: both may be called between fork and exec, and take only numbers.
        unsafe {
            command.pre_exec(|| {
                let ours = libc::setsid() >= 0 && libc::ioctl(0, libc::TIOCSCTTY.into(), 0) == 0;
                ours.then_some(()).ok_or_else(std::io::Error::last_os_error)
            });
        }
        keep_other_files_away(&mut command);
        let child = command.spawn().unwrap();
        // With it go the copies of the terminal that it holds.
        drop(command);
        Self {
            child,
            keys: master.try_clone().unwrap(),
            said: collect(master),
        }
    }

    pub fn types(&mut self, keys: &str) {
        self.keys.write_all(keys.as_bytes()).unwrap();
    }

    pub fn is_running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    pub fn end(mut self) -> (ExitStatus, String) {
        let status = wait_for(&mut self.child, PATIENCE);
        // What is still in the terminal arrives a moment later.
        thread::sleep(Duration::from_millis(100));
        (status, text(&self.said))
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

struct Daemon {
    child: Child,
    port: u16,
    pair_port: u16,
    errors: Said,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        // This is SIGKILL: no code of the daemon runs any more.
        let _ = self.child.kill();
        let _ = self.child.wait();
        if thread::panicking() {
            eprintln!("the daemon's log: {}", text(&self.errors));
        }
    }
}

/// Folders, and the daemon that runs with them behind a [`Door`].
pub struct Setup {
    pub root: PathBuf,
    pub door: Door,
    /// The model settings in the environment of the next daemon.
    pub model: Vec<(&'static str, &'static str)>,
    /// The program that the next daemon is.
    pub program: PathBuf,
    running: Option<Daemon>,
    _dir: tempfile::TempDir,
}

impl Drop for Setup {
    /// A Jack outlives its daemon, and would go on to write in a folder that is being deleted.
    fn drop(&mut self) {
        self.running = None;
        // Every Jack has a path below this folder in its command, and nobody else knows the folder.
        let jacks = || {
            let mut jacks = Command::new("/usr/bin/pkill");
            jacks.args(["-KILL", "-f"]).arg(&self.root);
            wait_for(&mut start(&mut jacks), PATIENCE)
        };
        // It fails when there is none left.
        while jacks().success() {
            thread::sleep(Duration::from_millis(10));
        }
    }
}

impl Setup {
    /// With the projects `shop-api` and `work/docs`. Needs a Tokio runtime with several threads.
    pub async fn new(script: Value) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in [
            "alex/shop-api",
            "alex/work/docs",
            "alex/.jack",
            "bin",
            "state",
        ] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let private = |path: &str| {
            std::fs::set_permissions(root.join(path), Permissions::from_mode(0o700)).unwrap();
        };
        private("state");
        std::fs::write(root.join("bin/stand_in.py"), FAKE_JACK).unwrap();
        std::fs::write(root.join("bin/jack"), JACK).unwrap();
        private("bin/jack");
        std::fs::write(root.join("bin/script.json"), script.to_string()).unwrap();
        let projects = [root.join("alex/shop-api"), root.join("alex/work/docs")];
        let trusted = root.join("alex/.jack/trusted-workspaces.json");
        std::fs::write(trusted, json!(projects).to_string()).unwrap();
        // The mark that `tmutil` would leave, so that nothing starts it here.
        let mut mark = Command::new("/usr/bin/xattr");
        mark.args(["-w", NO_BACKUP_MARK.to_str().unwrap(), "test"]);
        let marked = wait_for(&mut start(mark.arg(root.join("state"))), PATIENCE);
        assert!(marked.success());

        let mut state = State::open(&root.join("state")).unwrap();
        let mut config = state.config().clone();
        config.listen.interfaces.clear();
        config.listen.addresses = vec![Ipv4Addr::LOCALHOST.into()];
        config.projects = projects.into();
        state.set_config(config).unwrap();
        drop(state);
        let mut setup = Self {
            program: patient_pilot(&root.join("bin")),
            root,
            door: Door::open().await,
            model: vec![
                ("JACK_BASE_URL", "http://192.0.2.10"),
                ("JACK_MODEL", "example"),
            ],
            running: None,
            _dir: dir,
        };
        setup.start_daemon();
        setup
    }

    /// Starts the daemon and puts it behind the door. The one before is killed.
    pub fn start_daemon(&mut self) {
        self.kill_daemon();
        // The system may give a free port to anybody at any time. So this takes them from below those that
        // it gives away, and what counts is that the daemon says that it got one.
        for _ in 0..STARTS {
            let [a, b, c, d, ..] = *uuid::Uuid::new_v4().as_bytes();
            let port = |a, b| 20_000 + u16::from_be_bytes([a, b]) % 25_000;
            if let Some(daemon) = self.try_start(port(a, b), port(c, d)) {
                let addr = (Ipv4Addr::LOCALHOST, daemon.port).into();
                self.running = Some(daemon);
                return self.door.leads_to(Behind::Address(addr));
            }
        }
        panic!("no port is free");
    }

    fn try_start(&self, port: u16, pair_port: u16) -> Option<Daemon> {
        if port == pair_port {
            return None;
        }
        let file = self.root.join("state/config.json");
        let mut config: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        config["port"] = port.into();
        config["pair_port"] = pair_port.into();
        std::fs::write(&file, config.to_string()).unwrap();
        let mut command = self.daemon_command("run", &[]);
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = start(&mut command);
        let said = collect(child.stdout.take().unwrap());
        let daemon = Daemon {
            errors: collect(child.stderr.take().unwrap()),
            child,
            port,
            pair_port,
        };
        until(&said, "\n");
        (text(&said) == format!("listening on 127.0.0.1:{port}\n")).then_some(daemon)
    }

    /// With the `jack` of this setup in `PATH`, and a home folder of its own. Nothing else of the environment
    /// in which the tests run, which can have the owner's model settings.
    pub fn daemon_command(&self, command: &str, args: &[&str]) -> Command {
        let mut started = match command {
            "run" => Command::new(&self.program),
            _ => Command::new(DAEMON),
        };
        started.arg(command).args(args);
        started.arg("--state").arg(self.root.join("state"));
        let path = [self.root.join("bin"), "/usr/bin".into(), "/bin".into()];
        started
            .env_clear()
            .env("PATH", std::env::join_paths(path).unwrap())
            .env("HOME", self.root.join("alex"))
            .envs(self.model.iter().copied());
        started
    }

    /// As a crash would end it. Nobody is behind the door then.
    pub fn kill_daemon(&mut self) {
        self.door.leads_to(Behind::Nobody);
        self.running = None;
    }

    pub fn daemon_addr(&self) -> SocketAddr {
        (Ipv4Addr::LOCALHOST, self.running.as_ref().unwrap().port).into()
    }

    pub fn daemon_log(&self) -> String {
        text(&self.running.as_ref().unwrap().errors)
    }

    /// The same key as the daemon has, for a stand-in.
    pub fn daemon_identity(&self) -> Identity {
        Identity::load_or_create(&self.root.join("state")).unwrap()
    }

    /// What Jack got, in all sessions.
    pub fn received(&self) -> Vec<String> {
        let received = std::fs::read_to_string(self.root.join("bin/received"));
        let received = received.unwrap_or_default();
        let prompts = received.lines().map(|l| serde_json::from_str(l).unwrap());
        prompts.collect()
    }

    /// Waits until Jack got so many prompts, in all sessions.
    pub fn until_received(&self, count: usize) {
        let what = format!("{count} prompts at Jack");
        eventually(&what, || (self.received().len() >= count).then_some(()));
    }

    /// Ends the step `{"wait": name}` of every Jack.
    pub fn let_go(&self, name: &str) {
        std::fs::write(self.root.join("bin").join(name), "").unwrap();
    }

    /// The numbers of the Jacks that ran this session, in their order.
    pub fn jacks(&self, session: &str) -> Vec<u32> {
        let all = std::fs::read_to_string(self.root.join("bin/started")).unwrap_or_default();
        let all = all
            .lines()
            .map(|l| serde_json::from_str::<Value>(l).unwrap());
        let all = all.filter(|jack| jack["session"] == session);
        all.map(|jack| jack["pid"].as_u64().unwrap().try_into().unwrap())
            .collect()
    }

    /// All messages of a session that the daemon has on its disk, as clients get them.
    pub fn log(&self, session: &str) -> Vec<Value> {
        let folder = self.root.join("state/sessions").join(session);
        let files = std::fs::read_dir(folder).unwrap();
        let files = files.map(|file| file.unwrap().path());
        let mut files: Vec<_> = files
            .filter(|f| f.extension() == Some("log".as_ref()))
            .collect();
        // Each is named after its first number, with zeros in front.
        files.sort();
        let mut messages = Vec::new();
        for file in files {
            let text = std::fs::read_to_string(file).unwrap();
            // The daemon may be writing the last line now.
            let whole = text.rfind('\n').map_or("", |end| &text[..end]);
            // The first line is about the file.
            for line in whole.lines().skip(1) {
                let (seq, message) = line.split_once(' ').unwrap();
                let message: Value = serde_json::from_str(message).unwrap();
                assert_eq!(
                    message["seq"].to_string(),
                    seq,
                    "the log contradicts itself"
                );
                messages.push(message);
            }
        }
        messages
    }

    /// Waits until so many interrupts are on Jack's line, whatever it does with them.
    pub fn until_asked_to_stop(&self, count: usize) {
        eventually(&format!("{count} interrupts on Jack's line"), || {
            (self.asked_to_stop() >= count).then_some(())
        });
    }

    /// Waits until Jack has done what it does with so many interrupts. A turn that is let go before that ends by
    /// itself.
    pub fn until_stops_are_done(&self, count: usize) {
        eventually(&format!("{count} interrupts carried out"), || {
            let done = std::fs::read_to_string(self.root.join("bin/interrupts")).ok()?;
            (done.matches('\n').count() >= count).then_some(())
        });
    }

    pub fn asked_to_stop(&self) -> usize {
        let came = std::fs::read_to_string(self.root.join("bin/came"));
        came.unwrap_or_default().matches('\n').count()
    }

    /// Waits until so many messages in the daemon's log are like this. No client is needed for it.
    pub fn until_logged(
        &self,
        session: &str,
        count: usize,
        what: &str,
        is: impl Fn(&Value) -> bool,
    ) {
        let what = format!("{count} times {what} in the log");
        eventually(&what, || {
            let log = self.log(session);
            (log.iter().filter(|m| is(m)).count() >= count).then_some(())
        });
    }

    /// What the client has on its disk about a session.
    pub fn notes(&self, session: &str) -> Value {
        let file = self.client_dir().join(format!("sessions/{session}.json"));
        // Before the first message there is none.
        let notes = std::fs::read(file).ok();
        notes.map_or(Value::Null, |notes| serde_json::from_slice(&notes).unwrap())
    }

    /// Waits until the client has something on its disk. The number of the last message gets there a moment
    /// after the message was shown.
    pub fn until_kept(&self, session: &str, what: &str, is: impl Fn(&Value) -> bool) {
        let what = format!("{what} on the client's disk");
        eventually(&what, || is(&self.notes(session)).then_some(()));
    }

    /// Opens a pairing on the Mac. The code leads to the door, except for the pairing itself.
    pub fn pairing(&mut self) -> (Window, PairingCode) {
        const WAITING: &str = "Waiting for the phone ...\n";
        for _ in 0..STARTS {
            let mut window = Window::open(self.daemon_command("pair", &[]));
            let deadline = Instant::now() + PATIENCE;
            while !text(&window.said).contains(WAITING) {
                assert!(Instant::now() < deadline, "it shows no code");
                if window.child.try_wait().unwrap().is_some() {
                    break;
                }
                thread::sleep(Duration::from_millis(5));
            }
            let said = text(&window.said);
            let uri = said.lines().find(|l| l.starts_with("jackpilot://"));
            if let (true, Some(uri)) = (said.contains(WAITING), uri) {
                let mut code = PairingCode::parse(uri).unwrap();
                code.port = self.door.port;
                return (window, code);
            }
            // Between two pairings anybody can take that port, but nothing else may go wrong.
            let (_, said) = window.end();
            let pair_port = self.running.as_ref().unwrap().pair_port;
            let in_use = format!("cannot listen on 127.0.0.1 port {pair_port}");
            assert!(said.contains(&in_use), "{said}");
            self.start_daemon();
        }
        panic!("no port is free for pairing");
    }

    /// A client command with its folder in this setup.
    pub fn client(&self, args: &[&str]) -> Client {
        Client::start(self.client_command(args))
    }

    pub fn client_command(&self, args: &[&str]) -> Command {
        self.client_command_in(&self.client_dir(), args)
    }

    /// The command of a client that has its key in this folder.
    pub fn client_command_in(&self, dir: &Path, args: &[&str]) -> Command {
        let mut command = Command::new(client_program());
        command.arg("--dir").arg(dir).args(args);
        // So that a mistake here cannot reach the real folder either.
        command.env("HOME", self.root.join("alex"));
        command
    }

    pub fn client_dir(&self) -> PathBuf {
        self.root.join("client")
    }

    /// Pairs the client, with a yes from the person at the Mac.
    pub fn pair(&mut self) {
        self.pair_as(&self.client_dir(), DEVICE);
    }

    /// The same for a client with its key in this folder.
    pub fn pair_as(&mut self, dir: &Path, name: &str) {
        let open = self.pairing();
        self.pair_with(open, dir, name);
    }

    /// The same with a pairing that is open already. The daemon stays the same, so whoever has connected since
    /// then stays connected.
    pub fn pair_with(&self, (mut window, code): (Window, PairingCode), dir: &Path, name: &str) {
        let command = self.client_command_in(dir, &["--json", "pair", "-", "--name", name]);
        let mut client = Client::start(command);
        client.types(&code.to_uri());
        until(&window.said, "Allow this phone? [y/N] ");
        window.types("y\n");
        let (status, said) = window.end();
        assert!(status.success(), "{said}");
        assert_eq!(client.end(), 0);
    }

    /// Runs a command that has to work, and returns the one object that it prints.
    pub fn ask(&self, args: &[&str]) -> Value {
        let mut client = self.client(&[&["--json"], args].concat());
        assert_eq!(client.end(), 0, "{args:?}: {}", text(&client.said));
        let mut said = client.messages();
        assert_eq!(said.len(), 1, "{args:?}: {said:?}");
        said.remove(0)
    }

    /// Starts a session and returns its id.
    pub fn start_session(&self, name: &str) -> String {
        let started = self.ask(&["start", "shop-api", "--name", name]);
        started["session"]["session"].as_str().unwrap().into()
    }

    pub fn chat(&self, session: &str) -> Client {
        self.client(&["--json", "chat", session])
    }
}

/// A running client. With `--json`, what it prints are messages.
pub struct Client {
    child: Child,
    input: Option<ChildStdin>,
    pub said: Said,
    pub errors: Said,
}

impl Client {
    pub fn start(mut command: Command) -> Self {
        command.stdin(Stdio::piped());
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = start(&mut command);
        Self {
            input: child.stdin.take(),
            said: collect(child.stdout.take().unwrap()),
            errors: collect(child.stderr.take().unwrap()),
            child,
        }
    }

    pub fn types(&mut self, line: &str) {
        self.types_only(&format!("{line}\n"));
    }

    /// Without Enter.
    pub fn types_only(&mut self, keys: &str) {
        let input = self.input.as_mut().unwrap();
        input.write_all(keys.as_bytes()).unwrap();
    }

    /// As Ctrl-C does it.
    pub fn interrupt(&self) {
        // SAFETY: it only takes numbers, and the process is not waited for yet, so the number is its own.
        let sent = unsafe { libc::kill(self.child.id() as i32, libc::SIGINT) };
        assert_eq!(sent, 0);
    }

    pub fn close_input(&mut self) {
        self.input = None;
    }

    pub fn is_running(&mut self) -> bool {
        self.child.try_wait().unwrap().is_none()
    }

    /// With SIGKILL. What it had written before is there afterwards.
    pub fn kill(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
        self.output_ends();
    }

    fn output_ends(&self) {
        // The threads that collect hold the other half until the pipes are at their end.
        let deadline = Instant::now() + PATIENCE;
        while Arc::strong_count(&self.said) + Arc::strong_count(&self.errors) > 2 {
            assert!(Instant::now() < deadline, "its output does not end");
            thread::sleep(Duration::from_millis(1));
        }
    }

    /// Its exit code, when it has ended by itself and all of its output is there.
    pub fn end(&mut self) -> i32 {
        let status = wait_for(&mut self.child, PATIENCE);
        self.output_ends();
        status.code().expect("a signal ended it")
    }

    /// All whole lines so far. Each has to be one JSON object.
    pub fn messages(&self) -> Vec<Value> {
        let said = text(&self.said);
        let whole = said.rfind('\n').map_or("", |end| &said[..end]);
        let messages = whole.lines().map(|line| {
            let message: Value = serde_json::from_str(line).expect(line);
            assert!(message.is_object(), "{line}");
            message
        });
        messages.collect()
    }

    /// Waits until so many messages are like this, and returns the last of them.
    pub fn until(&self, count: usize, what: &str, is: impl Fn(&Value) -> bool) -> Value {
        let deadline = Instant::now() + PATIENCE;
        loop {
            let mut found = self.messages().into_iter().filter(|m| is(m));
            if let Some(message) = found.nth(count - 1) {
                return message;
            }
            assert!(
                Instant::now() < deadline,
                "never {count} times {what}: {:#?} {}",
                self.messages(),
                text(&self.errors)
            );
            thread::sleep(Duration::from_millis(5));
        }
    }

    /// How many messages so far are like this.
    pub fn count(&self, is: impl Fn(&Value) -> bool) -> usize {
        self.messages().iter().filter(|m| is(m)).count()
    }

    /// The messages of the session that were shown, without what the client says about itself.
    pub fn frames(&self) -> Vec<Value> {
        let mut messages = self.messages();
        messages.retain(|m| m["seq"].is_u64() && m["type"] != "ready" && m.get("client").is_none());
        messages
    }

    /// The numbers of the messages in the session, as they were shown.
    pub fn numbers(&self) -> Vec<u64> {
        let messages = self.messages().into_iter();
        let numbered = messages.filter(|m| m["type"] != "ready");
        numbered.filter_map(|m| m["seq"].as_u64()).collect()
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if thread::panicking() {
            eprintln!(
                "the client said: {}{}",
                text(&self.said),
                text(&self.errors)
            );
        }
    }
}

pub type Socket = WebSocketStream<TlsStream<TcpStream>>;
/// Gets each connection with its path.
pub type Host = Arc<dyn Fn(String, Socket) -> BoxFuture<'static, ()> + Send + Sync>;

/// Who answers at a [`Door`].
#[derive(Clone)]
pub enum Behind {
    /// Connections end at once, without a word.
    Nobody,
    Address(SocketAddr),
    /// Somebody without any key, who answers the first message with these bytes.
    Bytes(&'static [u8]),
    /// A stand-in for the daemon with this key, which takes any device.
    Host(Arc<Identity>, Host),
}

/// What happens to the bytes of the daemon on their way to the client.
#[derive(Clone, Copy)]
enum Way {
    Open,
    /// They wait in the door. Those of the client still get to the daemon.
    Held,
    /// After this many more, the connection ends.
    Cut(usize),
}

/// A port that stays the same while what is behind it changes, so that no test has to get a port back
/// that it has given up. It is also the network between the two: it can hold bytes back and cut a
/// connection at any byte, without the key of either.
///
/// The client cannot get around it. The daemon tells it only addresses. The port is the one from the
/// pairing code, and there the door puts its own.
pub struct Door {
    pub port: u16,
    now: Arc<Mutex<Now>>,
}

struct Now {
    behind: Behind,
    /// For all connections since the last cut.
    way: watch::Sender<Way>,
}

impl Door {
    pub async fn open() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let port = listener.local_addr().unwrap().port();
        let now = Arc::new(Mutex::new(Now {
            behind: Behind::Nobody,
            way: watch::Sender::new(Way::Open),
        }));
        let state = now.clone();
        tokio::spawn(async move {
            loop {
                let (tcp, _) = listener.accept().await.unwrap();
                let now = state.lock().unwrap();
                tokio::spawn(pass(tcp, now.behind.clone(), now.way.subscribe()));
            }
        });
        Self { port, now }
    }

    /// From the next connection on.
    pub fn leads_to(&self, behind: Behind) {
        self.now.lock().unwrap().behind = behind;
    }

    pub fn behind(&self) -> Behind {
        self.now.lock().unwrap().behind.clone()
    }

    /// From now on, nothing that the daemon sends gets to the client. Only [`Self::cut_after`] ends this.
    pub fn hold(&self) {
        self.now.lock().unwrap().way.send_replace(Way::Held);
    }

    /// Ends all connections that there are, each when this many more bytes of the daemon have passed.
    /// Nobody is behind the door for new ones.
    pub fn cut_after(&self, bytes: usize) {
        let mut now = self.now.lock().unwrap();
        now.behind = Behind::Nobody;
        now.way.send_replace(Way::Cut(bytes));
        now.way = watch::Sender::new(Way::Open);
    }
}

/// Passes the daemon's bytes on. `false` if the way was cut, and `true` when there are no more.
async fn pour(
    mut from: impl AsyncRead + Unpin,
    mut to: impl AsyncWrite + Unpin,
    mut way: watch::Receiver<Way>,
) -> bool {
    let mut some = [0; 4096];
    // Bytes that were read and not passed on yet.
    let mut waiting = 0..0;
    let mut left = None;
    // Its sender is gone, so nothing changes any more.
    let mut settled = false;
    loop {
        let now = *way.borrow_and_update();
        if let (Way::Cut(bytes), None) = (now, left) {
            left = Some(bytes);
        }
        if left == Some(0) {
            return false;
        }
        let held = matches!(now, Way::Held);
        if held && settled {
            return false; // The door is gone.
        }
        if !waiting.is_empty() && !held {
            let count = waiting.len().min(left.unwrap_or(usize::MAX));
            let end = waiting.start + count;
            if to.write_all(&some[waiting.start..end]).await.is_err() {
                return true;
            }
            left = left.map(|left| left - count);
            waiting.start = end;
            continue;
        }
        tokio::select! {
            changed = way.changed(), if !settled => settled = changed.is_err(),
            // What was read is looked at again above, so nothing passes that came after a `hold`.
            read = from.read(&mut some), if waiting.is_empty() && !held => match read {
                Ok(n @ 1..) => waiting = 0..n,
                _ => return true,
            },
        }
    }
}

async fn pass(mut tcp: TcpStream, behind: Behind, way: watch::Receiver<Way>) {
    match behind {
        Behind::Nobody => {}
        Behind::Address(addr) => {
            if let Ok(mut to) = TcpStream::connect(addr).await {
                let (mut from_client, mut to_client) = tcp.split();
                let (from_daemon, mut to_daemon) = to.split();
                let up = async {
                    let _ = copy(&mut from_client, &mut to_daemon).await;
                    let _ = to_daemon.shutdown().await;
                    Ok(())
                };
                let down = async {
                    if !pour(from_daemon, &mut to_client, way).await {
                        return Err(());
                    }
                    let _ = to_client.shutdown().await;
                    Ok(())
                };
                // Without a cut both have to end, or the last words of the daemon could get lost.
                let _ = tokio::try_join!(up, down);
                let _ = to.shutdown().await;
            }
        }
        Behind::Bytes(answer) => {
            let _ = tcp.read(&mut [0; 4096]).await;
            let _ = tcp.write_all(answer).await;
        }
        Behind::Host(identity, host) => {
            let tls = TlsAcceptor::from(server_config(&identity, |_| true).unwrap());
            let Ok(tls) = tls.accept(tcp).await else {
                return;
            };
            let mut path = String::new();
            #[allow(clippy::result_large_err)] // The library wants it like this.
            let look = |request: &Request, response: Response| -> Result<_, ErrorResponse> {
                path = request.uri().to_string();
                Ok(response)
            };
            if let Ok(ws) = accept_hdr_async(tls, look).await {
                host(path, ws).await;
            }
            return;
        }
    }
    // Explicitly: a process that another test starts can have a copy of it for a moment, and then
    // dropping it would not end the connection.
    let _ = tcp.shutdown().await;
}

/// For a pretend [`jack_pilot::setup::Place`]: folders in `root`, and programs that don't exist.
pub fn pretend_names(root: &Path) -> (Folders, Programs) {
    let folder = |name: &str| root.join(name);
    let folders = Folders {
        state: folder("state"),
        home: folder("home"),
        jack_config: folder("jack_config"),
        agents: folder("agents"),
        label: "dev.jackpilot.test-pretend".into(),
        daemons: folder("daemons"),
        sshd_config: folder("sshd_config"),
        sshd_config_d: folder("sshd_config.d"),
        ssh_own: folder("ssh_own"),
    };
    let program = |name: &str| Path::new("/pretend").join(name);
    let programs = Programs {
        sudo: program("sudo"),
        sw_vers: program("sw_vers"),
        fdesetup: program("fdesetup"),
        pmset: program("pmset"),
        launchctl: program("launchctl"),
        plutil: program("plutil"),
        sshd: program("sshd"),
        sshd_session: program("sshd-session"),
        ssh_keygen: program("ssh-keygen"),
        install: program("install"),
        mv: program("mv"),
        rm: program("rm"),
        sysctl: program("sysctl"),
        dscl: program("dscl"),
        dsmemberutil: program("dsmemberutil"),
        ping: program("ping"),
        open: program("open"),
        socketfilterfw: program("socketfilterfw"),
        jack: None,
    };
    (folders, programs)
}
