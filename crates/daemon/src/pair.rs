//! Pairing: how a device becomes trusted, once a program on the Mac that runs as this user has confirmed it.
//!
//! `jack-pilot pair` shows a code with a secret in it. The daemon makes the secret, opens the port for
//! it and keeps the list of devices; the command only shows the code and carries the answer. When the
//! command ends, however it ends, the daemon notices it at the socket, refuses and closes the port.
//!
//! - **The secret** has 128 random bits, works once and for [`LIFETIME`]. The daemon only keeps its
//!   hash. The first good request burns it, before anybody is asked.
//! - **Wrong secrets** end their own connection and nothing else, however many come. Nobody can guess
//!   128 bits in five minutes: a million tries in each second would find it with a chance of one in
//!   10^30. A limit would only let any stranger in the network end every pairing of the owner. How many
//!   can try at once is limited as at the main entrance, and so is what they can write into the logs.
//! - **The question** ends after [`QUESTION_TIME`], so at most that long after the secret has expired.
//!   The port closes with the secret even then, and only the device in question keeps its connection.
//! - **A yes** counts also if the device has gone away in the meantime: it was given for this key,
//!   and the device has proved that it holds it. Whoever said it is told.
//! - **A key that is already paired** changes nothing and needs no question. It hears `paired`, because
//!   that is true, and because a device that missed this answer the first time would never learn it
//!   otherwise. The name it had stays.
//! - **The limit:** the daemon trusts each program of the same user, so such a program can also ask for a code
//!   and say yes itself. The daemon cannot tell. That is why each other device hears of a pairing: see
//!   [`Devices::follow`].

use std::ffi::{c_char, CStr};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use jack_pilot_proto::wire::{PairReply, PairRequest};
use jack_pilot_proto::{Fingerprint, Identity, PairingCode, PROTO};
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;
use tokio::task::spawn_blocking;
use tokio::time::{sleep, timeout};

use crate::admin::{read_message, send_message, Answer, Link, Reader, Reply, Writer};
use crate::audit::{self, Action, Audit, Recorded, Who};
use crate::devices::{Device, Devices};
use crate::net::{self, refused, Candidate, Limits, PairPort, PortOptions};
use crate::state::State;

/// How long a code works.
pub(crate) const LIFETIME: Duration = Duration::from_secs(5 * 60);
/// How long the question waits for its answer.
pub(crate) const QUESTION_TIME: Duration = Duration::from_secs(60);
/// For the pairing before to end. After a Ctrl-C the daemon needs a moment, and somebody who starts again
/// at once should not hear about that.
const BUSY_TIME: Duration = Duration::from_secs(3);
/// In characters. Longer than what phones call themselves.
const MAX_NAME: usize = 64;

/// The same for a wrong, a used and an expired one: a stranger learns nothing from it.
const BAD_SECRET: &str = "the code is wrong, used or too old";
const STOPPED: &str = "the pairing was stopped on the Mac";

/// The time since some moment in the past.
type Clock = Arc<dyn Fn() -> Duration + Send + Sync>;

/// Also counts the time in which the Mac sleeps. The clock of the runtime stands still then, and a code
/// would work for longer than it says.
fn since_boot() -> Duration {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the place is valid during the call, which cannot fail for this clock.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
}

/// Pairs devices, one at a time.
pub(crate) struct Pairs {
    devices: Devices,
    audit: Audit,
    identity: Identity,
    /// Of the main entrance.
    main_port: u16,
    options: Box<dyn Fn() -> PortOptions + Send + Sync>,
    clock: Clock,
    /// How often to compare the clock with an end that somebody waits for.
    look_every: Duration,
    busy: tokio::sync::Mutex<()>,
}

impl Pairs {
    pub fn new(state: &State) -> Result<Self> {
        let config = state.config().clone();
        let main_port = config.port;
        let options = move || PortOptions {
            listen: config.listen.clone(),
            port: config.pair_port,
            source: net::this_machine(),
            limits: Limits::default(),
            log: net::to_stderr(),
        };
        Ok(Self {
            devices: state.devices(),
            audit: state.audit(),
            identity: state.identity()?,
            main_port,
            options: Box::new(options),
            clock: Arc::new(since_boot),
            look_every: Duration::from_secs(1),
            busy: tokio::sync::Mutex::new(()),
        })
    }

    /// The whole conversation with a command that asked for a pairing.
    pub async fn converse(&self, link: Link) {
        let Link {
            mut read,
            mut write,
        } = link;
        let end = self.pair(&mut read, &mut write).await;
        let last = end.unwrap_or_else(|e| Reply::Failed {
            reason: format!("{e:#}"),
        });
        // The command may be gone, and then nobody has to know.
        let _ = send_message(&mut write, &last).await;
    }

    /// When this returns, the port is closed.
    async fn pair(&self, read: &mut Reader, write: &mut Writer) -> Result<Reply> {
        let Ok(_only_one) = timeout(BUSY_TIME, self.busy.lock()).await else {
            bail!("another pairing is still open, maybe in another terminal window. End that one first");
        };
        let deadline = (self.clock)() + LIFETIME;
        let mut secret = [0; 16];
        SystemRandom::new()
            .fill(&mut secret)
            .ok()
            .context("the system gives no random numbers")?;
        let burning = Secret::new(&secret, deadline, self.clock.clone());
        let judge = move |request: &PairRequest| {
            check(request)?;
            burning.redeem(&request.secret)
        };
        let options = (self.options)();
        let port = PairPort::open(&self.identity, self.audit.clone(), options, judge).await?;
        let code = PairingCode {
            fingerprint: self.identity.fingerprint,
            secret,
            addrs: port.listening.iter().map(|a| a.ip()).collect(),
            port: self.main_port,
            pair_port: port.listening[0].port(),
            name: this_mac(),
        };

        let mut port = Some(port);
        let end = self.wait(&mut port, code, deadline, read, write).await;
        if let Some(port) = port {
            port.close().await;
        }
        end
    }

