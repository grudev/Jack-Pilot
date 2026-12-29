//! A phone reads the audit log in pages: the real program and a paired key, over mutual TLS on this
//! machine's loopback address.

mod common;

use std::fs::{OpenOptions, Permissions};
use std::io::Write;
use std::net::Ipv4Addr;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;

use common::{eventually, until, Setup, PATIENCE};
use futures_util::{SinkExt, StreamExt};
use jack_pilot::devices::Device;
use jack_pilot::state::State;
use jack_pilot_proto::tls::client_config;
use jack_pilot_proto::{Identity, PairingCode, MAX_DAEMON_FRAME};
use rustls::pki_types::ServerName;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{client_async, WebSocketStream};

/// What cannot be seen, and what it has to look like.
const UNSEEN: &str = "a\u{202e}b\u{200b}c\u{feff}d\u{e0041}";
const SEEN: &str = "a\\u202eb\\u200bc\\ufeffd\\udb40\\udc41";

struct Client {
    socket: WebSocketStream<TlsStream<TcpStream>>,
    asked: u64,
}

impl Client {
    async fn control(setup: &Setup, key: &Identity) -> Self {
        let config = client_config(key, setup.daemon_identity().fingerprint).unwrap();
        let tcp = TcpStream::connect(setup.daemon_addr()).await.unwrap();
        let name = ServerName::try_from("jack-pilot").unwrap();
        let connecting = TlsConnector::from(config).connect(name, tcp);
        let tls = timeout(PATIENCE, connecting).await.unwrap().unwrap();
        let opening = client_async("ws://jack-pilot/control", tls);
        let socket = timeout(PATIENCE, opening).await.unwrap().unwrap().0;
        let mut client = Self { socket, asked: 0 };
        let hello = json!({ "type": "hello", "proto": 1, "client": "test" });
        client.send(&hello).await;
        assert_eq!(client.next().await["type"], "ready");
        assert_eq!(client.next().await["event"], "addresses");
        client
    }

    async fn send(&mut self, message: &Value) {
        let text = message.to_string();
        self.socket.send(text.into()).await.unwrap();
    }

    async fn next(&mut self) -> Value {
        // One limit for all of it: each ping would start a limit of its own anew.
        let next = async {
            loop {
                match self.socket.next().await {
                    Some(Ok(Message::Text(text))) => {
                        assert!(text.len() <= MAX_DAEMON_FRAME, "{}", text.len());
                        return serde_json::from_str(&text).unwrap();
                    }
                    Some(Ok(Message::Ping(_))) => {}
                    other => panic!("expected a message, got {other:?}"),
                }
            }
        };
        timeout(PATIENCE, next).await.expect("no message came")
    }

    async fn ask(&mut self, mut request: Value) -> Value {
        self.asked += 1;
        request["id"] = self.asked.into();
        self.send(&request).await;
        let mut reply = self.next().await;
        // The phones are paired one after the other, so an earlier one hears of the later ones first.
        while reply["event"] == "device_paired" {
            reply = self.next().await;
        }
        assert_eq!(reply["id"], self.asked, "{reply}");
        reply
    }

    /// The entries of one page, and its `next`.
    async fn page(&mut self, before: Option<u64>, limit: Option<u64>) -> (Vec<Value>, Option<u64>) {
        let mut request = json!({ "op": "list_audit" });
        if let Some(before) = before {
            request["before"] = before.into();
        }
        if let Some(limit) = limit {
            request["limit"] = limit.into();
        }
        let mut reply = self.ask(request).await;
        assert_eq!(reply["result"], "audit", "{reply}");
        let next = reply.get("next").map(|n| n.as_u64().unwrap());
        let entries: Vec<Value> = serde_json::from_value(reply["entries"].take()).unwrap();
        (entries, next)
    }

    /// Every entry, newest first, and how many pages it took.
    async fn all(&mut self, limit: Option<u64>) -> (Vec<Value>, usize) {
        let (mut all, mut before, mut pages) = (Vec::new(), None, 0);
        loop {
            let (entries, next) = self.page(before, limit).await;
            pages += 1;
            assert!(pages <= 2000, "the pages do not end");
            all.extend(entries);
            match next {
                Some(next) => before = Some(next),
                None => return (all, pages),
            }
        }
    }

