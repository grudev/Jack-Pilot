//! The command `pair`, with the real program in a terminal, a real daemon and a phone that this test
//! plays, on this machine's loopback address.

use std::fs::{File, Permissions};
use std::io::{self, ErrorKind, Read, Write};
use std::net::{Ipv4Addr, TcpListener};
use std::os::fd::{FromRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::{Child, Command, ExitStatus, Stdio};
use std::ptr::null_mut;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use futures_util::{SinkExt, StreamExt};
use jack_pilot::state::{State, NO_BACKUP_MARK};
use jack_pilot_proto::tls::client_config;
use jack_pilot_proto::{Identity, PairingCode, PROTO};
use qrcode::render::unicode::Dense1x2;
use qrcode::{EcLevel, QrCode};
use rustls::pki_types::ServerName;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{client_async, WebSocketStream};

type Socket = WebSocketStream<TlsStream<TcpStream>>;
type Said = Arc<Mutex<Vec<u8>>>;

const PROGRAM: &str = env!("CARGO_BIN_EXE_jack-pilot");
/// Only reached when something is broken.
const PATIENCE: Duration = Duration::from_secs(60);
/// So many times in a row a port is in use only if the program itself is the reason.
const STARTS: usize = 10;
/// So many codes in a row have another size than the one before only if something is broken.
const SIZES: usize = 50;
const WAITING: &str = "Waiting for the phone ...\n";
const QUESTION: &str = "Allow this phone? [y/N] ";

/// Held while a process starts. `openpty` cannot mark its two ends as not for children, so for a moment
/// a child of another test would get them, and a terminal would not end with its own command.
static STARTING: Mutex<()> = Mutex::new(());

fn start(command: &mut Command) -> Child {
    let _starting = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
    command.spawn().unwrap()
}

/// What it writes to stdout, until it ends.
fn output(command: &mut Command) -> String {
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let out = start(command).wait_with_output().unwrap();
    String::from_utf8_lossy(&out.stdout).into_owned()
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
fn plain_line_ends(said: &str) -> String {
    let mut said = said.to_string();
    while said.contains("\r\n") {
        said = said.replace("\r\n", "\n");
    }
    said
}

fn text(said: &Said) -> String {
    plain_line_ends(&String::from_utf8_lossy(&said.lock().unwrap()))
}

fn until(said: &Said, what: &str) {
    let deadline = Instant::now() + PATIENCE;
    while !text(said).contains(what) {
        assert!(Instant::now() < deadline, "never said: {what}");
        thread::sleep(Duration::from_millis(5));
    }
}

fn open_terminal(columns: u16, lines: u16) -> (File, OwnedFd) {
    let (mut master, mut slave) = (0, 0);
    let mut size = libc::winsize {
        ws_row: lines,
        ws_col: columns,
        ws_xpixel: 0,
        ws_ypixel: 0,
    };
    // SAFETY: the places are valid for their types, and the other two may be null.
    let opened = unsafe {
        let (name, settings) = (null_mut(), null_mut());
        libc::openpty(&mut master, &mut slave, name, settings, &mut size)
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

/// A command in a terminal window of its own, with Ctrl-C and everything.
struct Window {
    child: Child,
    keys: File,
    said: Said,
}

impl Window {
    fn open(mut command: Command, columns: u16, lines: u16) -> Self {
        let _starting = STARTING.lock().unwrap_or_else(PoisonError::into_inner);
        let (master, slave) = open_terminal(columns, lines);
        let end = || Stdio::from(slave.try_clone().unwrap());
        command.stdin(end()).stdout(end()).stderr(end());
        // SAFETY: all of these may be called between fork and exec, and take only numbers.
        unsafe {
            command.pre_exec(|| {
                // As a shell starts its background jobs. They must end the command all the same.
                libc::signal(libc::SIGINT, libc::SIG_IGN);
                libc::signal(libc::SIGHUP, libc::SIG_IGN);
                // The terminal then sends its signals to this process.
                let ours = libc::setsid() >= 0 && libc::ioctl(0, libc::TIOCSCTTY.into(), 0) == 0;
                ours.then_some(()).ok_or_else(std::io::Error::last_os_error)
            });
        }
        let child = command.spawn().unwrap();
        // With it go the copies of the terminal that it holds.
        drop(command);
        Self {
            child,
            keys: master.try_clone().unwrap(),
            said: collect(master),
        }
    }

    fn types(&mut self, keys: &str) {
        self.keys.write_all(keys.as_bytes()).unwrap();
    }

    /// Whether it shows a code, with everything around it. If not, it has ended.
    fn opens(&mut self) -> bool {
        let deadline = Instant::now() + PATIENCE;
        while !text(&self.said).contains(WAITING) {
            if self.child.try_wait().unwrap().is_some() {
                return false;
            }
            assert!(Instant::now() < deadline, "it shows no code");
            thread::sleep(Duration::from_millis(5));
        }
        true
    }

    /// The code on the screen, when everything around it is there too.
    fn code(&self) -> PairingCode {
        until(&self.said, WAITING);
        PairingCode::parse(&self.uri()).unwrap()
    }

    fn uri(&self) -> String {
        let said = text(&self.said);
        let mut lines = said.lines().filter(|l| l.starts_with("jackpilot://"));
        let uri = lines.next().unwrap().to_string();
        assert!(lines.next().is_none());
        uri
    }

    /// Whether it was a good end, and everything it said.
    fn end(mut self) -> (bool, String) {
        let good = wait(&mut self.child).success();
        // What is still in the terminal arrives a moment later.
        thread::sleep(Duration::from_millis(100));
        (good, text(&self.said))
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
    /// Only open while a command waits for a phone: see [`Setup::pair_in`].
    pair_port: u16,
    /// Both of its outputs.
    said: Said,
    errors: Said,
}

impl Daemon {
    /// Its folder is free for the next one afterwards.
    fn kill(&mut self) {
        self.child.kill().unwrap();
        self.child.wait().unwrap();
    }

    /// Whether it has the port for pairing itself, also if it does not answer there.
    fn pairs(&self) -> bool {
        let mut lsof = Command::new("/usr/sbin/lsof");
        lsof.args(["-nP", "-a", "-p", &self.child.id().to_string()]);
        let out = output(lsof.args(["-iTCP", "-sTCP:LISTEN"]));
        let has = |port| out.contains(&format!(":{port} (LISTEN)"));
        // Otherwise the list does not show what it should.
        assert!(has(self.port), "{out}");
        has(self.pair_port)
    }
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// The main port and the one for pairing. Free only for now: see [`Setup::start`].
fn free_ports() -> [u16; 2] {
    // Both at the same time, so that they are not the same.
    let free = [(); 2].map(|()| TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap());
    free.map(|l| l.local_addr().unwrap().port())
}

/// Whether somebody has it now.
fn is_taken(port: u16) -> bool {
    match TcpListener::bind((Ipv4Addr::LOCALHOST, port)) {
        Ok(_) => false,
        Err(e) => {
            assert_eq!(e.kind(), ErrorKind::AddrInUse, "{e}");
            true
        }
    }
}

/// What the program says when somebody else has the port.
fn in_use(port: u16) -> String {
    let in_use = io::Error::from_raw_os_error(libc::EADDRINUSE);
    format!("cannot listen on 127.0.0.1 port {port}: {in_use}\n")
}

struct Setup {
    dir: tempfile::TempDir,
}

impl Setup {
    fn new() -> Self {
        let mut builder = tempfile::Builder::new();
        let private = builder.permissions(Permissions::from_mode(0o700));
        let dir = private.tempdir().unwrap();
        // The mark that `tmutil` would leave, so that nothing starts it here.
        let mut mark = Command::new("/usr/bin/xattr");
        mark.args(["-w", NO_BACKUP_MARK.to_str().unwrap(), "test"]);
        assert!(wait(&mut start(mark.arg(dir.path()))).success());
        Self { dir }
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    fn command(&self, command: &str) -> Command {
        command_for(command, self.path(), self.path())
    }

    /// Until the program has its port, somebody else can take it. Only when the program says so, and somebody
    /// really has it, it gets another one.
    fn start(&self) -> Daemon {
        let mut ports = free_ports();
        for _ in 0..STARTS {
            let mut daemon = self.start_on(ports);
            let port = daemon.port;
            until(&daemon.said, "\n");
            let said = text(&daemon.said);
            if said == format!("listening on 127.0.0.1:{port}\n") {
                return daemon;
            }
            assert_eq!(said, "no address to listen on yet, still looking\n");
            until(&daemon.errors, &in_use(port));
            daemon.kill();
            // If nobody has it any more, the program must be able to take it.
            if is_taken(port) {
                ports = free_ports();
            }
        }
        panic!("it says {STARTS} times that its port is in use");
    }

    fn start_on(&self, [port, pair_port]: [u16; 2]) -> Daemon {
        let config = json!({
            "version": 1,
            "listen": {"interfaces": [], "addresses": ["127.0.0.1"]},
            "port": port,
            "pair_port": pair_port,
        });
        let file = self.path().join("config.json");
        std::fs::write(&file, config.to_string()).unwrap();
        std::fs::set_permissions(&file, Permissions::from_mode(0o600)).unwrap();

        let mut command = self.command("run");
        command.env("JACK_BASE_URL", "http://192.0.2.10");
        command.env("JACK_MODEL", "example");
        command.stdin(Stdio::null());
        command.stdout(Stdio::piped()).stderr(Stdio::piped());
        let mut child = start(&mut command);
        let said = collect(child.stdout.take().unwrap());
        let errors = collect(child.stderr.take().unwrap());
        Daemon {
            child,
            port,
            pair_port,
            said,
            errors,
        }
    }

    fn pair(&self, daemon: &mut Daemon) -> Window {
        self.pair_in(daemon, 120, 60)
    }

    /// Until a command asks for it, and between two of them, somebody else can take the port for pairing.
    /// Only when the program says so, and somebody else really has it, a new daemon gets other ports.
    fn pair_in(&self, daemon: &mut Daemon, columns: u16, lines: u16) -> Window {
        for _ in 0..STARTS {
            let mut window = Window::open(self.command("pair"), columns, lines);
            if window.opens() {
                return window;
            }
            let (good, said) = window.end();
            let why = in_use(daemon.pair_port);
            let error = format!("error: the port for pairing cannot be opened: {why}");
            assert!(!good && said == error, "{said}");
            // It has to be a stranger, and not what the pairing before left open.
            assert!(!daemon.pairs(), "it still has its port for pairing");
            // If nobody has it any more, the same daemon must be able to take it.
            if is_taken(daemon.pair_port) {
                daemon.kill();
                *daemon = self.start();
            }
        }
        panic!("it says {STARTS} times that its port for pairing is in use");
    }

    /// The names in the file.
    fn paired(&self) -> Vec<String> {
        let list = std::fs::read(self.path().join("devices.json")).unwrap();
        let list: Value = serde_json::from_slice(&list).unwrap();
        let devices = list["devices"].as_array().unwrap().iter();
        let names = devices.map(|d| d["name"].as_str().unwrap().into());
        names.collect()
    }

    fn audit(&self) -> String {
        std::fs::read_to_string(self.path().join("audit.log")).unwrap()
    }
}

fn command_for(command: &str, dir: &Path, home: &Path) -> Command {
    let mut started = Command::new(PROGRAM);
    started.arg(command).arg("--state").arg(dir);
    // So that a mistake here cannot reach the real folder either.
    started.env("HOME", home);
    started
}

async fn tls(
    code: &PairingCode,
    port: u16,
    key: &Identity,
) -> std::io::Result<TlsStream<TcpStream>> {
    let config = client_config(key, code.fingerprint).unwrap();
    let tcp = TcpStream::connect((code.addrs[0], port)).await?;
    let name = ServerName::try_from("jack-pilot").unwrap();
    let connecting = TlsConnector::from(config).connect(name, tcp);
    timeout(PATIENCE, connecting).await.unwrap()
}

async fn reply(ws: &mut Socket) -> Result<Value, WsError> {
    match timeout(PATIENCE, ws.next()).await.unwrap() {
        Some(Ok(Message::Text(text))) => Ok(serde_json::from_str(&text).unwrap()),
        Some(Err(e)) => Err(e),
        _ => Err(WsError::ConnectionClosed),
    }
}

/// Sends the request of a phone and returns the first reply.
async fn request(code: &PairingCode, key: &Identity, sent: &str, name: &str) -> (Socket, Value) {
    let tls = tls(code, code.pair_port, key).await.unwrap();
    let mut ws = client_async("ws://jack-pilot/pair", tls).await.unwrap().0;
    let request = json!({"proto": PROTO, "secret": sent, "device_name": name});
    ws.send(request.to_string().into()).await.unwrap();
    let first = reply(&mut ws).await.unwrap();
    (ws, first)
}

/// The secret as the code has it.
fn secret_in(uri: &str) -> String {
    let start = uri.find("&s=").unwrap() + 3;
    uri[start..].split('&').next().unwrap().into()
}

/// The main port, as a phone uses it later.
async fn control(code: &PairingCode, key: &Identity) -> Result<Value, WsError> {
    let tls = tls(code, code.port, key).await?;
    let mut ws = client_async("ws://jack-pilot/control", tls).await?.0;
    let hello = json!({"type": "hello", "proto": PROTO, "client": "test"});
    ws.send(hello.to_string().into()).await?;
    reply(&mut ws).await
}

/// See `does_not_serve` in `src/net/tests.rs`: a copy of a closed listener can still take a connection
/// for a moment, but nobody answers it with the key of the daemon.
async fn is_closed(code: &PairingCode) -> bool {
    let key = Identity::generate().unwrap();
    tls(code, code.pair_port, &key).await.is_err()
}

async fn closes(code: &PairingCode) {
    let begin = Instant::now();
    while !is_closed(code).await {
        // The daemon only has to notice that the command is gone.
        assert!(begin.elapsed() < Duration::from_secs(5), "it stays open");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn pair_a_paired_key_works_on_the_main_port() {
    let setup = Setup::new();
    let mut daemon = setup.start();
    let phone = Identity::generate().unwrap();
    let mut window = setup.pair(&mut daemon);
    let code = window.code();
    assert_eq!((code.port, code.pair_port), (daemon.port, daemon.pair_port));
    assert!(text(&window.said).contains(&code.fingerprint.short()));
    assert!(control(&code, &phone).await.is_err(), "not paired yet");

    // Typed before there is a question, so it is no answer to it.
    window.types("y\ny\n");
    thread::sleep(Duration::from_millis(200));
    let secret = secret_in(&window.uri());
    let (mut ws, first) = request(&code, &phone, &secret, "My Android").await;
    assert_eq!(first["type"], "confirming");
    until(&window.said, QUESTION);
    let key = phone.fingerprint.short();
    let question = format!("\"My Android\" wants to pair. Its key {key}. {QUESTION}");
    assert!(text(&window.said).contains(&question));
    thread::sleep(Duration::from_millis(300));
    assert!(window.child.try_wait().unwrap().is_none());
    assert!(setup.paired().is_empty());
    assert!(control(&code, &phone).await.is_err(), "nobody has agreed");

    window.types("y\n");
    assert_eq!(reply(&mut ws).await.unwrap()["type"], "paired");
    let (good, said) = window.end();
    assert!(good, "{said}");
    assert!(
        said.ends_with(&format!("\nPaired My Android ({key}).\n")),
        "{said}"
    );
    assert!(is_closed(&code).await);
    assert_eq!(setup.paired(), ["My Android"]);
    assert_eq!(control(&code, &phone).await.unwrap()["type"], "ready");
}

#[tokio::test(flavor = "multi_thread")]
async fn pair_ctrl_c_and_every_other_end_of_the_terminal_close_the_port() {
    let setup = Setup::new();
    let mut daemon = setup.start();
    for asked in [false, true] {
        for end in ["Ctrl-C", "closed window", "killed"] {
            let mut window = setup.pair(&mut daemon);
            let code = window.code();
            assert!(!is_closed(&code).await, "it must be open first");
            let mut phone = None;
            if asked {
                let key = Identity::generate().unwrap();
                let secret = secret_in(&window.uri());
                phone = Some(request(&code, &key, &secret, "My Android").await.0);
                until(&window.said, QUESTION);
            }
            match end {
                "Ctrl-C" => window.types("\x03"),
                "killed" => window.child.kill().unwrap(),
                _ => {
                    // What the system sends to the program of a window that is closed.
                    let pid = window.child.id() as i32;
                    // SAFETY: it only sends a signal, to a child that has not been waited for.
                    assert_eq!(unsafe { libc::kill(pid, libc::SIGHUP) }, 0);
                }
            }
            assert!(!wait(&mut window.child).success());
            closes(&code).await;
            if let Some(mut ws) = phone {
                assert_eq!(reply(&mut ws).await.unwrap()["type"], "refused");
            }
        }
    }
    assert!(setup.paired().is_empty());
}

#[tokio::test(flavor = "multi_thread")]
async fn pair_the_secret_is_only_in_the_code() {
    let setup = Setup::new();
    let mut daemon = setup.start();
    let mut window = setup.pair(&mut daemon);
    let (code, uri) = (window.code(), window.uri());
    let secret = secret_in(&uri);
    let processes = output(Command::new("/bin/ps").args(["-axww", "-o", "args="]));
    assert!(processes.contains(setup.path().to_str().unwrap()));

    let key = Identity::generate().unwrap();
    // One that is almost right, and one that carries the secret where a log could show it.
    let (_ws, first) = request(&code, &key, &format!("{secret}x"), "My Android").await;
    assert_eq!(first["type"], "refused");
    let (_ws, first) = request(&code, &key, "wrong", &format!("@{secret}")).await;
    assert_eq!(first["type"], "refused");
    let (mut ws, first) = request(&code, &key, &secret, "My Android").await;
    assert_eq!(first["type"], "confirming");
    until(&window.said, QUESTION);
    window.types("n\n");
    let last = reply(&mut ws).await.unwrap();
    assert_eq!(last["type"], "refused");
    let (good, said) = window.end();
    assert!(!good);
    assert!(
        said.ends_with("error: no device was added: refused on the Mac\n"),
        "{said}"
    );
    assert!(setup.paired().is_empty());

    until(&daemon.errors, "no longer listening on");
    let logs = text(&daemon.said) + &text(&daemon.errors);
    let audit = setup.audit();
    // The places that are searched do have something about this pairing.
    assert!(logs.contains("refused to pair") && audit.contains("pairing_refused"));
    let mut places = vec![logs, audit, processes, last.to_string()];
    places.push(said.replace(&uri, ""));
    for entry in std::fs::read_dir(setup.path()).unwrap() {
        let entry = entry.unwrap();
        if entry.file_type().unwrap().is_file() {
            let file = std::fs::read(entry.path()).unwrap();
            places.push(String::from_utf8_lossy(&file).into_owned());
        }
    }
    // Not with the place in the message, which would then show the secret.
    let found = places
        .iter()
        .filter(|place| place.contains(&secret))
        .count();
    assert_eq!(found, 0, "the secret is somewhere else too");
}

/// The picture of the code that this window shows, and the columns and lines that it needs.
fn picture(window: &Window) -> (String, (u16, u16)) {
    let code = QrCode::with_error_correction_level(window.uri(), EcLevel::L).unwrap();
    let picture = code.render::<Dense1x2>().build();
    let columns = picture.lines().next().unwrap().chars().count() as u16;
    let lines = picture.lines().count() as u16 + 2;
    (picture, (columns, lines))
}

/// Whether a window of this size shows the picture. It must be the right one, and only there if it fits.
fn shows_picture(window: &Window, columns: u16, lines: u16) -> bool {
    window.code();
    let (expected, needed) = picture(window);
    let fits = columns >= needed.0 && lines >= needed.1;
    let said = text(&window.said);
    let shown = said.lines().filter_map(|line| {
        let line = line.strip_prefix("\x1b[38;5;16;48;5;231m")?;
        line.strip_suffix("\x1b[0m")
    });
    // Not with the picture in the message, which would then show the secret.
    let shown = shown.collect::<Vec<_>>().join("\n");
    assert!(shown == if fits { &expected[..] } else { "" });
    assert_eq!(said.contains("\x1b[38"), fits);
    assert_eq!(said.contains("too small"), !fits);
    assert!(said.contains("jackpilot://pair?"));
    fits
}

#[test]
fn pair_a_small_terminal_shows_only_the_text() {
    let setup = Setup::new();
    let mut daemon = setup.start();
    let window = setup.pair(&mut daemon);
    assert!(shows_picture(&window, 120, 60));
    let mut size = picture(&window).1;
    drop(window);

    for (fewer_columns, fewer_lines) in [(0, 0), (1, 0), (0, 1)] {
        // The code is another one each time, and some secrets pack tighter than others. Each window is
        // checked against its own code, until one was made for exactly the size that its code has.
        let met = (0..SIZES).any(|_| {
            let (columns, lines) = (size.0 - fewer_columns, size.1 - fewer_lines);
            let window = setup.pair_in(&mut daemon, columns, lines);
            shows_picture(&window, columns, lines);
            let made_for = std::mem::replace(&mut size, picture(&window).1);
            made_for == size
        });
        assert!(met, "the size of the code is another one each time");
    }
}

#[test]
fn pair_only_the_line_ends_lose_their_returns() {
    let said = "one\r\ntwo\r\r\nthree\r\r\r\n\r\nfo\rur\n\rfive\r";
    let plain = "one\ntwo\nthree\n\nfo\rur\n\rfive\r";
    assert_eq!(plain_line_ends(said), plain);
}

#[test]
fn pair_without_a_daemon_says_how_to_start_one() {
    let setup = Setup::new();
    let missing = setup.path().join("missing");
    // The second folder was in use, but nothing holds it now.
    drop(State::open(setup.path()).unwrap());
    for dir in [&missing, setup.path()] {
        let window = Window::open(command_for("pair", dir, setup.path()), 120, 60);
        let (good, said) = window.end();
        assert!(!good && said.contains("no daemon is running"), "{said}");
        assert!(said.contains("`jack-pilot run`"), "{said}");
    }
    assert!(!missing.exists());
}

#[test]
fn pair_only_runs_in_a_terminal() {
    let setup = Setup::new();
    let _daemon = setup.start();
    let mut command = setup.command("pair");
    command.stdin(Stdio::null());
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = start(&mut command);
    let (said, errors) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
    let (said, errors) = (collect(said), collect(errors));
    assert!(!wait(&mut child).success());
    until(&errors, "only runs in a terminal");
    assert_eq!(text(&said), "");
}