    /// Shows the code, waits for a device and asks about it.
    async fn wait(
        &self,
        open: &mut Option<PairPort>,
        code: PairingCode,
        deadline: Duration,
        read: &mut Reader,
        write: &mut Writer,
    ) -> Result<Reply> {
        let shown = Reply::PairingOpen {
            code: code.to_uri(),
            fingerprint: code.fingerprint,
        };
        send_message(write, &shown).await?;
        // The command says only one thing, the answer. So whatever comes before the question means that
        // the command is gone or broken.
        let mut word = std::pin::pin!(read_message::<Answer>(read));
        let port = open.as_mut().context("the port is not open")?;
        let candidate = tokio::select! {
            biased;
            _ = &mut word => return Ok(not_paired(STOPPED)),
            () = self.reach(deadline) => {
                return Ok(not_paired("nobody used the code in time, and it does not work any more"));
            }
            candidate = port.next() => candidate.context("the port for pairing has failed")?,
        };

        let device = candidate.device;
        if let Some(known) = self.known(&device) {
            candidate.answer(paired());
            return Ok(Reply::AlreadyPaired {
                name: known.name,
                fingerprint: device,
            });
        }
        let question = Reply::MayPair {
            name: candidate.name.clone(),
            fingerprint: device,
        };
        if send_message(write, &question).await.is_err() {
            return Ok(self.refuse(candidate, STOPPED).await);
        }
        let too_late = (self.clock)() + QUESTION_TIME;
        let answer = loop {
            tokio::select! {
                biased;
                answer = &mut word => break match answer {
                    Ok(Answer { allow: true }) => Ok(()),
                    Ok(Answer { allow: false }) => Err("refused on the Mac"),
                    Err(_) => Err(STOPPED),
                },
                () = self.reach(too_late) => break Err("nobody answered on the Mac in time"),
                () = self.reach(deadline), if open.is_some() => {
                    if let Some(port) = open.take() {
                        port.close().await;
                    }
                }
            }
        };
        match answer {
            Ok(()) => self.accept(candidate).await,
            Err(reason) => Ok(self.refuse(candidate, reason).await),
        }
    }

    fn known(&self, device: &Fingerprint) -> Option<Device> {
        let mut devices = self.devices.list().into_iter();
        devices.find(|known| known.fingerprint == *device)
    }

    /// The device hears about it from the same thread that saves it. So if the daemon stops in between,
    /// it still never hears `refused` after it was paired.
    async fn accept(&self, candidate: Candidate) -> Result<Reply> {
        let (audit, devices) = (self.audit.clone(), self.devices.clone());
        let save = move || {
            let approved_by = this_person();
            let name = candidate.name.trim().to_string();
            let device = Device::new(candidate.device, name, approved_by);
            let action = Action::Paired {
                approved_by: &device.paired_by,
            };
            let trusted = audit
                .record(Who::device(&device), action)
                .and_then(|recorded| trust(recorded, &devices, device.clone()));
            if let Err(e) = trusted {
                candidate.answer(refused("the Mac could not save it"));
                return Err(e);
            }
            Ok(Reply::Paired {
                name: device.name,
                fingerprint: device.fingerprint,
                told: candidate.answer(paired()),
            })
        };
        let saved = spawn_blocking(save).await;
        saved.context("the daemon failed while it saved the device")?
    }

    /// The device hears it first, because a refusal does not depend on the log.
    async fn refuse(&self, candidate: Candidate, reason: &'static str) -> Reply {
        let (device, name) = (candidate.device, candidate.name.clone());
        candidate.answer(refused(reason));
        let audit = self.audit.clone();
        let write = move || {
            let who = Who::Device(audit::Device {
                name: Some(name.trim()),
                fingerprint: device,
            });
            let action = Action::PairingRefused { reason };
            audit.record(who, action).map(drop)
        };
        match spawn_blocking(write).await {
            Ok(Err(e)) => Reply::Failed {
                reason: format!("no device was added: {reason}. And {e:#}"),
            },
            _ => not_paired(reason),
        }
    }

    /// Returns when the clock is there.
    async fn reach(&self, end: Duration) {
        loop {
            let left = end.saturating_sub((self.clock)());
            if left.is_zero() {
                return;
            }
            sleep(left.min(self.look_every)).await;
        }
    }
}

fn trust(_: Recorded, devices: &Devices, device: Device) -> Result<()> {
    devices.add(device)
}

fn not_paired(reason: &str) -> Reply {
    Reply::NotPaired {
        reason: reason.into(),
    }
}

fn paired() -> PairReply {
    PairReply::Paired {
        daemon_name: this_mac(),
    }
}

/// Works once. It has no `Debug`, and only the hash of the text that the code has.
struct Secret {
    hash: Mutex<Option<[u8; 32]>>,
    deadline: Duration,
    clock: Clock,
}