    async fn refused(&mut self, request: Value, code: &str) -> String {
        let reply = self.ask(request.clone()).await;
        let got = (&reply["result"], &reply["code"]);
        assert_eq!(got, (&"error".into(), &code.into()), "{request}: {reply}");
        reply["message"].as_str().unwrap().into()
    }
}

/// A daemon that knows a phone for each name, and whose log got `lines` before it started.
async fn setup(names: &[&str], lines: &[u8]) -> (Setup, Vec<Identity>) {
    let mut setup = Setup::new(json!([])).await;
    setup.kill_daemon();
    let state = State::open(&setup.root.join("state")).unwrap();
    let keys: Vec<_> = names
        .iter()
        .map(|name| {
            let key = Identity::generate().unwrap();
            let about = Device::new(key.fingerprint, (*name).into(), "alex".into());
            state.devices().add(about).unwrap();
            key
        })
        .collect();
    drop(state);
    append(&setup, lines);
    setup.start_daemon();
    (setup, keys)
}

fn log(setup: &Setup) -> PathBuf {
    setup.root.join("state/audit.log")
}

fn append(setup: &Setup, bytes: &[u8]) {
    let mut file = OpenOptions::new().append(true).open(log(setup)).unwrap();
    file.write_all(bytes).unwrap();
}

/// Where each whole line of the log begins, newest first.
fn ids(setup: &Setup) -> Vec<u64> {
    let bytes = std::fs::read(log(setup)).unwrap();
    let mut at = 0;
    let mut ids = Vec::new();
    for line in bytes.split_inclusive(|b| *b == b'\n') {
        if line.ends_with(b"\n") {
            ids.push(at);
        }
        at += line.len() as u64;
    }
    ids.reverse();
    ids
}

fn id_of(entry: &Value) -> u64 {
    entry["id"].as_u64().unwrap()
}

fn line(action: &str, fields: Value) -> String {
    let mut line = json!({ "ts": 1_700_000_000_000_u64, "who": "this machine", "action": action });
    for (name, value) in fields.as_object().unwrap() {
        line[name] = value.clone();
    }
    format!("{line}\n")
}

fn prompt(text: &str) -> String {
    let session = json!({ "id": "s1", "name": "login-fix" });
    line("prompt", json!({ "session": session, "text": text }))
}

