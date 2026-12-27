//! The local channel between the command line and the running daemon: a Unix socket in the state folder
//! that only this user can open.
//!
//! Every message is one line of JSON. The command line sends a [`Request`], and the daemon answers with
//! a [`Reply`]. The connection stays open until the last answer, so a command that has to ask the person
//! something first can get more messages in both directions before that. Only [`Request::Pair`] does.
//!
//! The lock of the state folder decides who carries out a request, and not the socket, which a killed
//! daemon leaves behind. Whoever holds the lock is the only one that knows and changes the list. So if
//! no daemon runs, the command line takes the lock and works on the files itself, and a daemon that
//! starts at that moment reads the list only afterwards.

use std::fs::{File, Permissions, TryLockError};
use std::io::{self, BufRead, BufReader, ErrorKind, Read, Write};
use std::net::SocketAddr;
use std::os::fd::AsRawFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use jack_pilot_proto::Fingerprint;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixSocket};
use tokio::sync::{oneshot, watch};
use tokio::task::{spawn_blocking, JoinHandle, JoinSet};
use tokio::time::{sleep, timeout};

use crate::audit::{self, Audit, Who};
use crate::control::{Test, Tested, Tests};
use crate::devices::{self, Device, Devices, Revoked};
use crate::net::Live;
use crate::pair::{self, Pairs};
use crate::state::State;

const SOCKET: &str = "admin.sock";
/// What fits into `sockaddr_un` on macOS, without the zero byte at the end.
const MAX_SOCKET_PATH: usize = 103;
/// Far longer than any real name, also with every character escaped.
const MAX_REQUEST: usize = 64 << 10;
/// Thousands of devices. It only keeps a broken daemon from filling the memory.
const MAX_REPLY: u64 = 16 << 20;
/// For one message to arrive or to leave.
const MESSAGE_TIME: Duration = Duration::from_secs(5);
/// For the daemon to carry out a request. It may have to wait for the disk.
const ANSWER_TIME: Duration = Duration::from_secs(30);
/// How long the folder may be locked without a daemon that answers. A stopping daemon needs some
/// seconds.
const LOCKED_TIME: Duration = Duration::from_secs(15);
/// Commands at the same time. More of them wait.
const MAX_TALKS: usize = 16;
/// The most that a test of a device may wait, for each of its two parts.
const LONGEST_TEST: Duration = Duration::from_secs(5 * 60);
/// For the open conversations when the daemon stops.
const STOP_TIME: Duration = Duration::from_secs(1);

#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Request {
    Devices,
    /// Where the daemon listens now. It only reads.
    Status,
    Revoke {
        /// A name, or a fingerprint in its short or its full form.
        device: String,
    },
    /// Open the port for a new device. The daemon answers with [`Reply::PairingOpen`], maybe with
    /// [`Reply::MayPair`], which waits for an [`Answer`], and then with how it ended.
    Pair,
    /// Send a test to one device, and wait until it has confirmed it. For a person at the terminal, like
    /// [`Request::Pair`], and the command has to check that.
    Test {
        device: Fingerprint,
        test: Test,
        /// How long the device may take to connect.
        connect_ms: u64,
        /// And then to confirm.
        answer_ms: u64,
    },
}

/// What the person at the Mac says to [`Reply::MayPair`].
#[derive(Serialize, Deserialize)]
pub(crate) struct Answer {
    pub allow: bool,
}

/// No `Debug`: one of them has the secret.
#[derive(Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub(crate) enum Reply {
    Devices {
        devices: Vec<Listed>,
    },
    Status {
        listening: Vec<SocketAddr>,
    },
    Revoked {
        device: Listed,
        /// How many connections it had.
        closed: usize,
    },
    /// More than one device matches, and nothing was changed.
    Ambiguous {
        devices: Vec<Listed>,
    },
    /// No device matches.
    Unknown,
    PairingOpen {
        /// With the secret, so only for the terminal.
        code: String,
        /// Of this Mac.
        fingerprint: Fingerprint,
    },
    /// The secret was right. Nothing more happens without an [`Answer`].
    MayPair {
        /// As the device sent it, so not safe to print.
        name: String,
        fingerprint: Fingerprint,
    },
    Paired {
        name: String,
        fingerprint: Fingerprint,
        /// False if the device had gone away before it could hear that it is paired.
        told: bool,
    },
    /// Nothing was changed.
    AlreadyPaired {
        /// The one it has in the list.
        name: String,
        fingerprint: Fingerprint,
    },
    NotPaired {
        reason: String,
    },
    Tested {
        tested: Tested,
        /// Whether the device has ever been connected.
        seen: bool,
    },
    /// For the person at the Mac: it can name files.
    Failed {
        reason: String,
    },
}