impl Secret {
    fn new(secret: &[u8; 16], deadline: Duration, clock: Clock) -> Self {
        let hash = Sha256::digest(URL_SAFE_NO_PAD.encode(secret));
        Self {
            hash: Mutex::new(Some(hash.into())),
            deadline,
            clock,
        }
    }

    /// Of any number of right ones at the same moment, one gets an `Ok`.
    fn redeem(&self, sent: &str) -> Result<(), &'static str> {
        // Hashes have one length, so a text of another length is compared like any other.
        let sent = Sha256::digest(sent);
        let mut hash = self.hash.lock().map_err(|_| BAD_SECRET)?;
        if (self.clock)() >= self.deadline {
            *hash = None;
        }
        let right = hash.is_some_and(|hash| hash.ct_eq(&sent).into());
        if !right {
            return Err(BAD_SECRET);
        }
        *hash = None;
        Ok(())
    }
}

/// Everything but the secret. It comes first, so that a device with a bad name does not burn the secret,
/// and can try again with a better one.
///
/// A name that another device has is fine: `jack-pilot revoke` then asks for the fingerprint.
fn check(request: &PairRequest) -> Result<(), &'static str> {
    if request.proto != PROTO {
        return Err("the Mac speaks another protocol version");
    }
    let name = &request.device_name;
    // Names with `@` in front stand for the Mac and the daemon. What nobody sees must not hide one.
    let first = name.chars().find(|c| !audit::is_blank(*c));
    match first {
        None => Err("the device has no name"),
        Some('@') => Err("the name of the device must not start with @"),
        Some(_) if name.chars().count() > MAX_NAME => Err("the name of the device is too long"),
        Some(_) => Ok(()),
    }
}

/// The name of this Mac in the network, for the phone to show.
fn this_mac() -> String {
    let mut name: [c_char; 256] = [0; 256];
    // SAFETY: the buffer is valid for this length, which leaves the last byte zero.
    let result = unsafe { libc::gethostname(name.as_mut_ptr(), name.len() - 1) };
    let bytes = name.map(|c| c as u8);
    let name = CStr::from_bytes_until_nul(&bytes).unwrap_or_default();
    let name = name.to_string_lossy();
    match name.split('.').next() {
        Some(name) if result == 0 && !name.is_empty() => name.into(),
        _ => "Mac".into(),
    }
}

/// The user this daemon belongs to. Nobody else can talk to it.
fn this_person() -> String {
    // SAFETY: the struct has numbers and pointers, for which zero is valid.
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut texts: [c_char; 4096] = [0; 4096];
    let mut found = std::ptr::null_mut();
    // SAFETY: geteuid cannot fail, and every place is valid during the call.
    let (user, result) = unsafe {
        let user = libc::geteuid();
        let (texts, size) = (texts.as_mut_ptr(), texts.len());
        let result = libc::getpwuid_r(user, &mut entry, texts, size, &mut found);
        (user, result)
    };
    if result != 0 || found.is_null() || entry.pw_name.is_null() {
        return format!("user {user}");
    }
    // SAFETY: the name is in `texts`, which is still there, and ends with a zero byte.
    let name = unsafe { CStr::from_ptr(entry.pw_name) };
    name.to_string_lossy().into_owned()
}

#[cfg(test)]
mod tests {
    use std::io;
    use std::net::SocketAddr;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::Barrier;

    use futures_util::{SinkExt, StreamExt};
    use jack_pilot_proto::tls::client_config;
    use rustls::pki_types::ServerName;
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
    use tokio::net::{TcpStream, UnixStream};
    use tokio::task::JoinHandle;
    use tokio::time::Instant;
    use tokio_rustls::client::TlsStream;
    use tokio_rustls::TlsConnector;
    use tokio_tungstenite::tungstenite::protocol::frame::coding::{Data, OpCode};
    use tokio_tungstenite::tungstenite::protocol::frame::Frame;
    use tokio_tungstenite::tungstenite::{Error as WsError, Message};
    use tokio_tungstenite::{client_async, WebSocketStream};

    use super::*;
    use crate::net::Present;
    use crate::state::tests::{chmod, open, private_tempdir};

    type Socket = WebSocketStream<TlsStream<TcpStream>>;

    /// Only reached when something is broken.
    const PATIENCE: Duration = Duration::from_secs(20);
    const NEVER: Duration = Duration::from_secs(3600);
    const V4: &str = "127.0.0.1";
    const V6: &str = "::1";

    async fn soon<T>(what: impl std::future::Future<Output = T>) -> T {
        timeout(PATIENCE, what).await.expect("it takes too long")
    }

    /// A daemon with a clock that only the test moves.
    struct Setup {
        dir: tempfile::TempDir,
        state: State,
        pairs: Arc<Pairs>,
        millis: Arc<AtomicU64>,
        addresses: Arc<Mutex<Vec<&'static str>>>,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl Setup {
        fn new() -> Self {
            Self::with(Duration::from_millis(5), |_| {})
        }

