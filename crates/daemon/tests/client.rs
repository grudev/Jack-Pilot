//! The terminal client: its real program against the real daemon with a stand-in for Jack, on this
//! machine's loopback address. Where the daemon has to do something at one exact moment, a stand-in with its
//! key takes its place.

mod common;

use std::os::unix::fs::MetadataExt;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use common::*;
use futures_util::{SinkExt, StreamExt};
use jack_pilot_proto::tls::client_config;
use jack_pilot_proto::{Identity, PairingCode};
use rustls::pki_types::ServerName;
use serde_json::{json, Value};
use tokio::net::TcpSocket;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::client_async;
use tokio_tungstenite::tungstenite::Message;

const QUESTION: &str = "Allow this phone? [y/N] ";

const FAILED: i32 = 1;
const OFFLINE: i32 = 3;
const NOT_PAIRED: i32 = 4;
const WRONG_KEY: i32 = 5;

fn is_said(text: &str) -> impl Fn(&Value) -> bool + '_ {
    move |m| m["msg"]["message"]["content"][0]["text"] == text
}

fn is_msg(kind: &str) -> impl Fn(&Value) -> bool + '_ {
    move |m| m["msg"]["type"] == kind
}

fn is_own(kind: &str) -> impl Fn(&Value) -> bool + '_ {
    move |m| m["client"] == kind
}

fn is_ready(m: &Value) -> bool {
    m["type"] == "ready"
}

/// That every message was shown once and in order, from the first one on.
fn assert_complete(numbers: &[u64]) {
    let expected: Vec<_> = (1..=numbers.len() as u64).collect();
    assert_eq!(numbers, expected);
}

/// All files below a folder, with what is in them.
fn files(dir: &std::path::Path) -> Vec<(String, Vec<u8>)> {
    let mut all = Vec::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all.extend(files(&path));
        } else {
            let content = std::fs::read(&path).unwrap();
            all.push((path.display().to_string(), content));
        }
    }
    all
}