#[derive(Serialize, Deserialize)]
pub(crate) struct Listed {
    /// As the device sent it, so not safe to print.
    pub name: String,
    pub fingerprint: Fingerprint,
    pub paired_at: u64,
    pub last_seen: Option<u64>,
    pub connected: bool,
}

/// A text that a device chose, made safe for a terminal: what is invisible or controls the terminal
/// becomes visible.
pub(crate) fn printable(text: &str) -> String {
    let mut out = String::new();
    audit::escape_unseen(text, &mut out);
    out
}

/// Carries out the requests, in the daemon or in a command that holds the folder itself.
#[derive(Clone)]
struct Desk {
    devices: Devices,
    audit: Audit,
    /// `None` without a daemon.
    live: Option<Live>,
    /// Where the daemon listens now. `None` without a daemon.
    listening: Option<Listening>,
    tests: Tests,
}

/// The addresses of the open entrance, as they change.
type Listening = watch::Receiver<Vec<SocketAddr>>;

impl Desk {
    fn new(state: &State, live: Option<Live>, listening: Option<Listening>, tests: Tests) -> Self {
        Self {
            devices: state.devices(),
            audit: state.audit(),
            live,
            listening,
            tests,
        }
    }

    /// Waits for the disk.
    fn answer(&self, request: &Request) -> Reply {
        match request {
            Request::Devices => Reply::Devices {
                devices: self.listed(self.devices.list()),
            },
            Request::Status => match &self.listening {
                Some(listening) => Reply::Status {
                    listening: listening.borrow().clone(),
                },
                None => Reply::Failed {
                    reason: "no daemon runs".into(),
                },
            },
            Request::Revoke { device } => self.revoke(device),
            Request::Pair => Reply::Failed {
                reason: "only a running daemon can pair a device".into(),
            },
            Request::Test { .. } => Reply::Failed {
                reason: "only a running daemon can send a test".into(),
            },
        }
    }

    fn find(&self, device: &Fingerprint) -> Option<Device> {
        let mut devices = self.devices.list().into_iter();
        devices.find(|d| d.fingerprint == *device)
    }

    async fn test(&self, device: Fingerprint, test: Test, times: [u64; 2]) -> Reply {
        if self.find(&device).is_none() {
            return Reply::Unknown;
        }
        let [connect, answer] = times.map(|ms| Duration::from_millis(ms).min(LONGEST_TEST));
        let tested = self.tests.send(&device, test, connect, answer).await;
        // Again, because it may have been revoked meanwhile.
        match self.find(&device) {
            Some(device) => Reply::Tested {
                tested,
                seen: device.last_seen.is_some(),
            },
            None => Reply::Unknown,
        }
    }

    fn revoke(&self, wanted: &str) -> Reply {
        let mut found = matching(self.devices.list(), wanted);
        if found.len() > 1 {
            let devices = self.listed(found);
            return Reply::Ambiguous { devices };
        }
        let Some(device) = found.pop() else {
            // If an earlier try could not save the list, the device is only missing in memory.
            return not_paired(self.devices.flush());
        };
        // Before it is revoked, so that it still says whether the device is connected.
        let device = self.list_one(device);
        let live = self.live.as_ref();
        let by = Who::ThisMachine;
        let revoked = self
            .devices
            .revoke(&device.fingerprint, by, &self.audit, live, |_| {});
        let (closed, saved) = match revoked {
            Revoked::Done { closed, saved } => (closed, saved),
            // A phone was faster.
            Revoked::NotPaired(saved) => return not_paired(saved),
            Revoked::AskerNotPaired => return Reply::Unknown,
            Revoked::NotRecorded(e) => {
                return Reply::Failed {
                    reason: format!("nothing was revoked: {e:#}"),
                }
            }
        };
        match saved {
            Ok(()) => Reply::Revoked { device, closed },
            Err(e) if live.is_some() => Reply::Failed {
                reason: format!("{e:#}. Run the command again"),
            },
            // The first message is about a daemon that goes on without the device.
            Err(e) => {
                let causes: Vec<_> = e.chain().skip(1).map(ToString::to_string).collect();
                Reply::Failed {
                    reason: format!("the device is still paired: {}", causes.join(": ")),
                }
            }
        }
    }