        fn with(
            look_every: Duration,
            change: impl Fn(&mut Limits) + Send + Sync + 'static,
        ) -> Self {
            let dir = private_tempdir();
            let state = open(dir.path()).unwrap();
            let mut pairs = Pairs::new(&state).unwrap();
            let millis = Arc::new(AtomicU64::new(1_000_000));
            let clock = millis.clone();
            pairs.clock = Arc::new(move || Duration::from_millis(clock.load(Ordering::SeqCst)));
            pairs.look_every = look_every;
            let addresses = Arc::new(Mutex::new(vec![V4]));
            let log = Arc::<Mutex<Vec<String>>>::default();
            let (now, lines) = (addresses.clone(), log.clone());
            pairs.options = Box::new(move || {
                let mut limits = Limits {
                    check_every: Duration::from_millis(20),
                    ..Limits::default()
                };
                change(&mut limits);
                let (now, lines) = (now.clone(), lines.clone());
                PortOptions {
                    listen: crate::state::Listen {
                        interfaces: vec!["lan0".into()],
                        addresses: Vec::new(),
                    },
                    port: 0,
                    source: Box::new(move || {
                        let present = |addr: &&str| Present {
                            interface: "lan0".into(),
                            addr: addr.parse().unwrap(),
                        };
                        Ok(now.lock().unwrap().iter().map(present).collect())
                    }),
                    limits,
                    log: Arc::new(move |line| lines.lock().unwrap().push(line.into())),
                }
            });
            Self {
                dir,
                state,
                pairs: Arc::new(pairs),
                millis,
                addresses,
                log,
            }
        }

        fn pass(&self, time: Duration) {
            let time = time.as_millis() as u64;
            self.millis.fetch_add(time, Ordering::SeqCst);
        }

        /// A command that has not heard anything yet.
        fn command(&self) -> Terminal {
            let (here, there) = UnixStream::pair().unwrap();
            let (read, write) = here.into_split();
            let pairs = self.pairs.clone();
            let task = tokio::spawn(async move { pairs.converse(Link::new(there)).await });
            Terminal {
                read: BufReader::new(read),
                write,
                task,
            }
        }

        async fn open(&self) -> (Terminal, PairingCode) {
            let mut terminal = self.command();
            let shown = terminal.next().await;
            assert_eq!(shown["type"], "pairing_open", "{shown}");
            let code = PairingCode::parse(shown["code"].as_str().unwrap()).unwrap();
            (terminal, code)
        }

        fn list(&self) -> Vec<u8> {
            std::fs::read(self.dir.path().join("devices.json")).unwrap()
        }

        fn paired(&self) -> Vec<Fingerprint> {
            let devices = self.state.devices().list();
            devices.iter().map(|d| d.fingerprint).collect()
        }

        fn audit(&self) -> Vec<Value> {
            let log = std::fs::read_to_string(self.dir.path().join("audit.log")).unwrap();
            let parse = |line| serde_json::from_str(line).unwrap();
            log.lines().map(parse).collect()
        }

        fn actions(&self) -> Vec<String> {
            let entries = self.audit().into_iter();
            let actions = entries.map(|e| e["action"].as_str().unwrap().to_string());
            actions.collect()
        }
    }

    struct Terminal {
        read: BufReader<OwnedReadHalf>,
        write: OwnedWriteHalf,
        task: JoinHandle<()>,
    }

    impl Terminal {
        async fn next(&mut self) -> Value {
            let mut line = String::new();
            soon(self.read.read_line(&mut line)).await.unwrap();
            serde_json::from_str(&line).unwrap()
        }

        async fn answer(&mut self, allow: bool) {
            let line = json!({ "allow": allow }).to_string() + "\n";
            self.write.write_all(line.as_bytes()).await.unwrap();
        }

        async fn is_quiet(&mut self) {
            let next = timeout(Duration::from_millis(200), self.next()).await;
            assert!(next.is_err(), "{next:?}");
        }

        /// As the system does it for Ctrl-C, a closed window or a killed command.
        async fn go_away(self) {
            drop((self.read, self.write));
            soon(self.task).await.unwrap();
        }
    }

    fn address(code: &PairingCode) -> SocketAddr {
        (code.addrs[0], code.pair_port).into()
    }

    async fn tls(code: &PairingCode, key: &Identity) -> io::Result<TlsStream<TcpStream>> {
        let config = client_config(key, code.fingerprint).unwrap();
        let tcp = TcpStream::connect(address(code)).await?;
        let name = ServerName::try_from("jack-pilot").unwrap();
        soon(TlsConnector::from(config).connect(name, tcp)).await
    }

    async fn connect_to(code: &PairingCode, key: &Identity, to: &str) -> Result<Socket, WsError> {
        let tls = tls(code, key).await?;
        Ok(soon(client_async(to, tls)).await?.0)
    }

    async fn connect(code: &PairingCode, key: &Identity) -> Socket {
        connect_to(code, key, "ws://jack-pilot/pair").await.unwrap()
    }

    /// See `does_not_serve` in the tests of the main entrance: a copy of a closed listener can still
    /// take a connection for a moment, but nobody answers it with the key of the daemon.
    async fn is_closed(code: &PairingCode) {
        let opened = tls(code, &key()).await;
        assert!(opened.is_err(), "the port is still open");
    }

    fn key() -> Identity {
        Identity::generate().unwrap()
    }

    fn text_of(secret: &[u8]) -> String {
        URL_SAFE_NO_PAD.encode(secret)
    }

    fn request(sent: &str, name: &str) -> String {
        json!({"proto": PROTO, "secret": sent, "device_name": name}).to_string()
    }

    fn good(code: &PairingCode) -> String {
        request(&text_of(&code.secret), "My Android")
    }

    async fn reply(ws: &mut Socket) -> Value {
        match soon(ws.next()).await {
            Some(Ok(Message::Text(text))) => serde_json::from_str(&text).unwrap(),
            other => panic!("expected a reply, got {other:?}"),
        }
    }