/// Different in every entry, and some longer than what the daemon reads at a time.
fn numbered(n: usize) -> String {
    let long = if n % 97 == 5 { 70_000 } else { n % 61 };
    format!("prompt {n:04} {}", "x".repeat(long))
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_pages_of_1000_entries_have_no_gap_and_no_repeat() {
    let lines: String = (0..1000).map(|n| prompt(&numbered(n))).collect();
    let (setup, keys) = setup(&["Phone"], lines.as_bytes()).await;
    let mut phone = Client::control(&setup, &keys[0]).await;
    let expected = ids(&setup);
    let written: Vec<_> = (0..1000).rev().map(numbered).collect();

    for limit in [Some(1), Some(7), Some(64), Some(100), Some(5000), None] {
        let (all, pages) = phone.all(limit).await;
        let got: Vec<_> = all.iter().map(id_of).collect();
        assert!(
            got == expected,
            "{limit:?}: {} of {}",
            got.len(),
            expected.len()
        );
        let texts: Vec<_> = all.iter().filter_map(|e| e["text"].as_str()).collect();
        assert!(texts == written, "{limit:?}: the texts differ");
        // 100 at most, and 50 by default, unless the bytes end a page first.
        let most = limit.unwrap_or(50).min(100) as usize;
        assert!(pages >= expected.len().div_ceil(most), "{limit:?}: {pages}");
    }
    let count = |page: (Vec<Value>, Option<u64>)| page.0.len();
    assert_eq!(count(phone.page(None, None).await), 50);
    assert_eq!(count(phone.page(None, Some(101)).await), 100);
    assert_eq!(count(phone.page(None, Some(0)).await), 1);
}

/// A prompt whose line in the log has so many bytes, its end included.
fn prompt_line_of(bytes: usize, mark: char) -> (String, String) {
    let empty = prompt("").len();
    let text = mark.to_string().repeat(bytes - empty);
    let line = prompt(&text);
    assert_eq!(line.len(), bytes);
    (line, text)
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_lines_at_the_edge_of_a_block() {
    // The daemon looks for the start of a line in blocks of this size, from the end backwards.
    const BLOCK: usize = 64 << 10;
    let mut lines = String::new();
    let mut written = Vec::new();
    // Each length behind a short line and behind a long one.
    let lengths = [
        200,
        BLOCK - 1,
        200,
        BLOCK,
        200,
        BLOCK + 1,
        BLOCK,
        BLOCK - 1,
        BLOCK + 1,
        200,
    ];
    for (length, mark) in lengths.into_iter().zip('a'..) {
        let (line, text) = prompt_line_of(length, mark);
        lines += &line;
        written.push(text);
    }
    written.reverse();
    let (setup, keys) = setup(&["Phone"], lines.as_bytes()).await;
    let mut phone = Client::control(&setup, &keys[0]).await;
    let expected = ids(&setup);

    let (all, _) = phone.all(Some(1)).await;
    let got: Vec<_> = all.iter().map(id_of).collect();
    assert_eq!(got, expected);
    let texts: Vec<_> = all.iter().filter_map(|e| e["text"].as_str()).collect();
    assert_eq!(texts.len(), written.len());
    for (entry, (got, written)) in texts.iter().zip(&written).enumerate() {
        assert!(
            got == written,
            "entry {entry}: {} bytes of {}",
            got.len(),
            written.len()
        );
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_pages_stay_right_while_entries_are_written() {
    let lines: String = (0..60).map(|n| prompt(&numbered(n))).collect();
    let (setup, keys) = setup(&["Phone"], lines.as_bytes()).await;
    let mut phone = Client::control(&setup, &keys[0]).await;
    let mut other = Client::control(&setup, &keys[0]).await;
    let at_first = ids(&setup);

    let (mut all, mut next) = phone.page(None, Some(7)).await;
    let mut session = None;
    let mut turn = 0;
    while let Some(before) = next {
        // Entries through real operations, between two pages.
        match &session {
            None => {
                let start = json!({ "op": "start_session", "project": "shop-api" });
                let reply = other.ask(start).await;
                assert_eq!(reply["result"], "started", "{reply}");
                session = Some(reply["session"]["session"].clone());
            }
            Some(session) => {
                let name = format!("fix-{turn}");
                let rename = json!({ "op": "rename_session", "session": session, "name": name });
                assert_eq!(other.ask(rename).await["result"], "renamed");
            }
        }
        turn += 1;
        assert!(turn <= at_first.len(), "the pages do not end");
        let (entries, after) = phone.page(Some(before), Some(7)).await;
        all.extend(entries);
        next = after;
    }
    assert_eq!(all.iter().map(id_of).collect::<Vec<_>>(), at_first);
    assert!(turn > 5, "{turn}");

    // What came meanwhile is there from the start again.
    let (now, _) = phone.all(None).await;
    assert_eq!(now.len(), at_first.len() + turn);
    assert_eq!(now[0]["action"], "renamed");
    assert_eq!(now[0]["new_name"], format!("fix-{}", turn - 1));
    assert_eq!(now[turn - 1]["action"], "started");
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_no_operation_changes_the_log() {
    let (setup, keys) = setup(&["Phone"], prompt("one").as_bytes()).await;
    let mut phone = Client::control(&setup, &keys[0]).await;
    let path = log(&setup);
    let before = std::fs::read(&path).unwrap();
    let (newest, len) = (ids(&setup)[0], before.len() as u64);
    let list = |field: &str, value: Value| {
        let mut request = json!({ "op": "list_audit" });
        request[field] = value;
        request
    };

    for at in [len + 1, 1, newest + 1, len - 1, 1 << 52, u64::MAX] {
        let message = phone.refused(list("before", at.into()), "bad_frame").await;
        assert_eq!(message, "the audit log is another one now; load it again");
    }
    // The start of a line that is not there yet, and the start of the first one.
    assert_eq!(phone.page(Some(len), None).await.0.len(), ids(&setup).len());
    assert_eq!(phone.page(Some(0), None).await, (vec![], None));
    for (field, value) in [
        ("before", json!(-1)),
        ("before", json!("0")),
        ("before", json!(1.5)),
        ("limit", json!(-1)),
        ("limit", json!("all")),
    ] {
        phone.refused(list(field, value), "bad_frame").await;
    }
    for field in ["limit", "before"] {
        assert_eq!(phone.ask(list(field, json!(null))).await["result"], "audit");
    }
    assert_eq!(
        phone.ask(list("limit", u64::MAX.into())).await["result"],
        "audit"
    );
    for op in ["delete_audit", "edit_audit", "clear_audit"] {
        let request = json!({ "op": op, "before": newest, "entry": newest, "text": "two" });
        phone.refused(request, "unknown_op").await;
    }
    assert!(std::fs::read(&path).unwrap() == before, "the log changed");

    // A log that the daemon would not write to is not read either, and none is made.
    let kept = setup.root.join("kept");
    let cannot = |message: String| {
        assert_eq!(message, "the Mac cannot read the audit log now");
    };
    let set = |mode| std::fs::set_permissions(&path, Permissions::from_mode(mode)).unwrap();
    set(0o644);
    cannot(phone.refused(list("limit", 1.into()), "busy").await);
    set(0o600);
    std::fs::hard_link(&path, &kept).unwrap();
    cannot(phone.refused(list("limit", 1.into()), "busy").await);
    std::fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(&kept, &path).unwrap();
    cannot(phone.refused(list("limit", 1.into()), "busy").await);
    std::fs::remove_file(&path).unwrap();
    cannot(phone.refused(list("limit", 1.into()), "busy").await);
    assert!(!path.exists(), "it was created");
    assert!(std::fs::read(&kept).unwrap() == before, "the log changed");
    // Why, is only for the log on the Mac. A thread collects it, and can be behind the reply.
    eventually("the reason in the daemon's log", || {
        setup.daemon_log().contains("there is no ").then_some(())
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_unseen_characters_in_names_are_escaped() {
    let name = format!("Phone {UNSEEN}");
    let shown = format!("Phone {SEEN}");
    let session = json!({ "id": UNSEEN, "name": name });
    let typed = format!("one\ntwo\tthree\r\nfour\rfive {UNSEEN} é📱");
    let lines = line("renamed", json!({ "session": session, "new_name": name }))
        + &line(UNSEEN, json!({ "reason": name, "last": name }))
        + &prompt(&typed);
    let (setup, keys) = setup(&["Phone", &name], lines.as_bytes()).await;
    let mut odd = Client::control(&setup, &keys[1]).await;
    let mut phone = Client::control(&setup, &keys[0]).await;
    let revoke = json!({ "op": "revoke_device", "fingerprint": keys[1].fingerprint.to_string() });
    assert_eq!(phone.ask(revoke).await["result"], "revoked");
    let end = timeout(PATIENCE, odd.socket.next()).await;
    drop(end.expect("it stays connected"));

    let (all, _) = phone.all(None).await;
    let first = |action: &str| all.iter().find(|e| e["action"] == action).unwrap();
    assert_eq!(first("revoked")["device"]["name"], shown);
    let connected = all.iter().filter(|e| e["action"] == "connected");
    assert!(connected.into_iter().any(|e| e["by"]["name"] == shown));
    let renamed = first("renamed");
    assert_eq!(renamed["session"], json!({ "id": SEEN, "name": shown }));
    assert_eq!(renamed["new_name"], shown);
    let unknown = first(SEEN);
    assert_eq!(
        (&unknown["reason"], &unknown["last"]),
        (&json!(shown), &json!(shown))
    );
    let text = format!("one\ntwo\tthree\r\nfour\\u000dfive {SEEN} é📱");
    assert_eq!(first("prompt")["text"], text);
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_no_path_of_the_user_and_no_secret_goes_out() {
    let (mut setup, keys) = setup(&["Phone"], b"").await;
    // As the daemon has it.
    let home = setup.root.join("alex").to_str().unwrap().to_owned();
    let path = format!("{home}/.jack-pilot/devices.json");
    let session = json!({ "id": "s1", "name": format!("in {home}") });
    let device = json!({ "name": home, "fingerprint": keys[0].fingerprint.to_string() });
    let lines = line(
        "pairing_refused",
        json!({ "reason": format!("cannot read {path}") }),
    ) + &line("renamed", json!({ "session": session, "new_name": path }))
        + &line(
            "revoked",
            json!({ "who": { "device": device }, "device": device }),
        )
        + &line(&path, json!({ "last": path, "path": path }))
        + &prompt(&path);
    append(&setup, lines.as_bytes());

    // A real pairing, so that there is a secret and a person who approved it.
    let (mut window, code) = setup.pairing();
    let (secret, new_key) = pair(&code, &mut window).await;
    until(&window.said, "Paired Test phone");
    let written = std::fs::read_to_string(log(&setup)).unwrap();
    let entries = written.lines().map(|l| serde_json::from_str(l).unwrap());
    let paired: Value = entries
        .into_iter()
        .find(|e: &Value| e["action"] == "paired")
        .expect("no pairing in the log");
    let login = paired["approved_by"].as_str().unwrap().to_owned();
    assert!(!login.is_empty() && written.contains(&home));

    let mut phone = Client::control(&setup, &new_key).await;
    let (mut all, _) = phone.all(Some(3)).await;
    let first = |action: &str| all.iter().find(|e| e["action"] == action).unwrap().clone();
    assert_eq!(first("paired")["by"]["name"], "Test phone");
    assert_eq!(
        first("pairing_refused")["reason"],
        "cannot read ~/.jack-pilot/devices.json"
    );
    let renamed = first("renamed");
    assert_eq!(renamed["session"]["name"], "in ~");
    assert_eq!(renamed["new_name"], "~/.jack-pilot/devices.json");
    assert_eq!(first("revoked")["by"]["name"], "~");
    assert_eq!(first("revoked")["device"]["name"], "~");
    assert_eq!(
        first("~/.jack-pilot/devices.json")["last"],
        "~/.jack-pilot/devices.json"
    );
    // What a person typed stays as it was.
    assert_eq!(first("prompt")["text"], path);

    for entry in &mut all {
        let entry = entry.as_object_mut().unwrap();
        assert!(!entry.contains_key("approved_by") && !entry.contains_key("path"));
        if entry["action"] == "prompt" {
            entry.remove("text");
        }
        // Random letters could spell anything.
        for device in ["by", "device"] {
            if let Some(device) = entry.get_mut(device) {
                device.as_object_mut().unwrap().remove("fingerprint");
            }
        }
    }
    let all = json!(all).to_string();
    assert!(!all.contains(&home), "{all}");
    assert!(!all.contains(&secret), "the secret is in a page");
    assert!(!all.contains(&login), "who approved is in a page");
}

/// Pairs a new key as a phone does, and agrees on the Mac. Returns the secret of the code.
async fn pair(code: &PairingCode, window: &mut common::Window) -> (String, Identity) {
    let uri = common::text(&window.said);
    let uri = uri.lines().find(|l| l.starts_with("jackpilot://")).unwrap();
    let secret = uri.split("&s=").nth(1).unwrap();
    let secret = secret.split('&').next().unwrap().to_owned();

    let key = Identity::generate().unwrap();
    let config = client_config(&key, code.fingerprint).unwrap();
    let tcp = TcpStream::connect((Ipv4Addr::LOCALHOST, code.pair_port));
    let name = ServerName::try_from("jack-pilot").unwrap();
    let connecting = TlsConnector::from(config).connect(name, tcp.await.unwrap());
    let tls = timeout(PATIENCE, connecting).await.unwrap().unwrap();
    let mut socket = client_async("ws://jack-pilot/pair", tls).await.unwrap().0;
    let request = json!({ "proto": 1, "secret": secret, "device_name": "Test phone" });
    socket.send(request.to_string().into()).await.unwrap();
    for expected in ["confirming", "paired"] {
        let reply = timeout(PATIENCE, socket.next()).await.unwrap();
        let reply: Value =
            serde_json::from_str(reply.unwrap().unwrap().to_text().unwrap()).unwrap();
        assert_eq!(reply["type"], expected);
        if expected == "confirming" {
            until(&window.said, "[y/N]");
            window.types("y\n");
        }
    }
    (secret, key)
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_a_damaged_line_is_an_entry_too() {
    let good = prompt("good");
    let damaged: &[&[u8]] = &[
        b"not JSON\n",
        // Cut off by a crash.
        &good.as_bytes()[..good.len() - 20],
        b"\n",
        b"\n",
        b"[1,2]\n",
        b"{\"who\":\"this machine\",\"action\":\"connected\"}\n",
        b"{\"ts\":1,\"who\":\"somebody\",\"action\":\"connected\"}\n",
        b"{\"ts\":1,\"action\":\"connected\"}\n",
        b"{\"ts\":9007199254740992,\"who\":\"this machine\",\"action\":\"connected\"}\n",
        b"{\"ts\":1,\"who\":\"this machine\",\"action\":\"\xff SECRET\"}\n",
    ];
    // Longer than any entry of a daemon, and one that would grow too large for a reply.
    let endless = format!("{}\n", "SECRET ".repeat(1_300_000));
    let swelling = prompt("SECRET").replace("SECRET", &"\u{7f}".repeat(3 << 20));
    let later = json!({ "text": "go", "approved_by": "SECRET", "SECRET": 1, "count": "SECRET" });
    let mut lines = good.clone().into_bytes();
    for part in damaged {
        lines.extend_from_slice(part);
    }
    lines.extend_from_slice(endless.as_bytes());
    lines.extend_from_slice(swelling.as_bytes());
    lines.extend_from_slice(line("from_the_future", later).as_bytes());
    lines.extend_from_slice(good.as_bytes());
    let (setup, keys) = setup(&["Phone"], &lines).await;
    let mut phone = Client::control(&setup, &keys[0]).await;

    for limit in [1, 100] {
        let (all, _) = phone.all(Some(limit)).await;
        assert_eq!(all.iter().map(id_of).collect::<Vec<_>>(), ids(&setup));
        let actions: Vec<_> = all.iter().map(|e| e["action"].as_str().unwrap()).collect();
        // `connected` and, at the other end, `log_created` are the daemon's own.
        let unreadable = damaged.len() - 1 + 2;
        let mut expected = vec!["connected", "prompt", "from_the_future"];
        expected.extend(vec!["unreadable"; unreadable]);
        expected.extend(["prompt", "log_created"]);
        assert_eq!(actions, expected);
        for entry in all.iter().filter(|e| e["action"] == "unreadable") {
            let bare = json!({ "id": entry["id"], "ts": 0, "action": "unreadable" });
            assert_eq!(*entry, bare);
        }
        assert!(!json!(all).to_string().contains("SECRET"));
        let later = json!({
            "id": all[2]["id"], "ts": 1_700_000_000_000_u64, "action": "from_the_future",
            "text": "go",
        });
        assert_eq!(all[2], later);
    }

    // An entry without its line end is still being written.
    let newest = phone.page(None, Some(1)).await;
    let (start, end) = good.split_at(good.len() / 2);
    append(&setup, start.as_bytes());
    assert_eq!(phone.page(None, Some(1)).await, newest);
    append(&setup, end.as_bytes());
    let (now, _) = phone.page(None, Some(1)).await;
    assert_eq!(now[0]["text"], "good");
    assert_eq!(id_of(&now[0]), ids(&setup)[0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn audit_a_page_has_a_limit_in_bytes() {
    let medium = "m".repeat(100 << 10);
    // The largest there can be, and every byte of it grows when it is escaped.
    let huge = "\u{7f}".repeat(1 << 20);
    let lines: String = [&medium, &medium, &medium, &huge, &medium]
        .map(|text| prompt(text))
        .concat();
    let (setup, keys) = setup(&["Phone"], lines.as_bytes()).await;
    let mut phone = Client::control(&setup, &keys[0]).await;

    let (mut before, mut pages) = (None, Vec::new());
    loop {
        let (entries, next) = phone.page(before, Some(100)).await;
        let size: usize = entries.iter().map(|e| e.to_string().len()).sum();
        assert!(entries.len() == 1 || size <= 256 << 10, "{size}");
        pages.push(entries);
        match next {
            Some(next) => before = Some(next),
            None => break,
        }
    }
    let actions: Vec<Vec<_>> = pages
        .iter()
        .map(|page| page.iter().map(|e| e["action"].as_str().unwrap()).collect())
        .collect();
    let expected: [&[&str]; 4] = [
        &["connected", "prompt"],
        &["prompt"],
        &["prompt", "prompt"],
        &["prompt", "log_created"],
    ];
    assert_eq!(actions, expected);
    assert_eq!(pages[1][0]["text"], "\\u007f".repeat(1 << 20));
    let got: Vec<_> = pages.concat().iter().map(id_of).collect();
    assert_eq!(got, ids(&setup));
}