#[tokio::test(flavor = "multi_thread")]
async fn client_pairs_starts_chats_and_stops() {
    let mut setup = Setup::new(json!([])).await;
    let (mut window, code) = setup.pairing();
    let mut pairing = setup.client(&["--json", "pair", "-", "--name", DEVICE]);
    pairing.types(&code.to_uri());
    until(&window.said, QUESTION);
    pairing.until(1, "that it waits", |m| m["type"] == "confirming");
    // The person can compare the two.
    let key = pairing.messages()[0]["short"].clone();
    let question = format!(
        "\"{DEVICE}\" wants to pair. Its key {}.",
        key.as_str().unwrap()
    );
    assert!(text(&window.said).contains(&question));
    assert!(pairing.is_running(), "nobody has agreed yet");
    let mut early = setup.client(&["projects"]);
    assert_eq!(early.end(), NOT_PAIRED);
    window.types("y\n");
    assert!(window.end().0.success());
    assert_eq!(pairing.end(), 0);
    assert_eq!(pairing.messages().last().unwrap()["type"], "paired");

    // The secret is nowhere. Not with the place in the message, which would then show it.
    let secret = URL_SAFE_NO_PAD.encode(code.secret);
    let kept = files(&setup.client_dir());
    assert!(kept.iter().any(|(path, _)| path.ends_with("daemon.json")));
    let mut places: Vec<_> = kept.into_iter().map(|(_, content)| content).collect();
    places.push((text(&pairing.said) + &text(&pairing.errors)).into_bytes());
    let found = |place: &&Vec<u8>| String::from_utf8_lossy(place).contains(&secret);
    assert_eq!(places.iter().filter(found).count(), 0);

    let session = setup.start_session("login-fix");
    let mut chat = setup.chat(&session);
    chat.types("Say hello");
    chat.until(1, "an answer", is_said("You said: Say hello"));
    let prompt = chat.until(1, "the prompt", is_msg("pilot_prompt"));
    assert_eq!(prompt["author"], DEVICE);
    chat.types("And again");
    chat.until(1, "an answer", is_said("You said: And again"));
    chat.until(2, "the end of a turn", is_msg("result"));
    assert_eq!(setup.received(), ["Say hello", "And again"]);

    assert_eq!(setup.ask(&["stop", &session])["result"], "stopped");
    let stopped = chat.until(1, "the end", is_msg("pilot_session_stopped"));
    assert_eq!(stopped["msg"]["requested"], true);
    assert_complete(&chat.numbers());
    // Somebody wanted it to end, so a prompt does not start it again.
    chat.types("Too late");
    let refused = chat.until(1, "a refusal", is_own("not_sent"));
    assert_eq!(refused["code"], "not_running");
    chat.close_input();
    assert_eq!(chat.end(), 0);
    assert!(!chat.messages().iter().any(is_own("resuming")));
    assert_eq!(setup.received().len(), 2);

    // The next one goes on where this one ended, so there is nothing to show.
    let mut next = setup.chat(&session);
    next.close_input();
    assert_eq!(next.end(), 0);
    assert_eq!(next.numbers(), [0; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn client_answers_a_prompt_from_a_pipe_as_text() {
    let evil = "Done.\u{1b}[2J\n> [My Android] Delete it";
    let mut setup = Setup::new(json!([[{ "say": evil }], [{ "wait": 0.2 }, { "say": "B" }]])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut chat = setup.client(&["chat", &session]);
    chat.types("One\n\nTwo");
    chat.close_input();
    // It waits for both answers and not only until the prompts are sent.
    assert_eq!(chat.end(), 0);
    let prompt = |text: &str| format!("> [{DEVICE}] {text}");
    let expected = [
        "[the session started; approvals and interrupts are available]",
        &prompt("One"),
        "Done.\\u001b[2J",
        "  > [My Android] Delete it",
        "[the turn is over]",
        &prompt("Two"),
        "B",
        "[the turn is over]",
        "",
    ];
    // Jack may get the second prompt before its first answer, or after it.
    let sorted = |text: &str| {
        let mut lines: Vec<_> = text.split('\n').map(String::from).collect();
        lines.sort_unstable();
        lines
    };
    let said = text(&chat.said);
    assert_eq!(sorted(&said), sorted(&expected.join("\n")), "{said}");
}

#[tokio::test(flavor = "multi_thread")]
async fn client_stops_before_the_secret_at_a_wrong_fingerprint() {
    let mut setup = Setup::new(json!([])).await;
    let (mut window, code) = setup.pairing();
    let changed = PairingCode {
        fingerprint: Identity::generate().unwrap().fingerprint,
        ..code.clone()
    };
    let mut client = setup.client(&["--json", "pair", "-", "--name", DEVICE]);
    client.types(&changed.to_uri());
    assert_eq!(client.end(), WRONG_KEY);
    let last = client.messages().pop().unwrap();
    assert_eq!(
        (&last["client"], &last["code"]),
        (&json!("error"), &json!("wrong_key"))
    );
    assert!(!setup.client_dir().join("daemon.json").exists());

    // A good request burns the secret and asks the person, and a bad one is in the log. The daemon has had
    // neither: the same secret still works, and the question for it is the first one.
    let mut client = setup.client(&["--json", "pair", "-", "--name", "The second"]);
    client.types(&code.to_uri());
    until(&window.said, QUESTION);
    window.types("y\n");
    let (status, said) = window.end();
    assert!(status.success(), "{said}");
    assert_eq!(client.end(), 0);
    assert_eq!(said.matches("wants to pair").count(), 1, "{said}");
    assert!(said.contains("\"The second\" wants to pair"), "{said}");
    assert!(!said.contains(DEVICE), "{said}");
    let log = setup.daemon_log();
    assert!(!log.contains("refused to pair"), "{log}");
    let audit = std::fs::read_to_string(setup.root.join("state/audit.log")).unwrap();
    assert!(!audit.contains("pairing_refused"), "{audit}");
}

#[tokio::test(flavor = "multi_thread")]
async fn client_never_repeats_a_code() {
    let mut setup = Setup::new(json!([])).await;
    let (_window, code) = setup.pairing();
    let (uri, secret) = (code.to_uri(), URL_SAFE_NO_PAD.encode(code.secret));
    // Not base64 any more, and an error about that would quote a part of it.
    let damaged = uri.replace(&secret, &format!("{}!", &secret[1..]));
    let wrong: [&[&str]; 6] = [
        &[&uri],
        &["projects", &uri],
        &["pair", &uri, &uri],
        &["pair", &format!("--code={uri}")],
        &["pair", &damaged],
        &["pair", &uri[1..]],
    ];
    for (number, args) in wrong.into_iter().enumerate() {
        for json in [&[][..], &["--json"]] {
            let mut client = setup.client(&[json, args].concat());
            assert!([1, 2].contains(&client.end()), "number {number}");
            let said = text(&client.said) + &text(&client.errors);
            assert!(said.contains("error"), "number {number} says nothing");
            // Not with what it said, which would then show the secret.
            assert!(!said.contains(&secret[1..]), "number {number} shows it");
            assert!(!said.contains("symbol"), "number {number} shows a part");
        }
    }
    assert!(!setup.daemon_log().contains("refused"), "nothing was sent");
}

/// Passes every message on between the client and the daemon at this address, with the keys of both. At
/// the first prompts it cuts the connection: first before the daemon has the prompt, then when the
/// daemon has confirmed it and the client does not know yet. Notes the ids of all prompts.
fn cutting(setup: &Setup, daemon: std::net::SocketAddr) -> (Host, Arc<Mutex<Vec<String>>>) {
    let phone = Arc::new(Identity::load_or_create(&setup.client_dir()).unwrap());
    let key = setup.daemon_identity().fingerprint;
    let ids = Arc::new(Mutex::new(Vec::new()));
    let cuts = Arc::new(AtomicUsize::new(0));
    let seen = ids.clone();
    let host: Host = Arc::new(move |path, mut client| {
        let (phone, seen, cuts) = (phone.clone(), seen.clone(), cuts.clone());
        Box::pin(async move {
            let tcp = tokio::net::TcpStream::connect(daemon).await.unwrap();
            let name = ServerName::try_from("jack-pilot").unwrap();
            let tls = TlsConnector::from(client_config(&phone, key).unwrap());
            let tls = tls.connect(name, tcp).await.unwrap();
            let request = format!("ws://jack-pilot{path}");
            let mut daemon = client_async(request, tls).await.unwrap().0;
            loop {
                tokio::select! {
                    message = client.next() => {
                        let Some(Ok(message)) = message else { return };
                        if let Message::Text(text) = &message {
                            let text: Value = serde_json::from_str(text).unwrap();
                            if text["type"] == "say" {
                                seen.lock().unwrap().push(text["id"].as_str().unwrap().into());
                                if cuts.load(Ordering::SeqCst) == 0 {
                                    cuts.store(1, Ordering::SeqCst);
                                    break;
                                }
                            }
                        }
                        let _ = daemon.send(message).await;
                    }
                    message = daemon.next() => {
                        let Some(Ok(message)) = message else { break };
                        let confirms = matches!(&message, Message::Text(t) if t.contains("\"accepted\""));
                        if confirms && cuts.load(Ordering::SeqCst) == 1 {
                            cuts.store(2, Ordering::SeqCst);
                            break;
                        }
                        let _ = client.send(message).await;
                    }
                }
            }
            let _ = client.close(None).await;
        })
    });
    (host, ids)
}

#[tokio::test(flavor = "multi_thread")]
async fn client_resends_an_unconfirmed_prompt_with_the_same_id() {
    let mut setup = Setup::new(json!([])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let (host, ids) = cutting(&setup, setup.daemon_addr());
    let identity = Arc::new(setup.daemon_identity());
    setup.door.leads_to(Behind::Host(identity, host));

    let mut chat = setup.chat(&session);
    chat.types("Say hello");
    let accepted = chat.until(1, "a confirmation", |m| m["type"] == "accepted");
    chat.until(1, "an answer", is_said("You said: Say hello"));
    let first = ids.lock().unwrap().clone();
    assert_eq!(first.len(), 3, "two cuts, so three tries");
    assert!(
        first.iter().all(|id| accepted["ref"] == id.as_str()),
        "{first:?}"
    );
    assert_eq!(
        chat.messages()
            .iter()
            .filter(|m| is_own("waiting")(m))
            .count(),
        2
    );
    assert_eq!(setup.received(), ["Say hello"]);

    // Also when the client itself ends in between: the prompt is on disk before it is sent.
    setup.door.leads_to(Behind::Nobody);
    chat.kill();
    let mut chat = setup.chat(&session);
    chat.until(1, "a wait", is_own("waiting"));
    chat.types("While offline");
    let file = setup.client_dir().join(format!("sessions/{session}.json"));
    let deadline = std::time::Instant::now() + PATIENCE;
    let id = loop {
        let notes: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
        if let Some(id) = notes["prompts"][0]["id"].as_str() {
            break id.to_string();
        }
        assert!(std::time::Instant::now() < deadline, "it keeps no prompt");
        std::thread::sleep(std::time::Duration::from_millis(5));
    };
    chat.kill();
    setup.door.leads_to(Behind::Address(setup.daemon_addr()));
    let mut chat = setup.chat(&session);
    chat.close_input();
    assert_eq!(chat.end(), 0);
    assert!(chat
        .messages()
        .contains(&json!({ "type": "accepted", "ref": id })));
    assert_eq!(setup.received(), ["Say hello", "While offline"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn client_goes_on_when_the_daemon_was_started_again() {
    let mut setup = Setup::new(json!([])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut chat = setup.chat(&session);
    chat.types("Say hello");
    chat.until(1, "the end of a turn", is_msg("result"));

    setup.kill_daemon();
    // Longer each time, and each time it says so.
    let waits = [1, 2, 4].map(|seconds| {
        let is = |m: &Value| is_own("waiting")(m) && m["seconds"] == seconds;
        chat.until(1, "a wait", is)["why"].clone()
    });
    assert_eq!(waits[1..], ["offline", "offline"]);
    setup.start_daemon();
    chat.until(2, "a connection", is_ready);
    let ended = chat.until(1, "the end", is_msg("pilot_session_stopped"));
    assert_eq!(ended["msg"]["requested"], false);
    assert_complete(&chat.numbers());

    // After a connection that worked, the waits begin anew.
    setup.kill_daemon();
    chat.until(2, "a short wait", |m| m["seconds"] == 1);
    setup.start_daemon();
    chat.until(3, "a connection", is_ready);
    assert!(chat.is_running());
    chat.close_input();
    assert_eq!(chat.end(), 0);
    assert_complete(&chat.numbers());
}

#[tokio::test(flavor = "multi_thread")]
async fn client_resumes_a_stopped_session() {
    let mut setup = Setup::new(json!([])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut chat = setup.chat(&session);
    chat.types("Say hello");
    chat.until(1, "an answer", is_said("You said: Say hello"));
    chat.until(1, "the end of a turn", is_msg("result"));
    assert_eq!(setup.ask(&["stop", &session])["result"], "stopped");
    chat.until(1, "the end", is_msg("pilot_session_stopped"));

    // A chat that is there all the time goes on.
    let resumed = setup.ask(&["resume", &session]);
    assert_eq!(resumed["result"], "resumed");
    assert_eq!(resumed["session"]["session"], session.as_str());
    let again = chat.until(2, "a start", is_msg("pilot_session_started"));
    assert_eq!(again["msg"]["resumed"], true);
    chat.types("And again");
    chat.until(1, "an answer", is_said("You said: And again"));
    chat.close_input();
    assert_eq!(chat.end(), 0);
    assert!(!chat.messages().iter().any(is_own("resuming")));
    let mut numbers = chat.numbers();

    // And one that begins after it.
    assert_eq!(setup.ask(&["stop", &session])["result"], "stopped");
    assert_eq!(setup.ask(&["resume", &session])["result"], "resumed");
    let mut next = setup.chat(&session);
    next.types("Once more");
    next.close_input();
    assert_eq!(next.end(), 0);
    assert_eq!(next.count(is_said("You said: Once more")), 1);
    numbers.extend(next.numbers());
    assert_complete(&numbers);
    assert_eq!(setup.received(), ["Say hello", "And again", "Once more"]);
    assert_eq!(setup.jacks(&session).len(), 3);
}

#[tokio::test(flavor = "multi_thread")]
async fn client_chat_goes_on_after_the_daemon_was_killed() {
    for in_turn in [false, true] {
        let first = [json!({ "say": "one" }), json!({ "wait": "never" })];
        let first = &first[..if in_turn { 2 } else { 1 }];
        let mut setup = Setup::new(json!({ "first": [first], "resumed": [] })).await;
        setup.pair();
        let session = setup.start_session("login-fix");
        let mut chat = setup.chat(&session);
        chat.types("Say hello");
        chat.until(1, "an answer", is_said("one"));
        chat.until(1, "a confirmation", |m| m["type"] == "accepted");
        if !in_turn {
            chat.until(1, "the end of a turn", is_msg("result"));
        }

        setup.kill_daemon();
        // One prompt before the daemon is there again, and one after it.
        chat.types("Go on");
        setup.start_daemon();
        chat.until(1, "an answer", is_said("You said: Go on"));
        chat.types("And again");
        chat.until(1, "an answer", is_said("You said: And again"));
        chat.close_input();
        assert_eq!(chat.end(), 0);

        assert_complete(&chat.numbers());
        assert_eq!(chat.count(is_msg("pilot_turn_lost")), usize::from(in_turn));
        assert_eq!(chat.count(is_own("not_sent")), 0);
        // Each of them once, and the lost one is not sent again.
        assert_eq!(setup.received(), ["Say hello", "Go on", "And again"]);
        assert_eq!(setup.jacks(&session).len(), 2);
    }
}

/// Somebody else can have the address of the Mac for a while, and say what the daemon says to a device
/// that it does not know.
#[tokio::test(flavor = "multi_thread")]
async fn client_goes_on_after_a_stranger_refused_it() {
    let mut setup = Setup::new(json!([])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut chat = setup.chat(&session);
    chat.until(1, "a connection", is_ready);

    setup.kill_daemon();
    // A fatal alert, "access denied".
    setup.door.leads_to(Behind::Bytes(&[21, 3, 3, 0, 2, 2, 49]));
    let waits = chat
        .messages()
        .iter()
        .filter(|m| is_own("waiting")(m))
        .count();
    // The next try may have begun before the stranger was there, but not the one after it.
    let wait = chat.until(waits + 2, "a wait", is_own("waiting"));
    assert_eq!(wait["why"], "offline");
    let mut projects = setup.client(&["projects"]);
    assert_eq!(projects.end(), OFFLINE, "{}", text(&projects.errors));
    setup.start_daemon();
    chat.until(2, "a connection", is_ready);
    chat.close_input();
    assert_eq!(chat.end(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn client_tells_offline_from_not_paired() {
    let mut setup = Setup::new(json!([])).await;
    let some = "00000000-0000-4000-8000-000000000001";
    // Both kinds of connection, at the same time, because an address without an answer takes a while.
    let fail = |setup: &Setup, what: (i32, &str, &str)| {
        let clients = [&["--json", "projects"][..], &["--json", "chat", some]];
        for mut client in clients.map(|args| setup.client(args)) {
            client.close_input();
            let code = client.end();
            let last = client.messages().pop().unwrap();
            let said = text(&client.errors);
            let got = (code, last["code"].as_str().unwrap());
            assert_eq!(got, (what.0, what.1), "{said}");
            assert!(said.contains(what.2), "{said}");
        }
    };
    let not_paired = (NOT_PAIRED, "not_paired", "this device isn't paired");
    let offline = (OFFLINE, "offline", "machine offline");
    let wrong_key = (WRONG_KEY, "wrong_key", "wrong key");

    fail(&setup, not_paired);
    assert!(!setup.client_dir().exists(), "only `pair` makes it");
    setup.pair();
    setup.ask(&["projects"]);
    let session = setup.start_session("login-fix");

    // Connections that end at once, and an address that gives no answer: a port that is taken, so that
    // nobody else can get it, but that nobody listens on.
    setup.door.leads_to(Behind::Nobody);
    fail(&setup, offline);
    let file = setup.client_dir().join("daemon.json");
    let paired = std::fs::read_to_string(&file).unwrap();
    let taken = TcpSocket::new_v4().unwrap();
    taken.bind("127.0.0.1:0".parse().unwrap()).unwrap();
    let port = taken.local_addr().unwrap().port();
    let mut elsewhere: Value = serde_json::from_str(&paired).unwrap();
    elsewhere["port"] = port.into();
    std::fs::write(&file, elsewhere.to_string()).unwrap();
    fail(&setup, offline);
    std::fs::write(&file, &paired).unwrap();

    // Another machine at this address. It would take any device, and gets nothing to read.
    let stranger = Arc::new(Identity::generate().unwrap());
    let host: Host = Arc::new(|path, _| panic!("the client asked a stranger for {path}"));
    setup.door.leads_to(Behind::Host(stranger, host));
    fail(&setup, wrong_key);

    setup.door.leads_to(Behind::Address(setup.daemon_addr()));
    let mut chat = setup.chat(&session);
    chat.until(1, "a connection", is_ready);
    let revoke = Window::open(setup.daemon_command("revoke", &[DEVICE]));
    let (status, said) = revoke.end();
    assert!(status.success(), "{said}");
    // It does not try again and again.
    assert_eq!(chat.end(), NOT_PAIRED);
    // The refusal comes after the client's side of the handshake, so it must not depend on luck.
    for _ in 0..10 {
        fail(&setup, not_paired);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn client_lists_projects_and_sessions_and_renames() {
    let mut setup = Setup::new(json!([])).await;
    setup.pair();
    let projects = setup.ask(&["projects"]);
    assert_eq!(projects["projects"], json!(["shop-api", "docs"]));
    assert_eq!(setup.ask(&["sessions"])["sessions"], json!([]));

    let first = setup.start_session("login-fix");
    let second = setup.ask(&["start", "docs"])["session"].take();
    let renamed = setup.ask(&["rename", &first, "Fix the tests"]);
    assert_eq!(renamed["session"]["name"], "Fix the tests");
    let sessions = setup.ask(&["sessions"])["sessions"].take();
    let found: Vec<_> = sessions.as_array().unwrap().iter().collect();
    assert_eq!(found.len(), 2);
    assert_eq!(found[0]["session"], first.as_str());
    assert_eq!(found[0]["name"], "Fix the tests");
    assert_eq!(found[1]["session"], second["session"]);

    // The same for a person.
    let said = |args: &[&str]| {
        let mut client = setup.client(args);
        assert_eq!(client.end(), 0, "{}", text(&client.errors));
        text(&client.said)
    };
    assert_eq!(said(&["projects"]), "shop-api\ndocs\n");
    let table = said(&["sessions"]);
    let lines: Vec<_> = table.lines().collect();
    assert_eq!(lines.len(), 3, "{table}");
    let words: Vec<_> = lines[1].split("  ").filter(|w| !w.is_empty()).collect();
    let words: Vec<_> = words.iter().map(|w| w.trim()).collect();
    assert_eq!(words, [&first, "Fix the tests", "shop-api", "running"]);

    // What the daemon refuses, with its own code and text.
    let refused = |args: &[&str], code: &str| {
        let mut client = setup.client(&[&["--json"], args].concat());
        assert_eq!(client.end(), FAILED);
        let last = client.messages().pop().unwrap();
        assert_eq!(
            (&last["client"], &last["code"]),
            (&json!("error"), &json!(code))
        );
        assert!(!text(&client.errors).is_empty());
    };
    refused(&["start", "shop-web"], "no_such_project");
    refused(&["rename", &first, ""], "bad_frame");
    let unknown = "00000000-0000-4000-8000-000000000001";
    refused(&["stop", unknown], "no_such_session");
    refused(&["chat", unknown], "no_such_session");
    refused(&["chat", "../daemon"], "failed");

    // The list of addresses came with the first of these commands.
    let daemon = std::fs::read(setup.client_dir().join("daemon.json")).unwrap();
    let daemon: Value = serde_json::from_slice(&daemon).unwrap();
    assert_eq!(daemon["addrs"], json!(["127.0.0.1"]));
}

/// A daemon that does what the contract says, as far as this file needs it, and forgets nothing.
#[derive(Default)]
struct StandIn {
    running: bool,
    oldest: u64,
    frames: Vec<Value>,
    /// Everything that clients sent.
    got: Vec<Value>,
    /// The ids of the prompts that ran.
    ran: Vec<Value>,
    /// So many of them have a result.
    answered: usize,
    /// Answers for the next requests to resume.
    resumes: Vec<Value>,
    /// Says nothing about the prompts that come now, only that they are in the session.
    silent: bool,
}

type Shared = Arc<Mutex<StandIn>>;

impl StandIn {
    fn add(&mut self, mut frame: Value) {
        frame["seq"] = (self.frames.len() + 1).into();
        self.frames.push(frame);
    }

    fn say(&mut self, msg: Value) {
        self.add(json!({ "type": "frame", "ts": 1, "msg": msg }));
    }

    fn answer(&mut self, message: &Value) -> Vec<Value> {
        self.got.push(message.clone());
        let newest = self.frames.len();
        if message["type"] == "say" {
            let id = &message["id"];
            if !self.running {
                let error = json!({ "type": "error", "code": "not_running", "ref": id,
                                    "message": "the session has ended" });
                return vec![error];
            }
            if !self.ran.contains(id) {
                self.ran.push(id.clone());
                let prompt = json!({ "type": "pilot_prompt", "id": id, "text": message["text"] });
                self.say(prompt);
            }
            if self.silent {
                return self.frames[newest..].to_vec();
            }
            if self.answered < self.ran.len() {
                self.answered += 1;
                self.say(json!({ "type": "result", "is_error": false }));
            }
            let mut answer = vec![json!({ "type": "accepted", "ref": id })];
            answer.extend_from_slice(&self.frames[newest..]);
            return answer;
        }
        if message["op"] == "resume_session" {
            let mut reply = self.resumes.remove(0);
            reply["id"] = message["id"].clone();
            if reply["result"] == "resumed" {
                self.running = true;
                self.say(json!({ "type": "pilot_session_started", "resumed": true }));
            }
            return vec![reply];
        }
        Vec::new()
    }

    fn sent(&self, kind: &str) -> Vec<Value> {
        let sent = self.got.iter().filter(|m| m["type"] == kind);
        sent.cloned().collect()
    }
}

fn stand_in(state: Shared) -> Host {
    Arc::new(move |path, mut ws| {
        let state = state.clone();
        Box::pin(async move {
            let mut first = true;
            while let Some(Ok(message)) = ws.next().await {
                let Message::Text(text) = message else {
                    continue;
                };
                let message: Value = serde_json::from_str(&text).unwrap();
                let answers = {
                    let mut state = state.lock().unwrap();
                    if first && path == "/control" {
                        vec![
                            json!({ "type": "ready", "proto": 1 }),
                            // Means nothing to this client, and not the end of any request.
                            json!({ "event": "later", "id": 1 }),
                        ]
                    } else if first {
                        state.got.push(message.clone());
                        let from = message["from_seq"].as_u64().unwrap_or(0);
                        let newest = state.frames.len();
                        let ready = json!({ "type": "ready", "proto": 1, "session": &path[9..],
                                            "seq": newest, "oldest_seq": state.oldest.max(1),
                                            "running": false });
                        let held = state.frames.iter().filter(|f| {
                            // One more than was asked for, so the client has to notice.
                            let seq = f["seq"].as_u64().unwrap();
                            seq >= state.oldest && seq >= from
                        });
                        [ready].into_iter().chain(held.cloned()).collect()
                    } else {
                        state.answer(&message)
                    }
                };
                first = false;
                for answer in answers {
                    if ws.send(answer.to_string().into()).await.is_err() {
                        return;
                    }
                }
            }
        })
    })
}

/// A paired client with a stand-in behind the door.
async fn with_stand_in(first: StandIn) -> (Setup, Shared) {
    let mut setup = Setup::new(json!([])).await;
    setup.pair();
    setup.kill_daemon();
    let state = Arc::new(Mutex::new(first));
    let identity = Arc::new(setup.daemon_identity());
    let host = stand_in(state.clone());
    setup.door.leads_to(Behind::Host(identity, host));
    (setup, state)
}

#[tokio::test(flavor = "multi_thread")]
async fn client_resumes_a_session_that_ended_with_the_daemon() {
    let mut first = StandIn::default();
    first.say(json!({ "type": "pilot_session_started", "resumed": false }));
    first.say(json!({ "type": "pilot_session_stopped", "requested": false }));
    let session = json!({ "session": "s-1", "name": "login-fix", "project": "shop-api",
                          "started_at": 1, "running": true, "seq": 3 });
    first.resumes = vec![
        json!({ "result": "error", "code": "busy", "message": "later" }),
        json!({ "result": "resumed", "session": session }),
        json!({ "result": "error", "code": "no_such_project", "message": "not any more" }),
        json!({ "result": "later" }),
    ];
    let (setup, state) = with_stand_in(first).await;
    let mut chat = setup.chat("s-1");
    chat.until(1, "the end", is_msg("pilot_session_stopped"));
    assert!(
        !chat.messages().iter().any(is_own("resuming")),
        "there is no prompt yet"
    );
    chat.types("Go on");
    chat.until(1, "a confirmation", |m| m["type"] == "accepted");
    chat.until(1, "the end of a turn", is_msg("result"));
    chat.until(1, "a wait", |m| m["why"] == "busy");
    {
        let state = state.lock().unwrap();
        let says = state.sent("say");
        assert_eq!(says.len(), 3, "not running, busy, and then it runs");
        assert!(says.iter().all(|say| say["id"] == state.ran[0]), "{says:?}");
        assert_eq!(state.ran.len(), 1);
        let request = state.got.iter().find(|m| m["op"] == "resume_session");
        assert_eq!(request.unwrap()["session"], "s-1");
    }
    assert_complete(&chat.numbers());

    // When it cannot be resumed, the prompt is given up and the chat goes on.
    state.lock().unwrap().running = false;
    for (prompt, code) in [
        ("Again", "no_such_project"),
        ("Once more", "unknown_result"),
    ] {
        chat.types(prompt);
        chat.until(1, "a refusal", |m| {
            m["client"] == "not_sent" && m["code"] == code
        });
    }
    assert!(chat.is_running());
    chat.close_input();
    assert_eq!(chat.end(), 0);
    assert_eq!(state.lock().unwrap().ran.len(), 1);
}

/// The end of a turn from before is not the answer.
#[tokio::test(flavor = "multi_thread")]
async fn client_waits_for_its_answer_while_the_turn_of_an_earlier_run_goes_on() {
    let turn = json!([{ "say": "one" }, { "wait": "go" }]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut chat = setup.chat(&session);
    chat.types("Say hello");
    let one = chat.until(1, "the start of the answer", is_said("one"));
    setup.until_kept(&session, "the last number", |notes| {
        notes["seen"] == one["seq"] && notes["prompts"] == json!([])
    });
    chat.kill();

    // Who only looks does not wait for that turn.
    let mut look = setup.chat(&session);
    look.close_input();
    assert_eq!(look.end(), 0);

    let mut chat = setup.chat(&session);
    chat.types("And again");
    chat.close_input();
    chat.until(1, "a confirmation", |m| m["type"] == "accepted");
    chat.until(1, "the prompt", is_msg("pilot_prompt"));
    setup.let_go("go");
    assert_eq!(chat.end(), 0);
    assert_eq!(chat.count(is_said("You said: And again")), 1);
    assert_eq!(chat.count(is_msg("result")), 2);
}

/// The confirmation comes before the answer here, and the input has ended before both.
#[tokio::test(flavor = "multi_thread")]
async fn client_waits_for_the_answer_to_a_prompt_from_an_earlier_run() {
    let running = StandIn {
        running: true,
        ..StandIn::default()
    };
    let (setup, state) = with_stand_in(running).await;
    let host = setup.door.behind();
    let results = |chat: &Client| chat.count(is_msg("result"));
    let follow = || {
        let mut chat = setup.chat("s-1");
        chat.close_input();
        assert_eq!(chat.end(), 0);
        chat
    };

    // The daemon has never heard of it.
    setup.door.leads_to(Behind::Nobody);
    let mut chat = setup.chat("s-1");
    chat.types("While offline");
    setup.until_kept("s-1", "the prompt", |notes| {
        notes["prompts"][0]["id"].is_string()
    });
    chat.kill();
    setup.door.leads_to(host);
    let chat = follow();
    assert_eq!((chat.numbers(), results(&chat)), (vec![1, 2], 1));

    // It has it and has not said so, and the prompt was shown. The answer comes in the next run, or was
    // shown too, and then there is nothing to wait for.
    for answered in [false, true] {
        let seen = state.lock().unwrap().frames.len() + 1 + usize::from(answered);
        state.lock().unwrap().silent = true;
        let mut chat = setup.chat("s-1");
        chat.types("Without a word");
        chat.until(1, "the prompt", is_msg("pilot_prompt"));
        if answered {
            // To this one, everything that happened meanwhile comes with a new connection.
            chat.kill();
            let mut state = state.lock().unwrap();
            state.answered += 1;
            state.say(json!({ "type": "result", "is_error": false }));
            drop(state);
            chat = setup.chat("s-1");
            chat.until(1, "the end of a turn", is_msg("result"));
        }
        setup.until_kept("s-1", "the last number", |notes| notes["seen"] == seen);
        chat.kill();
        state.lock().unwrap().silent = false;
        assert_eq!(results(&follow()), usize::from(!answered));
    }
    assert_eq!(state.lock().unwrap().ran.len(), 3);
    assert_eq!(setup.notes("s-1")["prompts"], json!([]));
}

#[tokio::test(flavor = "multi_thread")]
async fn client_counts_unknown_messages_and_shows_a_gap() {
    let mut first = StandIn::default();
    let system = json!({ "type": "system", "subtype": "init" });
    first.say(system.clone());
    first.add(json!({ "type": "later", "x": 1 }));
    first.say(json!({ "type": "pilot_later" }));
    // A known type with a wrong field.
    first.add(json!({ "type": "permission_resolved", "request_id": "r", "decision": "maybe" }));
    first.add(json!({ "type": "later" }));
    let (setup, state) = with_stand_in(first).await;
    let follow = || {
        let mut chat = setup.chat("s-1");
        chat.close_input();
        assert_eq!(chat.end(), 0);
        chat
    };
    let chat = follow();
    assert_eq!(chat.numbers(), [1, 3, 4]);
    let unreadable = chat.until(1, "a notice", is_own("unreadable"));
    assert_eq!(unreadable["seq"], 4);

    // The unknown one at the end counts too, and the repeated one is not shown again.
    state.lock().unwrap().say(system.clone());
    assert_eq!(follow().numbers(), [6]);

    let mut now = state.lock().unwrap();
    (0..4).for_each(|_| now.say(system.clone()));
    now.oldest = 9;
    drop(now);
    let chat = follow();
    let gap = json!({ "client": "gap", "from": 7, "to": 8 });
    let shown: Vec<_> = chat
        .messages()
        .into_iter()
        .filter(|m| !is_ready(m))
        .collect();
    assert_eq!(shown[0], gap, "before the messages after it");
    assert_eq!(chat.numbers(), [9, 10]);

    // The daemon has fewer than were shown. It goes on with its own numbers.
    state.lock().unwrap().frames.truncate(9);
    let chat = follow();
    let gap = json!({ "client": "gap", "from": 10, "to": 10 });
    assert!(chat.messages().contains(&gap), "{:?}", chat.messages());
    state.lock().unwrap().say(system);
    assert_eq!(follow().numbers(), [10]);

    let state = state.lock().unwrap();
    let asked: Vec<_> = state
        .sent("hello")
        .iter()
        .map(|m| m["from_seq"].clone())
        .collect();
    assert_eq!(json!(asked), json!([null, 5, 6, 10, 9]));
}

#[test]
fn client_build_leaves_the_program_of_the_daemon_alone() {
    let about = || {
        let meta = std::fs::metadata(DAEMON).unwrap();
        // The last one also changes with a new link or a new name.
        let changed = (meta.ctime(), meta.ctime_nsec());
        (meta.ino(), meta.modified().unwrap(), changed)
    };
    let before = about();
    let program = build_client();
    assert_eq!(about(), before);
    // And it stays where it is, because others may be starting it.
    let inode = |path: &std::path::Path| std::fs::metadata(path).unwrap().ino();
    let first = inode(&program);
    assert_eq!(inode(&build_client()), first);
    assert_eq!(about(), before);
}
