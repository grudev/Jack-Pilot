//! The commands `devices` and `revoke`, with the real program and real devices on this machine's
//! loopback address.

use std::fs::{File, Permissions};
use std::io::{self, BufRead, BufReader, ErrorKind, Read};
use std::net::{Ipv4Addr, TcpListener};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{mpsc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use jack_pilot::devices::Device;
use jack_pilot::state::{State, NO_BACKUP_MARK};
use jack_pilot_proto::tls::client_config;
use jack_pilot_proto::{Fingerprint, Identity};
use rustls::pki_types::ServerName;
use rustls::ClientConnection;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{client_async, WebSocketStream};

type Socket = WebSocketStream<TlsStream<TcpStream>>;

const PROGRAM: &str = env!("CARGO_BIN_EXE_jack-pilot");
/// Only reached when something is broken.
const PATIENCE: Duration = Duration::from_secs(60);
/// So many times in a row a port is in use only if the program itself is the reason.
const STARTS: usize = 10;
/// Tells the copy of this test program that is called `jack` what to run.
const RUN: &str = "JACK_PILOT_ADMIN_TEST_RUN";

/// Held while a process starts. `openpty` cannot mark its two ends as not for children, so for a moment
/// a child of another test would get them, and a terminal would not end with its own command.
static STARTING: Mutex<()> = Mutex::new(());

fn start(command: &mut Command) -> Child {
    let _starting = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
    command.spawn().unwrap()
}

fn wait(child: &mut Child) -> ExitStatus {
    let deadline = Instant::now() + PATIENCE;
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

struct Ended {
    good: bool,
    /// What it wrote, on stdout and stderr together if both are the terminal.
    said: String,
}

/// Which streams of a command are a terminal. The others are pipes or empty.
#[derive(Clone, Copy)]
struct Terminal {
    input: bool,
    output: bool,
}

const BOTH: Terminal = Terminal {
    input: true,
    output: true,
};

/// Under load, a terminal of macOS sometimes sends more than one `\r` in front of a `\n`.
fn plain_line_ends(said: &str) -> String {
    let mut said = said.to_string();
    while said.contains("\r\n") {
        said = said.replace("\r\n", "\n");
    }
    said
}

fn run_with(mut command: Command, terminal: Terminal) -> Ended {
    let (mut master, mut child) = {
        let _starting = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
        let (master, slave) = open_terminal();
        let end = |is_terminal: bool, other: Stdio| {
            if is_terminal {
                slave.try_clone().unwrap().into()
            } else {
                other
            }
        };
        command
            .stdin(end(terminal.input, Stdio::null()))
            .stdout(end(terminal.output, Stdio::piped()))
            .stderr(end(true, Stdio::null()));
        let child = command.spawn().unwrap();
        // With it go the copies of the terminal that it holds.
        drop(command);
        (master, child)
    };
    let reader = thread::spawn(move || {
        let mut said = Vec::new();
        // It ends with an error on some systems, when nobody has the other end open any more.
        let _ = master.read_to_end(&mut said);
        said
    });
    let mut piped = String::new();
    if let Some(mut out) = child.stdout.take() {
        out.read_to_string(&mut piped).unwrap();
    }
    let good = wait(&mut child).success();
    let said = String::from_utf8(reader.join().unwrap()).unwrap();
    Ended {
        good,
        said: plain_line_ends(&said) + &piped,
    }
}

fn open_terminal() -> (File, OwnedFd) {
    let (mut master, mut slave) = (0, 0);
    // SAFETY: both places are valid for a number, and the other three may be null.
    let opened = unsafe {
        let (name, settings, size) = (null_mut(), null_mut(), null_mut());
        libc::openpty(&mut master, &mut slave, name, settings, size)
    };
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

/// Free only for now: see [`Setup::start`].
fn free_port() -> u16 {
    let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    free.local_addr().unwrap().port()
}

/// A state folder with some paired devices.
struct Setup {
    dir: tempfile::TempDir,
    /// Where its daemon listens, also after a restart. 0 before the first start.
    port: AtomicU16,
    daemon: Fingerprint,
}

impl Setup {
    fn new(devices: &[(&str, Fingerprint)]) -> Self {
        let mut builder = tempfile::Builder::new();
        let private = builder.permissions(Permissions::from_mode(0o700));
        let dir = private.tempdir().unwrap();
        // The mark that `tmutil` would leave, so that nothing starts it here.
        let mut mark = Command::new("/usr/bin/xattr");
        mark.args(["-w", NO_BACKUP_MARK.to_str().unwrap(), "test"]);
        assert!(wait(&mut start(mark.arg(dir.path()))).success());

        let state = State::open(dir.path()).unwrap();
        for (name, key) in devices {
            let device = Device::new(*key, (*name).into(), "alex".into());
            state.devices().add(device).unwrap();
        }
        let daemon = state.identity().unwrap().fingerprint;
        Self {
            dir,
            port: AtomicU16::new(0),
            daemon,
        }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(PROGRAM);
        command.args(args).arg("--state").arg(self.path());
        // So that a mistake here cannot reach the real folder either.
        command.env("HOME", self.path());
        command
    }

    /// In a terminal, as a person does it.
    fn revoke(&self, device: &str) -> Ended {
        run_with(self.command(&["revoke", device]), BOTH)
    }

    /// Without a terminal, which `devices` does not need.
    fn devices(&self) -> String {
        let mut command = self.command(&["devices"]);
        command.stdin(Stdio::null()).stdout(Stdio::piped());
        let mut child = start(command.stderr(Stdio::piped()));
        let (mut said, mut errors) = (String::new(), String::new());
        let (mut out, mut err) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        out.read_to_string(&mut said).unwrap();
        err.read_to_string(&mut errors).unwrap();
        assert!(wait(&mut child).success(), "{errors}");
        said
    }

    /// Until the program has its port, somebody else can take it. Only when the program says so, and nothing
    /// else is wrong, it gets another one. After a restart somebody else must really have the old one.
    fn start(&self) -> Daemon {
        for _ in 0..STARTS {
            let before = self.port.load(Ordering::SeqCst);
            let port = if before == 0 { free_port() } else { before };
            let (daemon, said) = self.start_on(port);
            if said == format!("listening on 127.0.0.1:{port}\n") {
                self.port.store(port, Ordering::SeqCst);
                return daemon;
            }
            daemon.kill();
            let errors = std::fs::read_to_string(self.errors()).unwrap();
            let in_use = io::Error::from_raw_os_error(libc::EADDRINUSE);
            let error = format!("cannot listen on 127.0.0.1 port {port}: {in_use}");
            assert!(errors.lines().any(|line| line == error), "{said}{errors}");
            assert_eq!(said, "no address to listen on yet, still looking\n");
            if before != 0 {
                // It has to be a stranger, and not what the daemon before left open.
                assert!(!self.serves(before), "it still serves");
                // The devices know this port. If nobody has it, the daemon must be able to take it back.
                match TcpListener::bind((Ipv4Addr::LOCALHOST, before)) {
                    Ok(_) => continue,
                    Err(e) => assert_eq!(e.kind(), ErrorKind::AddrInUse, "{e}"),
                }
            }
            self.port.store(0, Ordering::SeqCst);
        }
        panic!("it says {STARTS} times that its port is in use");
    }

    /// Also returns the line that says where it listens.
    fn start_on(&self, port: u16) -> (Daemon, String) {
        let config = json!({
            "version": 1,
            "listen": {"interfaces": [], "addresses": ["127.0.0.1"]},
            "port": port,
        });
        let file = self.path().join("config.json");
        std::fs::write(&file, config.to_string()).unwrap();
        std::fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();

        let mut command = self.command(&["run"]);
        command.stdin(Stdio::null()).stdout(Stdio::piped());
        // Its log would get in between the lines about the tests.
        command.stderr(File::create(self.errors()).unwrap());
        let mut child = start(&mut command);
        let out = child.stdout.take().unwrap();
        let daemon = Daemon(child);
        let (tell, said) = mpsc::channel();
        thread::spawn(move || {
            let mut line = String::new();
            BufReader::new(out).read_line(&mut line).unwrap();
            let _ = tell.send(line);
        });
        let said = said.recv_timeout(PATIENCE).unwrap();
        (daemon, said)
    }

    /// Whether somebody there completes TLS with the daemon's key.
    fn serves(&self, port: u16) -> bool {
        let Ok(mut tcp) = std::net::TcpStream::connect((Ipv4Addr::LOCALHOST, port)) else {
            return false;
        };
        tcp.set_read_timeout(Some(PATIENCE)).unwrap();
        // The daemon shows its key before it looks at this one, so an unknown one is enough.
        let config = client_config(&Identity::generate().unwrap(), self.daemon).unwrap();
        let mut tls = ClientConnection::new(config, "jack-pilot".try_into().unwrap()).unwrap();
        match tls.complete_io(&mut tcp) {
            Ok(_) => true,
            // What the daemon before left open can also be silent.
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                panic!("port {port} takes connections and does not answer")
            }
            Err(_) => false,
        }
    }

    async fn connect(&self, key: &Identity) -> Result<Socket, WsError> {
        let connecting = async {
            let port = self.port.load(Ordering::SeqCst);
            let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).await?;
            let config = client_config(key, self.daemon).unwrap();
            let name = ServerName::try_from("jack-pilot").unwrap();
            let tls = TlsConnector::from(config).connect(name, tcp).await?;
            let mut ws = client_async("ws://jack-pilot/control", tls).await?.0;
            let hello = json!({"type": "hello", "proto": 1, "client": "test"});
            ws.send(hello.to_string().into()).await?;
            // The first answer shows that the daemon has let it in.
            match ws.next().await {
                Some(Ok(Message::Text(_))) => Ok(ws),
                Some(Err(e)) => Err(e),
                _ => Err(WsError::ConnectionClosed),
            }
        };
        timeout(PATIENCE, connecting).await.unwrap()
    }

    fn list(&self) -> Vec<u8> {
        std::fs::read(self.path().join("devices.json")).unwrap()
    }

    /// The names in the file.
    fn paired(&self) -> Vec<String> {
        let list: Value = serde_json::from_slice(&self.list()).unwrap();
        let devices = list["devices"].as_array().unwrap();
        let names = devices.iter().map(|d| d["name"].as_str().unwrap().into());
        names.collect()
    }

    /// The entries about revoked devices.
    fn revoked(&self) -> Vec<Value> {
        let log = std::fs::read_to_string(self.path().join("audit.log")).unwrap();
        let entries = log.lines().map(|line| serde_json::from_str(line).unwrap());
        let revoked = entries.filter(|e: &Value| e["action"] == "revoked");
        revoked.collect()
    }

    fn socket(&self) -> PathBuf {
        self.path().join("admin.sock")
    }

    /// The log of the daemon that was started last.
    fn errors(&self) -> PathBuf {
        self.path().join("stderr")
    }
}

struct Daemon(Child);

impl Daemon {
    fn kill(mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }

    fn stop(mut self) {
        // SAFETY: it only sends a signal, to a child that has not been waited for.
        assert_eq!(unsafe { libc::kill(self.0.id() as i32, libc::SIGTERM) }, 0);
        assert!(wait(&mut self.0).success());
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

async fn close_code(ws: &mut Socket) -> CloseCode {
    loop {
        match ws.next().await {
            Some(Ok(Message::Close(Some(frame)))) => return frame.code,
            Some(Ok(_)) => {}
            other => panic!("expected a close frame, got {other:?}"),
        }
    }
}

async fn assert_up(ws: &mut Socket) {
    ws.send(Message::Ping("still here".into())).await.unwrap();
    let answer = async {
        loop {
            match ws.next().await {
                Some(Ok(Message::Pong(text))) => return text,
                Some(Ok(Message::Text(_) | Message::Ping(_))) => {}
                other => panic!("expected a pong, got {other:?}"),
            }
        }
    };
    assert_eq!(timeout(PATIENCE, answer).await.unwrap(), "still here");
}

/// Two devices that can connect.
fn two() -> (Identity, Identity, Setup) {
    let (phone, tablet) = (Identity::generate().unwrap(), Identity::generate().unwrap());
    let devices = [("Phone", phone.fingerprint), ("Tablet", tablet.fingerprint)];
    let setup = Setup::new(&devices);
    (phone, tablet, setup)
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_revoke_closes_only_that_device_within_a_second() {
    let (phone, tablet, setup) = two();
    let _daemon = setup.start();
    let mut first = setup.connect(&phone).await.unwrap();
    let mut second = setup.connect(&phone).await.unwrap();
    let mut other = setup.connect(&tablet).await.unwrap();
    let lines = setup.devices();
    assert_eq!(lines.matches("  yes").count(), 2, "{lines}");

    // They notice it by themselves, while the command may still run.
    let closed = tokio::spawn(async move {
        let codes = (close_code(&mut first).await, close_code(&mut second).await);
        (codes, Instant::now())
    });
    let ended = tokio::task::block_in_place(|| setup.revoke("Phone"));
    let done = Instant::now();
    assert!(ended.good, "{}", ended.said);
    let short = phone.fingerprint.short();
    let expected = format!("Revoked Phone ({short}). Its 2 connections are closed.\n");
    assert_eq!(ended.said, expected);
    let (codes, at) = timeout(PATIENCE, closed).await.unwrap().unwrap();
    assert_eq!(codes, (CloseCode::Policy, CloseCode::Policy));
    let late = at.saturating_duration_since(done);
    assert!(late < Duration::from_secs(1), "{late:?}");

    assert!(setup.connect(&phone).await.is_err());
    assert_up(&mut other).await;
    setup.connect(&tablet).await.unwrap();
    assert_eq!(setup.paired(), ["Tablet"]);
    let revoked = setup.revoked();
    assert_eq!(revoked.len(), 1);
    assert_eq!(revoked[0]["who"], "this machine");
    let device = json!({"name": "Phone", "fingerprint": phone.fingerprint.to_string()});
    assert_eq!(revoked[0]["device"], device);
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_a_revoked_device_cannot_come_back() {
    let (phone, tablet, setup) = two();
    let daemon = setup.start();
    setup.connect(&phone).await.unwrap();
    let ended = setup.revoke(&phone.fingerprint.short().to_lowercase());
    assert!(ended.good, "{}", ended.said);
    assert!(setup.connect(&phone).await.is_err());

    // Neither after a stop nor after a kill, which also leaves the socket behind.
    daemon.stop();
    assert!(!setup.socket().exists());
    let daemon = setup.start();
    assert!(setup.connect(&phone).await.is_err());
    setup.connect(&tablet).await.unwrap();
    daemon.kill();
    assert!(setup.socket().exists());
    let _daemon = setup.start();
    assert!(setup.connect(&phone).await.is_err());
    let _connected = setup.connect(&tablet).await.unwrap();
    // The new daemon answers at the place of the old socket.
    assert!(setup.devices().contains("  yes"));
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_revoke_works_without_a_daemon() {
    let (phone, tablet, setup) = two();
    setup.start().kill();
    assert!(setup.socket().exists(), "nobody answers there any more");

    let lines = setup.devices();
    assert_eq!(lines.matches("  no").count(), 2, "{lines}");
    let ended = setup.revoke("Phone");
    assert!(ended.good, "{}", ended.said);
    assert!(
        ended.said.contains("It was not connected."),
        "{}",
        ended.said
    );
    assert_eq!(setup.paired(), ["Tablet"]);
    assert_eq!(setup.revoked().len(), 1);
    let again = setup.revoke("Phone");
    assert!(!again.good);
    assert!(
        again.said.contains("no paired device matches"),
        "{}",
        again.said
    );
    assert_eq!(setup.revoked().len(), 1);

    let _daemon = setup.start();
    assert!(setup.connect(&phone).await.is_err());
    setup.connect(&tablet).await.unwrap();
}

#[test]
fn admin_revoke_waits_for_whoever_holds_the_folder() {
    let (_, _, setup) = two();
    // Like a daemon that has read the list and does not answer yet.
    let state = State::open(setup.path()).unwrap();
    let before = setup.list();
    thread::scope(|s| {
        let revoking = s.spawn(|| setup.revoke("Phone"));
        thread::sleep(Duration::from_millis(700));
        assert!(!revoking.is_finished());
        assert_eq!(setup.list(), before);
        assert!(setup.revoked().is_empty());
        drop(state);
        let ended = revoking.join().unwrap();
        assert!(ended.good, "{}", ended.said);
    });
    assert_eq!(setup.paired(), ["Tablet"]);
}

#[test]
fn admin_a_start_waits_for_a_command_that_holds_the_folder() {
    let (_, _, setup) = two();
    // The system checks a new program when it first runs, and that can take longer than the wait below.
    setup.devices();
    let state = State::open(setup.path()).unwrap();
    thread::scope(|s| {
        let starting = s.spawn(|| setup.start());
        thread::sleep(Duration::from_millis(500));
        drop(state);
        starting.join().unwrap();
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn admin_a_list_that_cannot_be_saved_still_cuts_the_device_off() {
    let (phone, _, setup) = two();
    let _daemon = setup.start();
    let mut ws = setup.connect(&phone).await.unwrap();
    let chmod = |mode| {
        let mode = Permissions::from_mode(mode);
        std::fs::set_permissions(setup.path(), mode).unwrap();
    };
    chmod(0o500);
    let ended = setup.revoke("Phone");
    chmod(0o700);
    assert!(!ended.good);
    assert!(ended.said.contains("still in the file"), "{}", ended.said);
    let code = timeout(PATIENCE, close_code(&mut ws)).await.unwrap();
    assert_eq!(code, CloseCode::Policy);
    assert!(setup.connect(&phone).await.is_err());
    assert_eq!(setup.paired(), ["Phone", "Tablet"]);

    // What it says about a second try holds.
    let ended = setup.revoke("Phone");
    assert!(ended.said.contains("no paired device"), "{}", ended.said);
    assert_eq!(setup.paired(), ["Tablet"]);
}

#[test]
fn admin_nothing_is_revoked_without_a_record() {
    let (_, _, setup) = two();
    let log = setup.path().join("audit.log");
    let before = setup.list();
    let daemon = setup.start();
    std::fs::set_permissions(&log, Permissions::from_mode(0o644)).unwrap();
    let ended = setup.revoke("Phone");
    assert!(!ended.good);
    assert!(ended.said.contains("nothing was revoked"), "{}", ended.said);
    assert!(ended.said.contains("audit.log"), "{}", ended.said);
    assert!(setup.devices().contains("Phone"));
    daemon.stop();
    assert_eq!(setup.list(), before);
}

#[test]
fn admin_an_ambiguous_name_changes_nothing() {
    let keys = [1, 2, 3].map(|n| Fingerprint([n; 32]));
    let setup = Setup::new(&[("Phone", keys[0]), ("Phone", keys[1]), ("Tablet", keys[2])]);
    let before = setup.list();
    let refuses = || {
        let ended = setup.revoke("Phone");
        assert!(!ended.good);
        for key in &keys[..2] {
            assert!(ended.said.contains(&key.short()), "{}", ended.said);
        }
        assert!(!ended.said.contains("Tablet"), "{}", ended.said);
        assert_eq!(setup.list(), before);
        assert!(setup.revoked().is_empty());
    };
    refuses();
    let daemon = setup.start();
    refuses();
    daemon.stop();
    refuses();

    let ended = setup.revoke(&keys[1].short());
    assert!(ended.good, "{}", ended.said);
    assert_eq!(setup.paired(), ["Phone", "Tablet"]);
}

#[test]
fn admin_a_fingerprint_can_begin_with_dashes() {
    let dashes: Vec<u8> = [0xfb, 0xef, 0xbe].repeat(11);
    let mut like_help = [7; 32];
    like_help[..2].copy_from_slice(&[0xfa, 0x10]);
    let keys = [
        Fingerprint(dashes[..32].try_into().unwrap()),
        Fingerprint([0xf9; 32]),
        Fingerprint(like_help),
    ];
    let setup = Setup::new(&[("Phone", keys[0]), ("Tablet", keys[1]), ("Old", keys[2])]);
    for (key, begin) in keys.iter().zip(["--", "-", "-h"]) {
        let full = key.to_string();
        assert!(full.starts_with(begin), "{full}");
        let ended = setup.revoke(&full);
        assert!(
            ended.good && ended.said.starts_with("Revoked "),
            "{}",
            ended.said
        );
    }
    assert!(setup.paired().is_empty());
}

#[test]
fn admin_trust_commands_refuse_without_a_terminal() {
    let (_, _, setup) = two();
    let before = setup.list();
    for (input, output) in [(true, false), (false, true), (false, false)] {
        let command = setup.command(&["revoke", "Phone"]);
        let ended = run_with(command, Terminal { input, output });
        assert!(!ended.good, "{}", ended.said);
        assert!(
            ended.said.contains("only runs in a terminal"),
            "{}",
            ended.said
        );
    }
    assert_eq!(setup.list(), before);
    assert!(setup.revoked().is_empty());
}

#[test]
fn admin_trust_commands_refuse_below_jack() {
    let (_, _, setup) = two();
    let before = setup.list();
    let folder = tempfile::tempdir().unwrap();
    // The other one shows that it is the name that counts.
    for (name, refused) in [("jack", true), ("jill", false)] {
        let parent = folder.path().join(name);
        std::fs::copy(std::env::current_exe().unwrap(), &parent).unwrap();
        let mut command = Command::new(parent);
        command
            .args(["--exact", "parent_of_a_shell", "--ignored", "--nocapture"])
            .env("HOME", setup.path())
            .env(RUN, setup.path());
        let ended = run_with(command, BOTH);
        assert_eq!(!ended.good, refused, "{}", ended.said);
        assert_eq!(ended.said.contains("does not run from Jack"), refused);
        assert_eq!(setup.list() == before, refused);
        assert_eq!(setup.revoked().is_empty(), refused);
    }
}

#[test]
#[ignore = "runs in a copy of this program, started by the test above"]
fn parent_of_a_shell() {
    let Some(dir) = std::env::var_os(RUN) else {
        return;
    };
    // The way of a shell tool. With something left to do, the shell stays between the two.
    let mut shell = Command::new("/bin/sh");
    shell.args([
        "-c",
        r#""$0" revoke Phone --state "$1"; code=$?; exit $code"#,
    ]);
    let status = wait(&mut start(shell.arg(PROGRAM).arg(dir)));
    std::process::exit(status.code().unwrap_or(1));
}

#[test]
fn admin_socket_is_private_to_the_user() {
    let (_, _, setup) = two();
    let daemon = setup.start();
    let meta = std::fs::symlink_metadata(setup.socket()).unwrap();
    assert!(meta.file_type().is_socket());
    assert_eq!(meta.permissions().mode() & 0o777, 0o600);
    let folder = std::fs::metadata(setup.path()).unwrap();
    assert_eq!(folder.permissions().mode() & 0o777, 0o700);
    daemon.stop();
    assert!(!setup.socket().exists());
}

#[test]
fn admin_names_cannot_control_the_terminal() {
    let key = Fingerprint([1; 32]);
    let setup = Setup::new(&[("Pho\u{202e}ne\u{1b}[31m\n", key)]);
    let shown = r"Pho\u202ene\u001b[31m\u000a";
    let lines = setup.devices();
    assert!(lines.contains(shown), "{lines}");
    assert_eq!(lines.lines().count(), 2, "{lines}");
    // As it is shown, it can also be typed.
    let ended = setup.revoke(shown);
    assert!(ended.good, "{}", ended.said);
    assert!(ended.said.contains(shown), "{}", ended.said);
}

#[test]
fn admin_a_folder_without_a_list_stays_as_it_is() {
    let mut builder = tempfile::Builder::new();
    let private = builder.permissions(Permissions::from_mode(0o700));
    let dir = private.tempdir().unwrap();
    for folder in [dir.path().to_path_buf(), dir.path().join("missing")] {
        let mut command = Command::new(PROGRAM);
        command.args(["revoke", "Phone", "--state"]).arg(folder);
        let ended = run_with(command, BOTH);
        assert!(!ended.good);
        assert!(
            ended.said.contains("no device was ever paired"),
            "{}",
            ended.said
        );
    }
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
}

#[test]
fn admin_only_the_line_ends_lose_their_returns() {
    let said = "one\r\ntwo\r\r\nthree\r\r\r\n\r\nfo\rur\n\rfive\r";
    let plain = "one\ntwo\nthree\n\nfo\rur\n\rfive\r";
    assert_eq!(plain_line_ends(said), plain);
}

#[test]
fn admin_help_lists_the_commands() {
    let help = |args: &[&str]| {
        let mut command = Command::new(PROGRAM);
        let out = command.args(args).stdout(Stdio::piped());
        let mut child = start(out);
        let mut said = String::new();
        let mut out = child.stdout.take().unwrap();
        out.read_to_string(&mut said).unwrap();
        assert!(wait(&mut child).success());
        said
    };
    let said = help(&["--help"]);
    let commands: Vec<_> = said
        .lines()
        .skip_while(|line| *line != "Commands:")
        .skip(1)
        .take_while(|line| !line.is_empty())
        .map(|line| line.split_whitespace().next().unwrap())
        .collect();
    assert_eq!(
        commands,
        ["run", "devices", "revoke", "pair", "setup", "doctor", "help"],
        "{said}"
    );
    assert!(help(&["revoke", "--help"]).contains("--state"));
    assert!(help(&["doctor", "--help"]).contains("--json"));
}