    fn listed(&self, devices: Vec<Device>) -> Vec<Listed> {
        devices.into_iter().map(|d| self.list_one(d)).collect()
    }

    fn list_one(&self, device: Device) -> Listed {
        let live = self.live.as_ref();
        Listed {
            connected: live.is_some_and(|live| live.count(&device.fingerprint) > 0),
            name: device.name,
            fingerprint: device.fingerprint,
            paired_at: device.paired_at,
            last_seen: device.last_seen,
        }
    }
}

fn not_paired(saved: Result<()>) -> Reply {
    match saved {
        Ok(()) => Reply::Unknown,
        Err(e) => Reply::Failed {
            reason: format!("the list of devices is not saved: {e:#}"),
        },
    }
}

/// The devices that somebody can mean by this. A device picks its own name, which can look like the
/// short fingerprint of another one. So only a full fingerprint is always clear.
fn matching(devices: Vec<Device>, wanted: &str) -> Vec<Device> {
    let full: Option<Fingerprint> = wanted.parse().ok();
    if let Some(device) = devices.iter().find(|d| Some(d.fingerprint) == full) {
        return vec![device.clone()];
    }
    let fits = |d: &Device| {
        d.name == wanted
            // What `jack-pilot devices` shows.
            || printable(&d.name) == wanted
            || d.fingerprint.short().eq_ignore_ascii_case(wanted)
    };
    devices.into_iter().filter(fits).collect()
}

/// The daemon's end, not open to anybody yet. Dropping it removes the file.
pub(crate) struct Socket {
    socket: UnixSocket,
    file: SocketFile,
}

/// Only for whoever holds the lock of the folder, or it could remove the socket of the next daemon.
struct SocketFile(PathBuf);

impl Drop for SocketFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

impl Socket {
    pub fn bind(state: &State) -> Result<Self> {
        let path = socket_path(state.dir())?;
        let failed = || format!("cannot create the socket {}", path.display());
        // The lock is held, so a socket that is there belongs to a daemon that was killed.
        match std::fs::symlink_metadata(&path) {
            Ok(old) if old.file_type().is_socket() => {
                std::fs::remove_file(&path).with_context(failed)?;
            }
            Ok(_) => bail!("{} is in the way: it is not a socket", path.display()),
            Err(e) if e.kind() == ErrorKind::NotFound => {}
            Err(e) => return Err(e).with_context(failed),
        }
        let socket = UnixSocket::new_stream().with_context(failed)?;
        socket.bind(&path).with_context(failed)?;
        let file = SocketFile(path.clone());
        // The system creates it with the rights that the umask leaves. Nobody can connect with those:
        // that takes a `listen`, which comes later.
        std::fs::set_permissions(&path, Permissions::from_mode(0o600)).with_context(failed)?;
        Ok(Self { socket, file })
    }
}

fn socket_path(dir: &Path) -> Result<PathBuf> {
    let path = dir.join(SOCKET);
    let length = path.as_os_str().as_bytes().len();
    ensure!(
        length <= MAX_SOCKET_PATH,
        "the path of the state folder is too long: {} has {length} bytes, and macOS allows a socket \
         only {MAX_SOCKET_PATH}",
        path.display()
    );
    Ok(path)
}

