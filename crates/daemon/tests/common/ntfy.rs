//! A pretend ntfy on this machine's loopback address, and a phone's side of the encryption. `src/push.rs` uses
//! this file for its tests too.

use std::collections::VecDeque;
use std::io::{ErrorKind, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;
use ring::aead::{Aad, LessSafeKey, Nonce, UnboundKey, AES_128_GCM};
use ring::agreement::{agree_ephemeral, EphemeralPrivateKey, UnparsedPublicKey, ECDH_P256};
use ring::hmac::{self, HMAC_SHA256};
use ring::rand::SystemRandom;
use serde_json::{json, Value};

pub const TOKEN: &str = "tk_invented0token0for0tests";
/// Only reached when something is broken.
const PATIENCE: Duration = Duration::from_secs(60);

#[derive(Clone)]
pub enum Answer {
    Status(u16),
    /// Exactly these bytes, and then the end of the connection.
    Raw(String),
    /// Nothing until [`Ntfy::release`], and then this status.
    Held(u16),
    /// An answer that goes on without an end, a byte at a time.
    Drip,
}

#[derive(Clone)]
pub struct Request {
    pub head: String,
    pub body: Vec<u8>,
}

impl Request {
    pub fn topic(&self) -> &str {
        let path = self.head.strip_prefix("POST /").expect("another method");
        path.split('?').next().unwrap()
    }
}

#[derive(Default)]
struct Now {
    /// For the next requests, one each. After them, `always` counts.
    next: VecDeque<Answer>,
    always: Option<Answer>,
    released: bool,
    connections: usize,
    got: Vec<Request>,
    /// Requests without an answer now, and the most that there ever were.
    open: usize,
    most_open: usize,
    /// Requests that the other side gave up.
    cut: usize,
}

type Shared = Arc<(Mutex<Now>, Condvar)>;

pub struct Ntfy {
    pub port: u16,
    now: Shared,
}

impl Ntfy {
    /// It takes every message until it is told something else.
    pub fn open() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let now = Shared::default();
        let shared = now.clone();
        thread::spawn(move || {
            for stream in listener.incoming() {
                let (stream, shared) = (stream.unwrap(), shared.clone());
                change(&shared, |now| now.connections += 1);
                thread::spawn(move || serve(stream, &shared));
            }
        });
        Self { port, now }
    }

    pub fn origin(&self) -> String {
        format!("http://127.0.0.1:{}", self.port)
    }

    /// A new address on this server, as ntfy's app makes them.
    pub fn endpoint(&self) -> String {
        format!("{}/{}?up=1", self.origin(), new_topic())
    }

    pub fn next(&self, answers: impl IntoIterator<Item = Answer>) {
        change(&self.now, |now| now.next.extend(answers));
    }

    pub fn always(&self, answer: Answer) {
        change(&self.now, |now| now.always = Some(answer));
    }

    /// Those that are held get their answer, and later ones at once.
    pub fn release(&self) {
        change(&self.now, |now| now.released = true);
    }

    pub fn hold_again(&self) {
        change(&self.now, |now| now.released = false);
    }

    pub fn requests(&self) -> Vec<Request> {
        self.lock().got.clone()
    }

    pub fn connections(&self) -> usize {
        self.lock().connections
    }

    pub fn most_open(&self) -> usize {
        self.lock().most_open
    }

    /// Waits until so many requests came, and returns all.
    pub fn until(&self, count: usize) -> Vec<Request> {
        self.wait(&format!("{count} requests"), |now| now.got.len() >= count);
        self.requests()
    }

    /// Waits until the other side gave up so many requests that had no answer.
    pub fn until_cut(&self, count: usize) {
        self.wait(&format!("{count} given up"), |now| now.cut >= count);
    }

    fn wait(&self, what: &str, is: impl Fn(&Now) -> bool) {
        let waited = self
            .now
            .1
            .wait_timeout_while(self.lock(), PATIENCE, |now| !is(now));
        let (now, time) = waited.unwrap();
        assert!(!time.timed_out(), "never {what}: {}", now.got.len());
    }

    fn lock(&self) -> MutexGuard<'_, Now> {
        self.now.0.lock().unwrap()
    }
}

pub fn new_topic() -> String {
    format!("up{}", &uuid::Uuid::new_v4().simple().to_string()[..12])
}

fn change(shared: &Shared, change: impl FnOnce(&mut Now)) {
    change_and_get(shared, change);
}

fn change_and_get<T>(shared: &Shared, change: impl FnOnce(&mut Now) -> T) -> T {
    let got = change(&mut shared.0.lock().unwrap());
    shared.1.notify_all();
    got
}