    async fn is_refused(ws: &mut Socket) -> String {
        let reply = reply(ws).await;
        assert_eq!(reply["type"], "refused", "{reply}");
        let end = soon(ws.next()).await;
        assert!(matches!(end, Some(Ok(Message::Close(_)))), "{end:?}");
        reply["reason"].as_str().unwrap().into()
    }

    /// Sends this as the only message, which must be refused.
    async fn refusal_of(code: &PairingCode, message: String) -> String {
        let mut ws = connect(code, &key()).await;
        ws.send(message.into()).await.unwrap();
        is_refused(&mut ws).await
    }

    /// Up to the question.
    async fn ask(code: &PairingCode, key: &Identity, terminal: &mut Terminal) -> Socket {
        let mut ws = connect(code, key).await;
        ws.send(good(code).into()).await.unwrap();
        assert_eq!(reply(&mut ws).await, json!({"type": "confirming"}));
        let question = terminal.next().await;
        let expected = json!({
            "type": "may_pair",
            "name": "My Android",
            "fingerprint": key.fingerprint.to_string(),
        });
        assert_eq!(question, expected);
        ws
    }

    #[tokio::test]
    async fn pair_a_yes_is_recorded_and_saved_before_the_phone_hears_it() {
        let (setup, phone) = (Setup::new(), key());
        let (mut terminal, code) = setup.open().await;
        let mut ws = ask(&code, &phone, &mut terminal).await;
        assert!(setup.paired().is_empty());
        terminal.answer(true).await;
        assert_eq!(reply(&mut ws).await["type"], "paired");
        assert!(String::from_utf8(setup.list())
            .unwrap()
            .contains("My Android"));
        let end = terminal.next().await;
        assert_eq!(end["type"], "paired", "{end}");
        assert_eq!(end["told"], true);

        assert_eq!(setup.paired(), [phone.fingerprint]);
        let by = setup.state.devices().list()[0].paired_by.clone();
        assert!(!by.is_empty());
        let entry = setup.audit().pop().unwrap();
        assert_eq!(entry["action"], "paired");
        assert_eq!(entry["approved_by"], by);
        let device = json!({"name": "My Android", "fingerprint": phone.fingerprint.to_string()});
        assert_eq!(entry["who"]["device"], device);
    }