/// Answers the commands. Dropping it ends it too, but only [`Admin::close`] waits for that.
pub(crate) struct Admin {
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Admin {
    pub fn open(
        socket: Socket,
        state: &State,
        live: Live,
        listening: Listening,
        tests: Tests,
    ) -> Result<Self> {
        Self::open_for(this_user(), socket, state, live, listening, tests)
    }

    /// Only `user` gets an answer. It is an argument because a test cannot be somebody else.
    fn open_for(
        user: u32,
        socket: Socket,
        state: &State,
        live: Live,
        listening: Listening,
        tests: Tests,
    ) -> Result<Self> {
        let Socket { socket, file } = socket;
        let listener = socket
            .listen(MAX_TALKS as u32)
            .with_context(|| format!("cannot listen on {}", file.0.display()))?;
        let desk = Desk::new(state, Some(live), Some(listening), tests);
        let pairs = Arc::new(Pairs::new(state)?);
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(serve(listener, file, desk, pairs, user, stopped));
        Ok(Self { stop, task })
    }

    pub async fn close(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn serve(
    listener: UnixListener,
    file: SocketFile,
    desk: Desk,
    pairs: Arc<Pairs>,
    user: u32,
    mut stopped: oneshot::Receiver<()>,
) {
    let mut talks = JoinSet::new();
    loop {
        tokio::select! {
            // Also when the `Admin` is dropped.
            _ = &mut stopped => break,
            Some(_) = talks.join_next() => {}
            accepted = listener.accept(), if talks.len() < MAX_TALKS => match accepted {
                Ok((stream, _)) => {
                    talks.spawn(talk(desk.clone(), pairs.clone(), user, stream));
                }
                Err(e) => {
                    // Not `eprintln`, which panics when nobody reads it any more.
                    let _ = writeln!(io::stderr(), "cannot accept a command: {e}");
                    // Too many open files, for example. That does not pass at once.
                    sleep(Duration::from_secs(1)).await;
                }
            }
        }
    }
    drop(listener);
    // Before `desk`, which keeps the folder locked.
    drop(file);
    let rest = async { while talks.join_next().await.is_some() {} };
    let _ = timeout(STOP_TIME, rest).await;
}

async fn talk(desk: Desk, pairs: Arc<Pairs>, user: u32, stream: tokio::net::UnixStream) {
    if !is_user(&stream, user) {
        return;
    }
    let mut link = Link::new(stream);
    let reply = match link.receive().await {
        Ok(Request::Pair) => return pairs.converse(link).await,
        Ok(Request::Test {
            device,
            test,
            connect_ms,
            answer_ms,
        }) => tokio::select! {
            reply = desk.test(device, test, [connect_ms, answer_ms]) => reply,
            // The command says nothing more, so it is gone. Then nobody wants to know, and the device must not
            // get a test when it connects later.
            _ = read_message::<Answer>(&mut link.read) => return,
        },
        // It goes on to its end, even if nobody waits for the answer any more.
        Ok(request) => match spawn_blocking(move || desk.answer(&request)).await {
            Ok(reply) => reply,
            Err(_) => Reply::Failed {
                reason: "the daemon failed while it carried this out".into(),
            },
        },
        Err(e) => Reply::Failed {
            reason: format!("{e:#}"),
        },
    };
    let _ = link.send(&reply).await;
}

pub(crate) type Reader = tokio::io::BufReader<OwnedReadHalf>;
pub(crate) type Writer = OwnedWriteHalf;

/// The daemon's side of one conversation.
pub(crate) struct Link {
    pub read: Reader,
    pub write: Writer,
}

impl Link {
    pub fn new(stream: tokio::net::UnixStream) -> Self {
        let (read, write) = stream.into_split();
        let read = tokio::io::BufReader::new(read);
        Self { read, write }
    }

    async fn receive<T: DeserializeOwned>(&mut self) -> Result<T> {
        timeout(MESSAGE_TIME, read_message(&mut self.read))
            .await
            .context("the request did not arrive in time")?
    }

    async fn send(&mut self, message: &impl Serialize) -> Result<()> {
        send_message(&mut self.write, message).await
    }
}

/// Waits without a time limit. An error if the command has gone away.
pub(crate) async fn read_message<T: DeserializeOwned>(read: &mut Reader) -> Result<T> {
    let mut line = Vec::new();
    let mut limited = read.take(MAX_REQUEST as u64);
    limited.read_until(b'\n', &mut line).await?;
    ensure!(line.ends_with(b"\n"), "the request is cut off or too long");
    serde_json::from_slice(&line).context("the daemon does not know this request")
}

pub(crate) async fn send_message(write: &mut Writer, message: &impl Serialize) -> Result<()> {
    let line = encode(message)?;
    timeout(MESSAGE_TIME, write.write_all(&line)).await??;
    Ok(())
}

fn encode(message: &impl Serialize) -> Result<Vec<u8>> {
    // JSON has no line breaks inside a text.
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    Ok(line)
}

/// The mode of the file keeps others out already. This also holds if somebody changes it.
fn is_user(socket: &impl AsRawFd, user: u32) -> bool {
    peer(socket).is_ok_and(|peer| peer == user)
}

fn this_user() -> u32 {
    // SAFETY: geteuid takes no arguments, touches no memory and cannot fail.
    unsafe { libc::geteuid() }
}

fn peer(socket: &impl AsRawFd) -> io::Result<u32> {
    let (mut user, mut group) = (0, 0);
    // SAFETY: the socket is open during the call, and both places are valid for a number.
    let result = unsafe { libc::getpeereid(socket.as_raw_fd(), &mut user, &mut group) };
    if result == 0 {
        Ok(user)
    } else {
        Err(io::Error::last_os_error())
    }
}

/// Has a request carried out: by the daemon if one runs, and otherwise here.
pub(crate) fn ask(dir: &Path, request: &Request) -> Result<Reply> {
    let dir = same_path(dir)?;
    let deadline = Instant::now() + LOCKED_TIME;
    loop {
        // Opening the state would create what is missing, in any folder that somebody names by mistake.
        let list = dir.join(devices::FILE);
        if !is_locked(&dir) && !list.try_exists().unwrap_or(true) {
            bail!(
                "no device was ever paired here: there is no {}",
                list.display()
            );
        }
        if let Some(state) = try_open(&dir)? {
            return Ok(Desk::new(&state, None, None, Tests::default()).answer(request));
        }
        if let Some(stream) = connect(&dir, deadline)? {
            return converse(stream, request);
        }
    }
}

/// Whether a daemon answers on the socket of this folder. Unlike [`ask`] this never opens or locks the
/// state and creates nothing, so it cannot answer in the daemon's place or keep one from starting.
pub(crate) fn daemon_answers(dir: &Path, limit: Duration) -> bool {
    daemon_devices(dir, limit).is_some()
}

/// Where the daemon of this folder listens, asked like [`daemon_answers`]. `None` if none answers, and
/// `Some(None)` if one does that does not know the question, because it is older than this program.
pub(crate) fn daemon_status(dir: &Path, limit: Duration) -> Option<Option<Vec<SocketAddr>>> {
    match ask_running(dir, &Request::Status, limit) {
        Ok(Reply::Status { listening }) => Some(Some(listening)),
        Ok(Reply::Failed { .. }) => Some(None),
        _ => None,
    }
}

/// The paired devices as the daemon of this folder knows them. `None` if none answers.
pub(crate) fn daemon_devices(dir: &Path, limit: Duration) -> Option<Vec<Listed>> {
    match ask_running(dir, &Request::Devices, limit) {
        Ok(Reply::Devices { devices }) => Some(devices),
        _ => None,
    }
}

/// Has the daemon of this folder send a test to a device. Returns when the device has confirmed it, or when one
/// of the two times is over.
pub(crate) fn send_test(
    dir: &Path,
    device: Fingerprint,
    test: Test,
    connect: Duration,
    answer: Duration,
) -> Result<Reply> {
    let request = Request::Test {
        device,
        test,
        connect_ms: connect.as_millis() as u64,
        answer_ms: answer.as_millis() as u64,
    };
    ask_running(dir, &request, connect + answer + ANSWER_TIME)
}

/// One question to a daemon that runs, and nothing else.
fn ask_running(dir: &Path, request: &Request, limit: Duration) -> Result<Reply> {
    let path = socket_path(&same_path(dir)?)?;
    let mut stream = UnixStream::connect(path)?;
    ensure!(is_user(&stream, this_user()), "another user's daemon");
    // A limit of nothing is refused.
    let limit = limit.max(Duration::from_millis(1));
    stream.set_write_timeout(Some(limit))?;
    stream.set_read_timeout(Some(limit))?;
    stream.write_all(&encode(request)?)?;
    let mut line = Vec::new();
    BufReader::new(stream)
        .take(MAX_REPLY)
        .read_until(b'\n', &mut line)?;
    Ok(serde_json::from_slice(&line)?)
}

/// As `State` does it, so that both find the same socket.
fn same_path(dir: &Path) -> Result<PathBuf> {
    Ok(std::path::absolute(dir)?.components().collect())
}

/// One try, for a folder that is locked. `None` after a short wait if nobody answers yet.
fn connect(dir: &Path, deadline: Instant) -> Result<Option<UnixStream>> {
    match UnixStream::connect(socket_path(dir)?) {
        Ok(stream) => {
            ensure!(
                is_user(&stream, this_user()),
                "the daemon belongs to another user. Nothing was changed"
            );
            return Ok(Some(stream));
        }
        // The daemon is just starting or stopping, or this is another command like this one.
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::ConnectionRefused) => {}
        Err(e) => return Err(e).context("cannot reach the daemon"),
    }
    ensure!(
        Instant::now() < deadline,
        "a daemon uses {}, but it does not answer. Nothing was changed",
        dir.display()
    );
    thread::sleep(Duration::from_millis(50));
    Ok(None)
}

/// The command's side of a pairing.
pub(crate) struct Pairing(BufReader<UnixStream>);

impl Pairing {
    /// `None` if no daemon runs. This never creates a folder.
    pub fn open(dir: &Path) -> Result<Option<Self>> {
        let dir = same_path(dir)?;
        let deadline = Instant::now() + LOCKED_TIME;
        while is_locked(&dir) {
            if let Some(mut stream) = connect(&dir, deadline)? {
                stream.set_write_timeout(Some(MESSAGE_TIME))?;
                // The daemon ends each wait by itself. This is for one that hangs.
                let longest = pair::LIFETIME + pair::QUESTION_TIME + ANSWER_TIME;
                stream.set_read_timeout(Some(longest))?;
                stream.write_all(&encode(&Request::Pair)?)?;
                return Ok(Some(Self(BufReader::new(stream))));
            }
        }
        Ok(None)
    }

    pub fn next(&mut self) -> Result<Reply> {
        let mut line = Vec::new();
        let read = (&mut self.0).take(MAX_REPLY).read_until(b'\n', &mut line);
        ensure!(
            read.is_ok() && line.ends_with(b"\n"),
            "the daemon does not answer any more. See if the device was added: jack-pilot devices"
        );
        // Without the reason, which can quote the secret.
        let reply = serde_json::from_slice(&line).ok();
        reply.context("the daemon gave an answer that does not fit")
    }

    /// To answer from another thread.
    pub fn answerer(&self) -> Result<impl FnOnce(bool) + Send + 'static> {
        let mut stream = self.0.get_ref().try_clone()?;
        Ok(move |allow| {
            // If it fails, the daemon is gone, and `next` says so.
            if let Ok(line) = encode(&Answer { allow }) {
                let _ = stream.write_all(&line);
            }
        })
    }
}

/// `None` if another process holds the folder.
pub(crate) fn try_open(dir: &Path) -> Result<Option<State>> {
    match State::open(dir) {
        Ok(state) => return Ok(Some(state)),
        Err(_) if is_locked(dir) => return Ok(None),
        Err(_) => {}
    }
    // Either something else is wrong, or the other process has let go just now. The second try tells.
    match State::open(dir) {
        Err(_) if is_locked(dir) => Ok(None),
        other => other.map(Some),
    }
}

fn is_locked(dir: &Path) -> bool {
    let tried = File::open(dir).map(|folder| folder.try_lock());
    matches!(tried, Ok(Err(TryLockError::WouldBlock)))
}

fn converse(mut stream: UnixStream, request: &Request) -> Result<Reply> {
    let line = encode(request)?;
    ensure!(line.len() <= MAX_REQUEST, "this is too long for a name");
    stream.set_write_timeout(Some(MESSAGE_TIME))?;
    stream.set_read_timeout(Some(ANSWER_TIME))?;
    let mut line_back = Vec::new();
    let mut exchange = || -> Result<Reply> {
        stream.write_all(&line)?;
        BufReader::new((&stream).take(MAX_REPLY)).read_until(b'\n', &mut line_back)?;
        ensure!(line_back.ends_with(b"\n"), "it broke off");
        Ok(serde_json::from_slice(&line_back)?)
    };
    exchange().context(match request {
        Request::Devices | Request::Status | Request::Pair | Request::Test { .. } => {
            "no answer from the daemon"
        }
        Request::Revoke { .. } => {
            "no answer from the daemon, so the device may still be paired. See: jack-pilot devices"
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::tests::{open, private_tempdir, refusal};
    use crate::state::NO_BACKUP_MARK;

    fn device(n: u8, name: &str) -> Device {
        Device::new(Fingerprint([n; 32]), name.into(), "alex".into())
    }

    fn nowhere() -> Listening {
        watch::channel(Vec::new()).1
    }

    fn mode(path: &Path) -> u32 {
        let meta = std::fs::symlink_metadata(path).unwrap();
        meta.permissions().mode() & 0o777
    }

    /// Sends some bytes and returns the answer.
    fn send(path: &Path, bytes: &[u8]) -> Reply {
        let mut stream = UnixStream::connect(path).unwrap();
        // It stops reading a message that is too long, and then this fails.
        let _ = stream.write_all(bytes);
        let mut line = Vec::new();
        BufReader::new(stream).read_until(b'\n', &mut line).unwrap();
        serde_json::from_slice(&line).unwrap()
    }

    #[tokio::test]
    async fn admin_nobody_connects_before_the_socket_is_private() {
        let tmp = private_tempdir();
        let state = open(tmp.path()).unwrap();
        let path = tmp.path().join(SOCKET);
        let socket = Socket::bind(&state).unwrap();
        assert_eq!(mode(&path), 0o600);
        let refused = UnixStream::connect(&path).unwrap_err();
        assert_eq!(refused.kind(), ErrorKind::ConnectionRefused);

        let admin =
            Admin::open(socket, &state, Live::default(), nowhere(), Tests::default()).unwrap();
        assert!(UnixStream::connect(&path).is_ok());
        admin.close().await;
        assert!(!path.exists());
    }

    #[test]
    fn admin_only_an_old_socket_is_replaced() {
        let tmp = private_tempdir();
        let state = open(tmp.path()).unwrap();
        let path = tmp.path().join(SOCKET);
        drop(std::os::unix::net::UnixListener::bind(&path).unwrap());
        drop(Socket::bind(&state).unwrap());

        std::fs::write(&path, "mine").unwrap();
        let error = refusal(Socket::bind(&state));
        assert!(error.contains("in the way"), "{error}");
        assert_eq!(std::fs::read(&path).unwrap(), b"mine");
    }

    #[test]
    fn admin_a_path_too_long_for_a_socket_is_named() {
        let tmp = private_tempdir();
        let room = MAX_SOCKET_PATH - tmp.path().as_os_str().len() - SOCKET.len() - 2;
        let longest = tmp.path().join("a".repeat(room));
        drop(Socket::bind(&open(&longest).unwrap()).unwrap());

        let state = open(&tmp.path().join("a".repeat(room + 1))).unwrap();
        let error = refusal(Socket::bind(&state));
        assert!(error.contains("too long"), "{error}");
        assert!(error.contains(state.dir().to_str().unwrap()), "{error}");
    }

    #[test]
    fn admin_only_the_same_user_is_let_in() {
        let (a, _b) = UnixStream::pair().unwrap();
        assert!(is_user(&a, this_user()));
        // If the system does not say who it is, it is nobody.
        assert!(!is_user(&File::open("/dev/null").unwrap(), this_user()));
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn admin_another_user_gets_no_answer_and_changes_nothing() {
        let tmp = private_tempdir();
        let state = open(tmp.path()).unwrap();
        state.devices().add(device(1, "Phone")).unwrap();
        let request = Request::Revoke {
            device: "Phone".into(),
        };
        // The daemon expects somebody else, so this test is the stranger. Then it is the right one, which
        // shows that the same request works.
        for (user, let_in) in [(this_user() + 1, false), (this_user(), true)] {
            let socket = Socket::bind(&state).unwrap();
            let admin = Admin::open_for(
                user,
                socket,
                &state,
                Live::default(),
                nowhere(),
                Tests::default(),
            )
            .unwrap();
            let mut stream = UnixStream::connect(tmp.path().join(SOCKET)).unwrap();
            stream.set_read_timeout(Some(ANSWER_TIME)).unwrap();
            // Both can fail when the daemon hangs up.
            let _ = stream.write_all(&encode(&request).unwrap());
            let mut answer = Vec::new();
            let _ = stream.read_to_end(&mut answer);
            admin.close().await;

            assert_eq!(!answer.is_empty(), let_in);
            assert_eq!(state.devices().list().is_empty(), let_in);
            let log = std::fs::read_to_string(tmp.path().join(audit::FILE)).unwrap();
            assert_eq!(log.contains("revoked"), let_in, "{log}");
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn admin_a_bad_request_gets_an_error() {
        let tmp = private_tempdir();
        let state = open(tmp.path()).unwrap();
        state.devices().add(device(1, "Phone")).unwrap();
        let path = tmp.path().join(SOCKET);
        let socket = Socket::bind(&state).unwrap();
        let admin =
            Admin::open(socket, &state, Live::default(), nowhere(), Tests::default()).unwrap();

        let long = vec![b'a'; MAX_REQUEST + 1];
        let begin = Instant::now();
        // The last one is not finished, and the daemon does not wait for ever.
        let bad: [(&[u8], &str); 4] = [
            (b"not JSON\n", "does not know"),
            (b"{\"type\":\"unpair\"}\n", "does not know"),
            (&long, "too long"),
            (b"{\"type\":", "in time"),
        ];
        for (bytes, expected) in bad {
            match send(&path, bytes) {
                Reply::Failed { reason } => assert!(reason.contains(expected), "{reason}"),
                _ => panic!("this must fail"),
            }
        }
        assert!(begin.elapsed() < 3 * MESSAGE_TIME);
        match send(&path, b"{\"type\":\"devices\"}\n") {
            Reply::Devices { devices } => assert_eq!(devices.len(), 1),
            _ => panic!("it must go on"),
        }
        admin.close().await;
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn launchd_check_says_no_without_a_daemon() {
        const LIMIT: Duration = Duration::from_secs(5);
        let tmp = private_tempdir();
        // So that `ask` below starts no `tmutil`.
        let marked = std::process::Command::new("/usr/bin/xattr")
            .args(["-w", NO_BACKUP_MARK.to_str().unwrap(), "test"])
            .arg(tmp.path())
            .status()
            .unwrap();
        assert!(marked.success());
        drop(open(tmp.path()).unwrap());
        // `ask` answers here by itself, so it cannot tell whether a daemon runs.
        let asked = ask(tmp.path(), &Request::Devices);
        assert!(matches!(asked, Ok(Reply::Devices { .. })));
        assert!(!daemon_answers(tmp.path(), LIMIT));
        let missing = tmp.path().join("none");
        assert!(!daemon_answers(&missing, LIMIT));
        assert!(!missing.exists());

        // Somebody holds the lock, and there is no socket.
        let state = open(tmp.path()).unwrap();
        let begin = Instant::now();
        assert!(!daemon_answers(tmp.path(), LIMIT));
        assert!(begin.elapsed() < LIMIT);

        let socket = Socket::bind(&state).unwrap();
        // A socket that does not listen yet, and then the daemon.
        assert!(!daemon_answers(tmp.path(), LIMIT));
        let admin =
            Admin::open(socket, &state, Live::default(), nowhere(), Tests::default()).unwrap();
        assert!(daemon_answers(tmp.path(), LIMIT));
        admin.close().await;
        assert!(!daemon_answers(tmp.path(), LIMIT));
    }

    #[test]
    fn admin_a_full_fingerprint_is_always_clear() {
        // Its short form has letters, which people type small.
        let phone = device(0xab, "Phone");
        let devices = vec![
            phone.clone(),
            // They try to pass for the first one.
            device(2, &phone.fingerprint.to_string()),
            device(3, &phone.fingerprint.short()),
            device(4, "Pho\u{200b}ne"),
        ];
        let found = |wanted: &str| {
            let found = matching(devices.clone(), wanted).into_iter();
            found.map(|d| d.fingerprint.0[0]).collect::<Vec<_>>()
        };
        assert_eq!(found(&phone.fingerprint.to_string()), [0xab]);
        assert_eq!(found(&phone.fingerprint.short()), [0xab, 3]);
        assert_eq!(found(&phone.fingerprint.short().to_lowercase()), [0xab]);
        assert_eq!(found("Phone"), [0xab]);
        assert_eq!(found("Pho\\u200bne"), [4]);
        assert!(found("phone").is_empty());
        assert!(found("").is_empty());
    }
}