fn serve(mut stream: TcpStream, shared: &Shared) {
    let Some(request) = read_request(&mut stream) else {
        return;
    };
    let answer = change_and_get(shared, |now| {
        now.got.push(request);
        now.open += 1;
        now.most_open = now.most_open.max(now.open);
        let next = now.next.pop_front().or(now.always.clone());
        next.unwrap_or(Answer::Status(200))
    });
    let cut = match answer {
        Answer::Status(status) => write_status(&mut stream, status),
        Answer::Raw(bytes) => stream.write_all(bytes.as_bytes()).is_err(),
        Answer::Held(status) => held(&mut stream, shared) || write_status(&mut stream, status),
        Answer::Drip => {
            let _ = stream.write_all(b"HTTP/1.1 200 OK\r\nX: ");
            while stream.write_all(b"x").is_ok() {
                thread::sleep(Duration::from_millis(20));
            }
            true
        }
    };
    change(shared, |now| {
        now.open -= 1;
        now.cut += usize::from(cut);
    });
}

/// Whether the other side was gone first.
fn write_status(stream: &mut TcpStream, status: u16) -> bool {
    let answer = format!("HTTP/1.1 {status} x\r\nContent-Length: 0\r\n\r\n");
    stream.write_all(answer.as_bytes()).is_err()
}

/// Waits for the release. True if the other side gave up before.
fn held(stream: &mut TcpStream, shared: &Shared) -> bool {
    stream
        .set_read_timeout(Some(Duration::from_millis(10)))
        .unwrap();
    while !shared.0.lock().unwrap().released {
        match stream.read(&mut [0]) {
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            _ => return true,
        }
    }
    false
}

/// `None` if the connection ended before a whole request was there.
fn read_request(stream: &mut TcpStream) -> Option<Request> {
    let mut head = Vec::new();
    while !head.ends_with(b"\r\n\r\n") {
        let mut byte = [0];
        stream.read_exact(&mut byte).ok()?;
        head.push(byte[0]);
    }
    let head = String::from_utf8(head).unwrap();
    let length = head
        .lines()
        .find_map(|line| line.strip_prefix("content-length: "));
    let mut body = vec![0; length.expect("no length").parse().unwrap()];
    stream.read_exact(&mut body).ok()?;
    Some(Request { head, body })
}

/// The keys of one subscription, with the private one.
pub struct Keys {
    private: EphemeralPrivateKey,
    pub public: String,
    pub auth: String,
}

impl Keys {
    pub fn new() -> Self {
        let private = EphemeralPrivateKey::generate(&ECDH_P256, &SystemRandom::new()).unwrap();
        let public = B64.encode(private.compute_public_key().unwrap());
        let auth = B64.encode(uuid::Uuid::new_v4().as_bytes());
        Self {
            private,
            public,
            auth,
        }
    }

    /// The request that registers them with this endpoint.
    pub fn register(&self, endpoint: &str) -> Value {
        json!({
            "op": "register_push", "endpoint": endpoint,
            "public_key": self.public, "auth_secret": self.auth,
        })
    }

    /// The event in a push, and how long the text was.
    pub fn event(&self, push: &Request) -> (Value, usize) {
        let text = self.open(&push.body);
        (serde_json::from_slice(&text).unwrap(), text.len())
    }

    pub fn open(&self, message: &[u8]) -> Vec<u8> {
        // `ring` lets a private key work only once, but a phone reads many messages with one.
        assert!(!std::mem::needs_drop::<EphemeralPrivateKey>());
        // SAFETY: the key is only bytes and a reference to something static, so a copy of it is as good.
        let private = unsafe { std::ptr::read(&self.private) };
        let peer = UnparsedPublicKey::new(&ECDH_P256, &message[21..86]);
        let [public, auth] = [&self.public, &self.auth].map(|key| B64.decode(key).unwrap());
        agree_ephemeral(private, &peer, |shared| {
            open_with(shared, &public, &auth, message)
        })
        .unwrap()
    }
}

/// RFC 8291 and RFC 8188, written from their text and apart from the daemon's code.
pub fn open_with(shared: &[u8], public: &[u8], auth: &[u8], message: &[u8]) -> Vec<u8> {
    let mac = |key: &[u8], parts: &[&[u8]]| {
        let tag = hmac::sign(&hmac::Key::new(HMAC_SHA256, key), &parts.concat());
        tag.as_ref().to_vec()
    };
    let (salt, rest) = message.split_at(16);
    assert_eq!(rest[..5], [0, 0, 16, 0, 65], "record size and key length");
    let (sender, record) = rest[5..].split_at(65);
    let key = mac(auth, &[shared]);
    let input = mac(&key, &[b"WebPush: info\0", public, sender, &[1]]);
    let key = mac(salt, &[&input]);
    let content = mac(&key, &[b"Content-Encoding: aes128gcm\0", &[1]]);
    let nonce = mac(&key, &[b"Content-Encoding: nonce\0", &[1]]);
    let content = LessSafeKey::new(UnboundKey::new(&AES_128_GCM, &content[..16]).unwrap());
    let nonce = Nonce::try_assume_unique_for_key(&nonce[..12]).unwrap();
    let mut record = record.to_vec();
    let plain = content
        .open_in_place(nonce, Aad::empty(), &mut record)
        .unwrap();
    let (end, text) = plain.split_last().unwrap();
    assert_eq!(*end, 2, "not the last record");
    text.to_vec()
}