    #[tokio::test]
    async fn pair_a_reused_secret_is_refused() {
        let (setup, phone) = (Setup::new(), key());
        let (mut terminal, code) = setup.open().await;
        let mut ws = ask(&code, &phone, &mut terminal).await;
        // Nobody has answered yet, and it is used all the same. Also for the same device.
        assert_eq!(refusal_of(&code, good(&code)).await, BAD_SECRET);
        let mut again = connect(&code, &phone).await;
        again.send(good(&code).into()).await.unwrap();
        assert_eq!(is_refused(&mut again).await, BAD_SECRET);
        terminal.is_quiet().await;

        terminal.answer(true).await;
        assert_eq!(reply(&mut ws).await["type"], "paired");
        assert_eq!(terminal.next().await["type"], "paired");
        // The next pairing has another secret.
        let (_terminal, next) = setup.open().await;
        assert_eq!(refusal_of(&next, good(&code)).await, BAD_SECRET);
        assert_eq!(setup.paired(), [phone.fingerprint]);
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn pair_two_requests_at_once_pair_one_device() {
        let setup = Setup::new();
        for round in 1..=10 {
            let (mut terminal, code) = setup.open().await;
            let keys = [Arc::new(key()), Arc::new(key())];
            let start = Arc::new(tokio::sync::Barrier::new(2));
            let phones = keys.each_ref().map(|key| {
                let (code, start, key) = (code.clone(), start.clone(), key.clone());
                tokio::spawn(async move {
                    let mut ws = connect(&code, &key).await;
                    start.wait().await;
                    ws.send(good(&code).into()).await.unwrap();
                    let first = reply(&mut ws).await["type"].as_str().unwrap().to_string();
                    (first, ws)
                })
            });
            let question = terminal.next().await;
            assert_eq!(question["type"], "may_pair");
            let [a, b] = phones;
            let ((a, mut ws_a), (b, mut ws_b)) = (a.await.unwrap(), b.await.unwrap());
            let winner = usize::from(b == "confirming");
            let mut firsts = [a, b];
            firsts.sort();
            assert_eq!(firsts, ["confirming", "refused"]);
            let asked = keys[winner].fingerprint.to_string();
            assert_eq!(question["fingerprint"], asked);

            terminal.answer(true).await;
            assert_eq!(terminal.next().await["type"], "paired");
            let ws = if winner == 0 { &mut ws_a } else { &mut ws_b };
            assert_eq!(reply(ws).await["type"], "paired");
            assert_eq!(setup.paired().len(), round);
            assert!(setup.paired().contains(&keys[winner].fingerprint));
        }
    }

    #[test]
    fn pair_a_secret_works_for_one_of_many_threads() {
        for _ in 0..200 {
            let secret = Secret::new(&[7; 16], NEVER, Arc::new(|| Duration::ZERO));
            let (sent, start) = (text_of(&[7; 16]), Barrier::new(8));
            let good = std::thread::scope(|threads| {
                let try_it = || {
                    start.wait();
                    secret.redeem(&sent).is_ok()
                };
                let tries: Vec<_> = (0..8).map(|_| threads.spawn(try_it)).collect();
                let results = tries.into_iter().map(|t| t.join().unwrap());
                results.filter(|ok| *ok).count()
            });
            assert_eq!(good, 1);
        }
    }

    #[tokio::test]
    async fn pair_an_expired_secret_is_refused() {
        // Without anybody who looks at the clock to close the port, so that only the secret is left.
        for (age, works) in [
            (LIFETIME, false),
            (LIFETIME - Duration::from_millis(1), true),
        ] {
            let setup = Setup::with(NEVER, |_| {});
            let (mut terminal, code) = setup.open().await;
            setup.pass(age);
            if works {
                ask(&code, &key(), &mut terminal).await;
            } else {
                assert_eq!(refusal_of(&code, good(&code)).await, BAD_SECRET);
                // Not even if the clock went back.
                setup.millis.store(0, Ordering::SeqCst);
                assert_eq!(refusal_of(&code, good(&code)).await, BAD_SECRET);
                terminal.is_quiet().await;
            }
            assert!(setup.paired().is_empty());
        }
    }

    #[tokio::test]
    async fn pair_a_wrong_secret_asks_nobody() {
        let setup = Setup::new();
        let (mut terminal, code) = setup.open().await;
        let right = text_of(&code.secret);
        let mut almost = code.secret;
        almost[15] ^= 1;
        let mut wrong = vec![
            text_of(&almost),
            String::new(),
            right[1..].into(),
            format!("{right}A"),
            format!("{right}="),
            format!(" {right}"),
            text_of(&[]),
            "not base64!".into(),
        ];
        // Far more than a person mistypes. The owner can still pair afterwards.
        wrong.extend((0..12).map(|n| text_of(&[n; 16])));
        let tries = wrong.len();
        for sent in wrong {
            let reason = refusal_of(&code, request(&sent, "My Android")).await;
            assert_eq!(reason, BAD_SECRET);
        }
        terminal.is_quiet().await;
        ask(&code, &key(), &mut terminal).await;
        terminal.answer(false).await;
        assert_eq!(terminal.next().await["type"], "not_paired");

        // A few entries, one with the number of the others, and the one about the answer.
        let audit = setup.audit();
        let limit = Limits::default().refusals as usize;
        assert_eq!(audit.len(), 1 + limit + 2, "{audit:?}");
        assert_eq!(audit[1]["reason"], BAD_SECRET);
        assert_eq!(audit[1]["who"]["device"].get("name"), None);
        let left_out = format!("{} more requests", tries - limit);
        let counted = |e: &Value| {
            e["reason"]
                .as_str()
                .is_some_and(|r| r.starts_with(&left_out))
        };
        assert_eq!(audit.iter().filter(|e| counted(e)).count(), 1, "{audit:?}");
    }

    #[tokio::test]
    async fn pair_no_leaves_the_device_list_unchanged() {
        let setup = Setup::new();
        let old = Device::new(key().fingerprint, "Tablet".into(), "alex".into());
        setup.state.devices().add(old).unwrap();
        let before = setup.list();
        let (mut terminal, code) = setup.open().await;
        let phone = key();
        let mut ws = ask(&code, &phone, &mut terminal).await;
        terminal.answer(false).await;
        assert_eq!(is_refused(&mut ws).await, "refused on the Mac");
        let end = terminal.next().await;
        assert_eq!(
            end,
            json!({"type": "not_paired", "reason": "refused on the Mac"})
        );
        assert!(setup.list() == before);
        assert!(!setup.state.devices().allows(&phone.fingerprint));
        let entry = setup.audit().pop().unwrap();
        assert_eq!(entry["action"], "pairing_refused");
        assert_eq!(entry["who"]["device"]["name"], "My Android");
    }

    #[tokio::test]
    async fn pair_the_port_closes_after_every_end() {
        let setup = Setup::new();
        for end in [
            "success",
            "refusal",
            "5 minutes",
            "Ctrl-C",
            "Ctrl-C at the question",
        ] {
            let (mut terminal, code) = setup.open().await;
            // It is open, or the rest would show nothing.
            tls(&code, &key()).await.unwrap();
            match end {
                "success" | "refusal" => {
                    let _ws = ask(&code, &key(), &mut terminal).await;
                    terminal.answer(end == "success").await;
                    let expected = if end == "success" {
                        "paired"
                    } else {
                        "not_paired"
                    };
                    assert_eq!(terminal.next().await["type"], expected);
                }
                "5 minutes" => {
                    setup.pass(LIFETIME - Duration::from_millis(1));
                    terminal.is_quiet().await;
                    tls(&code, &key()).await.unwrap();
                    setup.pass(Duration::from_millis(1));
                    assert_eq!(terminal.next().await["type"], "not_paired");
                }
                "Ctrl-C" => terminal.go_away().await,
                _ => {
                    let mut ws = ask(&code, &key(), &mut terminal).await;
                    terminal.go_away().await;
                    assert_eq!(is_refused(&mut ws).await, STOPPED);
                }
            }
            is_closed(&code).await;
        }
        assert_eq!(setup.paired().len(), 1);
    }

    #[tokio::test]
    async fn pair_the_port_closes_when_the_daemon_drops_the_pairing() {
        let setup = Setup::new();
        let (mut terminal, code) = setup.open().await;
        let mut ws = ask(&code, &key(), &mut terminal).await;
        terminal.task.abort();
        assert_eq!(is_refused(&mut ws).await, "the pairing was stopped");
        let begin = Instant::now();
        while tls(&code, &key()).await.is_ok() {
            assert!(begin.elapsed() < PATIENCE, "the port is still open");
        }
        assert!(setup.paired().is_empty());
    }

    #[tokio::test]
    async fn pair_the_question_outlives_the_secret_but_not_for_long() {
        for answers in [true, false] {
            let (setup, phone) = (Setup::new(), key());
            let (mut terminal, code) = setup.open().await;
            setup.pass(LIFETIME - Duration::from_millis(1));
            let mut ws = ask(&code, &phone, &mut terminal).await;
            setup.pass(QUESTION_TIME - Duration::from_millis(1));
            terminal.is_quiet().await;
            is_closed(&code).await;
            if answers {
                terminal.answer(true).await;
                assert_eq!(reply(&mut ws).await["type"], "paired");
                assert_eq!(terminal.next().await["type"], "paired");
                assert_eq!(setup.paired(), [phone.fingerprint]);
            } else {
                setup.pass(Duration::from_millis(1));
                assert!(is_refused(&mut ws).await.contains("in time"));
                assert_eq!(terminal.next().await["type"], "not_paired");
                assert!(setup.paired().is_empty());
                assert_eq!(setup.actions().last().unwrap(), "pairing_refused");
            }
        }
    }

    #[tokio::test]
    async fn pair_a_request_over_4_kib_is_refused() {
        let setup = Setup::new();
        let (mut terminal, code) = setup.open().await;
        // The same request with blanks at the end, which JSON allows.
        let sized = |size: usize| format!("{:<size$}", good(&code));
        let reason = refusal_of(&code, sized(4097)).await;
        assert_eq!(reason, "the request is too large");
        terminal.is_quiet().await;

        let mut ws = connect(&code, &key()).await;
        ws.send(sized(4096).into()).await.unwrap();
        assert_eq!(reply(&mut ws).await["type"], "confirming");
    }

    #[tokio::test]
    async fn pair_a_slow_request_is_refused_after_10_seconds() {
        assert_eq!(Limits::default().handshake, Duration::from_secs(10));
        const LIMIT: Duration = Duration::from_secs(1);
        let setup = Setup::with(Duration::from_millis(5), |l| l.handshake = LIMIT);
        let (mut terminal, code) = setup.open().await;

        // The time runs from the start of the connection, and not from the last sign of life.
        let begin = Instant::now();
        let mut ws = connect(&code, &key()).await;
        let mut kind = Data::Text;
        let refused = loop {
            let piece = Frame::message(" ", OpCode::Data(kind), false);
            let _ = ws.send(Message::Frame(piece)).await;
            kind = Data::Continue;
            if let Ok(end) = timeout(Duration::from_millis(100), reply(&mut ws)).await {
                break end;
            }
        };
        let took = begin.elapsed();
        assert_eq!(refused["reason"], "the request took too long");
        assert!(took >= LIMIT && took < 5 * LIMIT, "{took:?}");

        // Somebody who does not even begin with TLS.
        let begin = Instant::now();
        let mut silent = TcpStream::connect(address(&code)).await.unwrap();
        let mut nothing = [0; 16];
        let read = tokio::io::AsyncReadExt::read(&mut silent, &mut nothing);
        assert!(matches!(soon(read).await, Ok(0) | Err(_)));
        let took = begin.elapsed();
        assert!(took >= LIMIT / 2 && took < 5 * LIMIT, "{took:?}");
        terminal.is_quiet().await;
    }

    #[tokio::test]
    async fn pair_a_name_that_starts_with_an_at_sign_is_refused() {
        let setup = Setup::new();
        let (mut terminal, code) = setup.open().await;
        let right = text_of(&code.secret);
        for (name, expected) in [
            ("@mac", "must not start with @"),
            ("@", "must not start with @"),
            (" @mac", "must not start with @"),
            ("\u{200b}\u{202e}@mac", "must not start with @"),
            ("", "has no name"),
            (" \t\u{200b}", "has no name"),
            (&"a".repeat(65), "too long"),
        ] {
            let reason = refusal_of(&code, request(&right, name)).await;
            assert!(reason.contains(expected), "{name:?}: {reason}");
            assert!(name.len() < 2 || !reason.contains(name), "{reason}");
        }
        terminal.is_quiet().await;
        // The secret still works, with a name of the greatest length.
        let mut ws = connect(&code, &key()).await;
        let longest = "é".repeat(64);
        ws.send(request(&right, &longest).into()).await.unwrap();
        assert_eq!(reply(&mut ws).await["type"], "confirming");
        assert_eq!(terminal.next().await["name"], longest);
    }

    #[tokio::test]
    async fn pair_what_is_not_a_request_is_refused() {
        let setup = Setup::new();
        let (mut terminal, code) = setup.open().await;
        let right = text_of(&code.secret);
        let other = json!({"proto": PROTO + 1, "secret": right, "device_name": "Phone"});
        let reason = refusal_of(&code, other.to_string()).await;
        assert!(reason.contains("protocol version"), "{reason}");
        for bad in ["", "{}", "[]", "hello"] {
            let reason = refusal_of(&code, bad.into()).await;
            assert_eq!(reason, "the request is not valid");
        }
        for path in ["control", "session/s-1", "pair/", "pair?a=b", ""] {
            let to = format!("ws://jack-pilot/{path}");
            let refused = connect_to(&code, &key(), &to).await;
            let Err(WsError::Http(response)) = refused else {
                panic!("{path} must not exist here");
            };
            assert_eq!(response.status(), 404);
        }
        terminal.is_quiet().await;
    }

    #[tokio::test]
    async fn pair_a_paired_device_hears_that_it_is_paired() {
        let (setup, phone) = (Setup::new(), key());
        let old = Device::new(phone.fingerprint, "Old name".into(), "alex".into());
        setup.state.devices().add(old).unwrap();
        let before = setup.list();
        let (mut terminal, code) = setup.open().await;
        let mut ws = connect(&code, &phone).await;
        ws.send(good(&code).into()).await.unwrap();
        assert_eq!(reply(&mut ws).await["type"], "confirming");
        assert_eq!(reply(&mut ws).await["type"], "paired");
        let end = terminal.next().await;
        assert_eq!(end["type"], "already_paired");
        assert_eq!(end["name"], "Old name");
        assert!(setup.list() == before);
        is_closed(&code).await;
    }

    #[tokio::test]
    async fn pair_a_name_can_be_used_twice() {
        let setup = Setup::new();
        for _ in 0..2 {
            let (mut terminal, code) = setup.open().await;
            let _ws = ask(&code, &key(), &mut terminal).await;
            terminal.answer(true).await;
            assert_eq!(terminal.next().await["type"], "paired");
        }
        let devices = setup.state.devices().list();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].name, devices[1].name);
        assert_ne!(
            devices[0].fingerprint.short(),
            devices[1].fingerprint.short()
        );
    }

    #[tokio::test]
    async fn pair_a_yes_counts_for_a_phone_that_went_away() {
        let (setup, phone) = (Setup::new(), key());
        let (mut terminal, code) = setup.open().await;
        let mut ws = ask(&code, &phone, &mut terminal).await;
        ws.close(None).await.unwrap();
        while let Some(Ok(_)) = soon(ws.next()).await {}
        terminal.is_quiet().await;
        terminal.answer(true).await;
        let end = terminal.next().await;
        assert_eq!(
            (&end["type"], &end["told"]),
            (&json!("paired"), &json!(false))
        );
        assert_eq!(setup.paired(), [phone.fingerprint]);
    }

    #[tokio::test]
    async fn pair_an_answer_before_the_question_ends_the_pairing() {
        let setup = Setup::new();
        let (mut terminal, code) = setup.open().await;
        terminal.answer(true).await;
        assert_eq!(terminal.next().await["type"], "not_paired");
        is_closed(&code).await;
        assert!(setup.paired().is_empty());
    }

    #[tokio::test]
    async fn pair_only_one_at_a_time() {
        let setup = Setup::new();
        let (mut terminal, code) = setup.open().await;
        let second = setup.command().next().await;
        assert_eq!(second["type"], "failed");
        assert!(second["reason"]
            .as_str()
            .unwrap()
            .contains("another pairing"));
        // The first one goes on.
        ask(&code, &key(), &mut terminal).await;
        terminal.go_away().await;
        setup.open().await;
    }

    #[tokio::test]
    async fn pair_a_new_one_waits_for_the_end_of_the_last() {
        let setup = Setup::new();
        let ending = setup.pairs.busy.lock().await;
        let mut terminal = setup.command();
        terminal.is_quiet().await;
        drop(ending);
        assert_eq!(terminal.next().await["type"], "pairing_open");
    }

    #[tokio::test]
    async fn pair_what_cannot_be_recorded_or_saved_is_refused() {
        for (file, mode) in [("audit.log", 0o644), ("", 0o500)] {
            let (setup, phone) = (Setup::new(), key());
            let (mut terminal, code) = setup.open().await;
            let mut ws = ask(&code, &phone, &mut terminal).await;
            let before = setup.list();
            chmod(&setup.dir.path().join(file), mode);
            terminal.answer(true).await;
            assert_eq!(is_refused(&mut ws).await, "the Mac could not save it");
            assert_eq!(terminal.next().await["type"], "failed");
            chmod(setup.dir.path(), 0o700);
            assert!(setup.paired().is_empty() && setup.list() == before);
            is_closed(&code).await;
        }
    }

    #[tokio::test]
    async fn pair_the_port_follows_the_addresses() {
        let setup = Setup::new();
        let (terminal, code) = setup.open().await;
        let logged = |what: &'static str| {
            let log = setup.log.clone();
            async move {
                while !log
                    .lock()
                    .unwrap()
                    .iter()
                    .any(|line| line.starts_with(what))
                {
                    sleep(Duration::from_millis(5)).await;
                }
            }
        };
        *setup.addresses.lock().unwrap() = vec![V6];
        soon(logged("no longer listening on 127.0.0.1:")).await;
        soon(logged("listening on [::1]:")).await;
        is_closed(&code).await;
        terminal.go_away().await;
    }

    #[tokio::test]
    async fn pair_without_an_address_there_is_no_code() {
        let setup = Setup::new();
        // The second one is public, and must not be used even though somebody named it.
        for addrs in [vec![], vec!["203.0.113.9"], vec!["0.0.0.0"]] {
            *setup.addresses.lock().unwrap() = addrs;
            let end = setup.command().next().await;
            assert_eq!(end["type"], "failed");
            assert!(end["reason"]
                .as_str()
                .unwrap()
                .contains("none of the addresses"));
        }
    }

    #[test]
    fn pair_the_clock_goes_on() {
        let before = since_boot();
        std::thread::sleep(Duration::from_millis(5));
        let passed = since_boot() - before;
        assert!(
            passed >= Duration::from_millis(5) && passed < PATIENCE,
            "{passed:?}"
        );
    }
}
