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

/// What Jack got as answers, as it came.
fn answers(setup: &Setup) -> Vec<Value> {
    let text = std::fs::read_to_string(setup.root.join("bin/answers")).unwrap_or_default();
    let answers = text.lines().map(|line| serde_json::from_str(line).unwrap());
    answers.collect()
}

/// What became of what Jack wanted to do, in its order.
fn outputs(setup: &Setup, session: &str) -> Vec<String> {
    let log = setup.log(session).into_iter();
    let results = log.filter(is_msg("tool_result"));
    let outputs = results.map(|m| m["msg"]["output"].as_str().unwrap().to_string());
    outputs.collect()
}

/// Waits until Jack has asked so many times, and returns the id of the last request.
fn request(setup: &Setup, session: &str, number: usize) -> String {
    eventually(&format!("request {number}"), || {
        let mut log = setup.log(session).into_iter().filter(phone::is_request);
        let request = log.nth(number - 1)?;
        Some(request["request_id"].as_str().unwrap().to_string())
    })
}

fn is_resolved(m: &Value) -> bool {
    m["type"].as_str().is_some_and(|t| t.ends_with("_resolved"))
}

const MAY: &str = "May Jack use Bash for this? Type y or n, then Enter.";

/// Types a line once the client has asked so many times.
fn replies(chat: &mut Client, asked: usize, line: &str) -> Value {
    let asking = chat.until(asked, "a question to the person", is_own("asking"));
    chat.types(line);
    asking
}

#[tokio::test(flavor = "multi_thread")]
async fn client_approves_denies_answers_declines_and_interrupts() {
    let colors = json!([
        ["Which one?", false, ["Red", "Green"]],
        ["Which ones?", true, ["One", "Two", "Three"]]
    ]);
    let turn = json!([
        { "ask": "touch new.txt" }, { "ask": "touch denied.txt" }, { "questions": colors },
        { "question": "Go on?" }, { "ask": "touch late.txt" }, { "say": "never" },
    ]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut chat = setup.chat(&session);
    chat.types("Go on");
    let first = replies(&mut chat, 1, "y");
    assert_eq!(first["request_id"], request(&setup, &session, 1).as_str());
    replies(&mut chat, 2, "n");
    // One line for each question, and only what the question allows.
    replies(&mut chat, 3, "1,2");
    let again = chat.until(1, "the question again", is_own("asking_again"));
    assert_eq!(again["question"], 1);
    chat.types("2");
    assert_eq!(replies(&mut chat, 4, "3,1")["question"], 2);
    replies(&mut chat, 5, "d");
    chat.until(6, "a question to the person", is_own("asking"));
    chat.interrupt();
    let ended = chat.until(1, "the end of the turn", is_msg("result"));
    assert_eq!(ended["msg"]["stop_reason"], "interrupted");

    let results = [
        "allowed".to_string(),
        format!("denied by device {DEVICE}"),
        "answered: Green; Three, One".into(),
        "The user declined to answer the questions.".into(),
        "the permission prompt went unanswered".into(),
    ];
    assert_eq!(outputs(&setup, &session), results);
    let ends: Vec<_> = chat.messages().into_iter().filter(is_resolved).collect();
    let by: Vec<_> = ends.iter().map(|end| end["by"].as_str().unwrap()).collect();
    assert_eq!(by, [DEVICE, DEVICE, DEVICE, DEVICE, "@daemon"]);
    assert_eq!(answers(&setup).len(), 4);

    // From here on, a line is a prompt again.
    chat.types("And again");
    chat.until(1, "an answer", is_said("You said: And again"));
    chat.close_input();
    assert_eq!(chat.end(), 0);
    assert_eq!(setup.received(), ["Go on", "And again"]);
    assert_eq!(chat.count(is_said("never")), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn client_a_request_answered_elsewhere_goes_within_a_second() {
    const ROUNDS: usize = 3;
    let ask = json!({ "ask": "touch new.txt" });
    let mut turn = vec![ask.clone(); ROUNDS];
    turn.extend([json!({ "slow": "go" }), ask, json!({ "wait": "end" })]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let other = setup.root.join("other");
    setup.pair_as(&other, "My Android");
    let session = setup.start_session("login-fix");
    let mut here = setup.chat(&session);
    let there = ["--json", "chat", &session];
    let mut there = Client::start(setup.client_command_in(&other, &there));

    here.types("Go on");
    let mut fastest = PATIENCE;
    for round in 1..=ROUNDS {
        there.until(round, "a question to the person", is_own("asking"));
        here.until(round, "a question to the person", is_own("asking"));
        let start = std::time::Instant::now();
        here.types("y");
        let end = there.until(round, "the end of a request", is_resolved);
        fastest = fastest.min(start.elapsed());
        assert_eq!(
            (&end["by"], &end["decision"]),
            (&json!(DEVICE), &json!("allow"))
        );
    }
    // Of several, because the machine can be busy with something else for a moment.
    assert!(fastest < std::time::Duration::from_secs(1), "{fastest:?}");

    // Both say something, and the answer from here is at Jack already.
    replies(&mut here, ROUNDS + 1, "n");
    eventually("the answer at Jack", || {
        (answers(&setup).len() > ROUNDS).then_some(())
    });
    // The first line could still be for the round before.
    replies(&mut there, ROUNDS + 1, "y");
    there.until(1, "that it was not used", is_own("not_used"));
    replies(&mut there, ROUNDS + 2, "y");
    there.until(1, "that it answers", is_own("answering"));
    setup.let_go("go");
    let late = there.until(1, "that it was too late", is_own("already_answered"));
    // Who it was can come a moment later.
    let how = format!("denied by {DEVICE}");
    assert!(late["how"].is_null() || late["how"] == how, "{late}");
    let end = there.until(ROUNDS + 1, "the end of a request", is_resolved);
    assert_eq!(
        (&end["by"], &end["decision"]),
        (&json!(DEVICE), &json!("deny"))
    );
    let log = setup.log(&session);
    assert_eq!(log.iter().filter(|m| is_resolved(m)).count(), ROUNDS + 1);
    assert_eq!(answers(&setup).len(), ROUNDS + 1);

    // The prompt is gone: what comes now is for Jack.
    there.types("Fix the login");
    there.until(1, "a confirmation", |m| m["type"] == "accepted");
    setup.let_go("end");
    setup.until_received(2);
    assert_eq!(setup.received(), ["Go on", "Fix the login"]);
    assert_eq!(there.count(is_own("asking_again")), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn client_a_late_yes_never_becomes_a_prompt() {
    let ask = json!({ "ask": "touch new.txt" });
    let two = json!({ "questions": [["Which one?", false, ["Red", "Green"]],
                                    ["Which ones?", true, ["One", "Two"]]] });
    let (deny, decline) = (&["deny"][..], &["answer", "--decline"][..]);
    // An empty line first says nothing. A prompt does: whoever types one knows that nothing is asked.
    let cases = [
        (&ask, deny, "", "y", true),
        (&ask, deny, "", "y", false),
        // For the second question.
        (&two, decline, "", "2,1", true),
        (&ask, deny, "And then", "y", true),
    ];
    for (asks, command, before, line, enter) in cases {
        let turn = json!([asks, { "wait": "go" }]);
        let mut setup = Setup::new(json!([turn])).await;
        setup.pair();
        let session = setup.start_session("login-fix");
        let mut chat = setup.chat(&session);
        chat.types("Go on");
        chat.until(1, "a question to the person", is_own("asking"));
        let id = request(&setup, &session, 1);
        let mut other = setup.client(&[&command[..1], &[&session, &id], &command[1..]].concat());
        assert_eq!(other.end(), 0);
        chat.until(1, "the end of a request", is_resolved);
        chat.types(before);
        if !before.is_empty() {
            chat.types(line);
            chat.close_input();
            setup.let_go("go");
            assert_eq!(chat.end(), 0);
            assert_eq!(setup.received(), ["Go on", before, line]);
            continue;
        }
        // Somebody who has not read that yet.
        if enter {
            chat.types(line);
        } else {
            chat.types_only(line);
            chat.close_input();
        }
        let unused = chat.until(1, "that it was not used", is_own("not_used"));
        assert_eq!(unused["code"], "not_pending");
        assert_eq!(unused["request_id"], id.as_str());
        // Only this line. After it, the same is meant as a prompt.
        if enter {
            chat.types(line);
            chat.close_input();
        }
        setup.let_go("go");
        assert_eq!(chat.end(), 0);
        let received = &["Go on", line][..if enter { 2 } else { 1 }];
        assert_eq!(setup.received(), received);
    }
}

/// Another device answers the first request, and Jack asks the next one at once. The person's line was for the first.
#[tokio::test(flavor = "multi_thread")]
async fn client_a_late_answer_never_answers_the_next_request() {
    let ask = || json!({ "ask": "touch new.txt" });
    let one = || json!({ "question": "Go on?" });
    let two = || {
        json!({ "questions": [["Which one?", false, ["Red", "Green"]],
                                       ["Which ones?", true, ["One", "Two"]]] })
    };
    let several = || json!({ "questions": [["And now?", true, ["One", "Two"]]] });
    let (allowed, answered) = ("allowed", "answered: Yes");
    let cases = [
        (ask(), ask(), "y", allowed, false),
        (ask(), ask(), "y", allowed, true),
        (ask(), one(), "1", answered, false),
        (one(), ask(), "y", allowed, false),
        (one(), one(), "1", answered, true),
        // For the second question of the first request.
        (two(), several(), "2,1", "answered: Two, One", false),
    ];
    for (number, (first, second, line, output, offline)) in cases.into_iter().enumerate() {
        let mut setup = Setup::new(json!([[first, second]])).await;
        setup.pair();
        let session = setup.start_session("login-fix");
        let mut chat = setup.chat(&session);
        chat.types("Go on");
        chat.until(1, "a question to the person", is_own("asking"));
        let mut phone = phone::Phone::follow(&setup, &session).await;
        let way = setup.door.behind();
        if offline {
            setup.door.cut_after(0);
            chat.until(1, "a wait", is_own("waiting"));
        }
        let request = phone.request(1).await;
        let closed = if request["type"] == "permission_request" {
            phone.decides(&request, "deny").await
        } else {
            phone.chooses(&request, None).await
        };
        assert_eq!(closed, phone::accepted());
        let next = phone.request(2).await;
        setup.door.leads_to(way);

        let asking = chat.until(2, "the next question", is_own("asking"));
        assert_eq!(asking["request_id"], next["request_id"], "number {number}");
        if number == 3 {
            // No answer to anything, so the late one may still come.
            chat.types("what?");
            chat.until(1, "the question again", is_own("asking_again"));
        }
        chat.types(line);
        let unused = chat.until(1, "that it was not used", is_own("not_used"));
        assert_eq!(unused["request_id"], request["request_id"]);
        // The person is asked again, and now it counts.
        let again = chat.until(3, "the question again", is_own("asking"));
        assert_eq!(again["request_id"], next["request_id"]);
        assert_eq!(answers(&setup).len(), 1, "number {number}");
        chat.types(line);
        chat.until(1, "the end of the turn", is_msg("result"));
        assert_eq!(answers(&setup).len(), 2);
        assert_eq!(outputs(&setup, &session)[1], output, "number {number}");
        assert_eq!(setup.received(), ["Go on"]);
    }
}

/// Three requests are open at once. Somebody else closes the first, and then the last, which the person was not asked
/// yet. The end of that one doesn't make a late line for the first an answer to the second.
#[tokio::test(flavor = "multi_thread")]
async fn client_the_end_of_a_queued_request_keeps_the_protection() {
    let line = |id: &str, seq: u64| {
        let request = json!({
            "type": "permission_request", "request_id": id, "tool": "Bash",
            "input": { "command": format!("echo {id}") }, "reason": "It has to ask.",
            "timeout_ms": 120000, "seq": seq, "ts": 1,
        });
        json!({ "line": request.to_string() })
    };
    let turn =
        json!([line("p8", 1000), line("p9", 1001), { "ask": "touch third.txt" }, { "wait": "go" }]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut chat = setup.chat(&session);
    chat.types("Go on");
    chat.until(1, "a question to the person", is_own("asking"));
    let ids = [1, 2, 3].map(|n| request(&setup, &session, n));
    // The stand-in for Jack knows only the last one, so the daemon says of the first that it is over already.
    for (id, code) in [(&ids[0], 6), (&ids[2], 0)] {
        assert_eq!(setup.client(&["deny", &session, id]).end(), code);
    }
    chat.until(2, "the end of both", is_resolved);
    let asking = chat.until(2, "the next question", is_own("asking"));
    assert_eq!(asking["request_id"], ids[1].as_str());
    let before = answers(&setup).len();
    chat.types("y");
    let unused = chat.until(1, "that it was not used", is_own("not_used"));
    assert_eq!(unused["request_id"], ids[0].as_str());
    assert_eq!(answers(&setup).len(), before);
    assert!(answers(&setup).iter().all(|a| a["decision"] == "deny"));
    // The person is asked again, and now it counts.
    let again = chat.until(3, "the question again", is_own("asking"));
    assert_eq!(again["request_id"], ids[1].as_str());
    chat.types("y");
    let answering = chat.until(1, "that it answers", is_own("answering"));
    assert_eq!(answering["request_id"], ids[1].as_str());
    chat.until(3, "the end of the second", is_resolved);
    let last = answers(&setup).pop().unwrap();
    assert_eq!([&last["request_id"], &last["decision"]], ["p9", "allow"]);
    setup.let_go("go");
}

#[tokio::test(flavor = "multi_thread")]
async fn client_shows_a_command_in_full_and_safely() {
    let long = "x".repeat(5000);
    let command =
        format!("echo one\u{1b}[2J\u{202e}\r\nrm -r shop-api # {long}\n[end of the request]\n");
    let input =
        json!({ "a_new\nfield": { "deep": ["\u{1b}[31m"] }, "command": command, "timeout": 5 });
    let turn = json!([{ "tool": ["Bash", input] }, { "question": "One\u{1b}[2J\ntwo?" }]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut chat = setup.client(&["chat", &session]);
    chat.types("Go on");
    until(&chat.errors, MAY);
    let id = request(&setup, &session, 1);
    let length = command.chars().count();
    let reason = "Permission to use Bash requires confirmation (JACK_PERM_ASK).";
    let whole = format!(
        "[Jack asks if it may use Bash. Request {id}]\n\
         \x20 input.command (lines: 4, characters: {length})\n\
         \x20   1| echo one\\u001b[2J\\u202e\\u000d\n\
         \x20   2| rm -r shop-api # {long}\n\
         \x20   3| [end of the request]\n\
         \x20   4| \n\
         \x20 input.a_new\\u000afield (lines: 1, characters: 23)\n\
         \x20   1| {{\"deep\":[\"\\u001b[31m\"]}}\n\
         \x20 input.timeout (lines: 1, characters: 1)\n\
         \x20   1| 5\n\
         \x20 reason (lines: 1, characters: {})\n\
         \x20   1| {reason}\n\
         [end of the request]\n",
        reason.len()
    );
    let said = text(&chat.said);
    let shown = said.find("[Jack asks").map(|at| &said[at..]);
    assert_eq!(shown, Some(whole.as_str()));

    // The command that answers shows the same.
    let mut deny = setup.client(&["deny", &session, &id]);
    assert_eq!(deny.end(), 0);
    assert_eq!(text(&deny.said), format!("{whole}Denied.\n"));

    until(&chat.errors, "Your answer to question 1?");
    until(&chat.said, "  question 1: Choice (lines: 2, characters: 12)\n    1| One\\u001b[2J\n    2| two?\n   1) Yes\n      | Do it\n");
    // The first line could still be for the command, so the question comes again, whole.
    chat.types("1");
    let question = "  question 1: Choice (lines: 2, characters: 12)\n";
    eventually("the whole question again", || {
        (text(&chat.said).matches(question).count() == 2).then_some(())
    });
    chat.types("1");
    until(&chat.said, "[the turn is over]");
    let said = text(&chat.said) + &text(&chat.errors) + &text(&deny.said);
    assert!(!said.contains(['\u{1b}', '\u{202e}', '\r']), "{said}");
}

/// After a message of somebody else, and after a lost connection.
#[tokio::test(flavor = "multi_thread")]
async fn client_shows_the_whole_request_again_before_its_answer() {
    let turn = json!([{ "ask": "touch new.txt" }]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    // In a terminal, where both outputs are in their order.
    let mut window = Window::open(setup.client_command(&["chat", &session]));
    window.types("Go on\n");
    until(&window.said, MAY);
    let id = request(&setup, &session, 1);
    let whole = format!(
        "Request {id}]\n  input.command (lines: 1, characters: 13)\n    1| touch new.txt\n"
    );
    let shown = |window: &Window, count: usize| {
        eventually("the whole request and its question", || {
            let said = text(&window.said);
            let is_last = said.trim_end().ends_with(MAY);
            (said.matches(&whole).count() == count && is_last).then_some(())
        });
    };
    shown(&window, 1);
    let mut phone = phone::Phone::follow(&setup, &session).await;
    phone.says("Fix the login").await;
    until(&window.said, "] Fix the login\n");
    shown(&window, 2);

    let way = setup.door.behind();
    setup.door.cut_after(0);
    until(&window.said, "Trying again in");
    window.types("y\n");
    until(
        &window.said,
        "there is no connection, so this answered nothing",
    );
    setup.door.leads_to(way);
    shown(&window, 3);
    assert_eq!(answers(&setup), [json!(null); 0]);
    window.types("n\n");
    until(&window.said, &format!("[denied by {DEVICE}]"));
    assert_eq!(answers(&setup).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn client_takes_no_default_and_no_early_text_as_an_answer() {
    let turn = |wait: &str| json!([{ "say": "one" }, { "wait": wait }, { "ask": "touch new.txt" }]);
    let quiet = json!([{ "say": "two" }]);
    let script = json!([turn("first"), turn("second"), quiet, turn("third")]);
    let mut setup = Setup::new(script).await;
    setup.pair();
    let session = setup.start_session("login-fix");

    // In a terminal: a letter without Enter, and Enter once the question is there.
    let mut window = Window::open(setup.client_command(&["chat", &session]));
    window.types("Go on\n");
    until(&window.said, "\none\n");
    window.types("y");
    until(&window.said, "\none\ny");
    setup.let_go("first");
    until(&window.said, MAY);
    let asked = |window: &Window, count: usize| {
        eventually("the question again", || {
            (text(&window.said).matches(MAY).count() >= count).then_some(())
        });
    };
    let wrong = ["", "yes", "Y", " y", "\u{443}", "Allow it"];
    for (number, line) in (2..).zip(wrong) {
        window.types(&format!("{line}\n"));
        asked(&window, number);
    }
    assert_eq!(answers(&setup), [json!(null); 0]);
    window.types("n\n");
    until(&window.said, "[the turn is over]");
    assert_eq!(answers(&setup).len(), 1);
    assert_eq!(setup.received(), ["Go on"]);
    drop(window);

    // In a pipe nothing can be taken back, so the letter stays what it was: the start of a prompt.
    let mut chat = setup.chat(&session);
    chat.types("Once more");
    chat.until(1, "the start of the answer", is_said("one"));
    chat.types_only("y");
    setup.let_go("second");
    chat.until(1, "a question to the person", is_own("asking"));
    chat.types("");
    setup.until_received(3);
    assert_eq!(setup.received()[2], "y");
    assert_eq!(answers(&setup).len(), 1);
    replies(&mut chat, 1, "y");
    chat.until(1, "the answer to the letter", is_said("two"));
    chat.until(2, "the end of a turn", is_msg("result"));
    assert_eq!(answers(&setup).len(), 2);

    // The end of the input is no Enter, and no answer. The client still waits for the turn.
    chat.types("The last one");
    chat.until(2, "the start of the answer", is_said("one"));
    setup.let_go("third");
    chat.until(2, "a question to the person", is_own("asking"));
    chat.types_only("y");
    chat.close_input();
    let unused = chat.until(1, "that it was not used", is_own("not_used"));
    assert_eq!(unused["code"], "unfinished");
    assert!(chat.is_running());
    assert_eq!(answers(&setup).len(), 2);
    let mut deny = setup.client(&["deny", &session, &request(&setup, &session, 3)]);
    assert_eq!(deny.end(), 0);
    assert_eq!(chat.end(), 0);
}

/// More than the client keeps and reads ahead, so that the last lines are still in the pipe when the request
/// comes.
#[tokio::test(flavor = "multi_thread")]
async fn client_takes_nothing_as_an_answer_that_it_reads_too_late() {
    const LONG: usize = 45;
    const SHORT: usize = 10;
    let turn = json!([{ "say": "one" }, { "wait": "go" }, { "ask": "touch new.txt" }]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut chat = setup.chat(&session);
    chat.types("Go on");
    chat.until(1, "the start of the answer", is_said("one"));
    let way = setup.door.behind();
    let long = "x".repeat(999);
    setup.door.hold();
    for number in 0..LONG + SHORT {
        chat.types(if number < LONG { &long } else { "y" });
    }
    setup.let_go("go");
    request(&setup, &session, 1);
    setup.door.cut_after(0);
    setup.door.leads_to(way);
    chat.until(1, "a question to the person", is_own("asking"));
    setup.until_received(1 + LONG + SHORT);
    assert!(setup.received().ends_with(&vec!["y".to_string(); SHORT]));
    assert_eq!(answers(&setup), [json!(null); 0]);
    replies(&mut chat, 1, "n");
    chat.until(1, "the end of a request", is_resolved);
}

#[tokio::test(flavor = "multi_thread")]
async fn client_ctrl_c_interrupts_once_and_leaves_at_the_second() {
    const CTRL_C: &str = "\x03";
    let turn = json!([{ "say": "one" }, { "wait": "go" }, { "say": "two" }]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut window = Window::open(setup.client_command(&["chat", &session]));
    window.types("Go on\n");
    until(&window.said, "\none\n");
    window.types(CTRL_C);
    let interrupts = || std::fs::read_to_string(setup.root.join("bin/interrupts"));
    eventually("the interrupt at Jack", || {
        interrupts().ok().filter(|i| i.ends_with('\n'))
    });
    setup.let_go("go");
    until(&window.said, "[the turn was interrupted]");
    // It is still there.
    window.types("And again\n");
    until(&window.said, "You said: And again");
    until(&window.said, "[the turn is over]");
    assert!(!text(&window.said).contains("\ntwo\n"));

    // No turn runs now, so the first one does nothing. A slow machine may need more than two.
    let stops = |window: &Window| text(&window.said).matches("Ctrl-C again leaves").count();
    while window.is_running() {
        let before = stops(&window);
        assert!(before < 20, "it does not leave");
        window.types(CTRL_C);
        eventually("an answer to Ctrl-C", || {
            (stops(&window) > before || !window.is_running()).then_some(())
        });
    }
    assert!(stops(&window) > 1);
    let (status, said) = window.end();
    assert_eq!(status.code(), Some(0), "{said}");
    assert_eq!(interrupts().unwrap().lines().count(), 1);
    assert_eq!(setup.received(), ["Go on", "And again"]);
}

/// As with every Jack that does not know `--bridge-fd`.
#[tokio::test(flavor = "multi_thread")]
async fn client_says_once_that_approvals_are_not_available() {
    let turn = json!([{ "ask": "touch new.txt" }, { "say": "one" }, { "wait": "go" }]);
    let mut setup = Setup::new(json!({ "bridge": false, "first": [turn] })).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut chat = setup.client(&["chat", &session]);
    chat.types("Go on");
    until(&chat.said, "\none\n");
    chat.interrupt();
    until(&chat.errors, "[nothing was interrupted: ");
    setup.let_go("go");
    chat.close_input();
    assert_eq!(chat.end(), 0);
    let said = text(&chat.said);
    let not = "[the session started; approvals and interrupts are not available]";
    assert_eq!(said.matches("not available").count(), 1, "{said}");
    assert!(said.starts_with(not), "{said}");
    assert!(said.contains("[the turn is over]"), "{said}");
    assert!(!text(&chat.errors).contains(MAY));
    let denied = "the permission prompt has no viewer attached; denied";
    assert_eq!(outputs(&setup, &session), [denied]);
}

#[tokio::test(flavor = "multi_thread")]
async fn client_commands_approve_deny_answer_and_interrupt() {
    const ALREADY: i32 = 6;
    let colors = json!([
        ["Which one?", false, ["Red", "Green"]],
        ["Which ones?", true, ["One", "Two", "Three"]]
    ]);
    let turn = json!([
        { "ask": "touch new.txt" }, { "ask": "touch denied.txt" }, { "questions": colors },
        { "question": "Go on?" }, { "wait": "go" }, { "say": "never" },
    ]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut chat = setup.chat(&session);
    chat.types("Go on");
    let run = |args: &[&str]| {
        let mut client = setup.client(&[&["--json"], args].concat());
        (client.end(), client.messages(), text(&client.errors))
    };
    // It prints the request and what the daemon says to the answer.
    let good = |args: &[&str], id: &str| {
        let (code, said, errors) = run(args);
        assert_eq!(code, 0, "{errors}");
        assert_eq!(said.len(), 2, "{said:?}");
        assert_eq!(said[0]["request_id"], id);
        assert_eq!(said[1]["type"], "accepted");
        said[0].clone()
    };
    let bad = |args: &[&str], exit: i32, what: &str| {
        let (code, _, errors) = run(args);
        assert_eq!(code, exit, "{args:?}: {errors}");
        assert!(errors.contains(what), "{args:?}: {errors}");
    };

    // As the chat has it: a request is in the file a moment before anybody can answer it.
    let request = |number: usize| {
        let is_one = |m: &Value| m["type"].as_str().is_some_and(|t| t.ends_with("_request"));
        let request = chat.until(number, "a request", is_one);
        request["request_id"].as_str().unwrap().to_string()
    };
    let first = request(1);
    bad(&["approve", &session], 2, "required");
    bad(&["approve", &session, "all"], FAILED, "no open request");
    bad(&["answer", &session, &first, "1"], FAILED, "no question");
    bad(
        &["answer", &session, &first, "--decline"],
        FAILED,
        "Nothing was sent",
    );
    assert_eq!(answers(&setup), [json!(null); 0]);
    let shown = good(&["approve", &session, &first], &first);
    assert_eq!(shown["input"]["command"], "touch new.txt");
    let told = format!("already answered: allowed by {DEVICE}");
    bad(&["deny", &session, &first], ALREADY, &told);

    let second = request(2);
    good(&["deny", &session, &second], &second);
    let third = request(3);
    for wrong in [
        &["1"][..],
        &["1", "4"],
        &["1,2", "1"],
        &["Red", "1"],
        &["1", "1", "1"],
    ] {
        let args = [&["answer", &session, &third], wrong].concat();
        bad(&args, FAILED, "give ");
    }
    bad(&["approve", &session, &third], FAILED, "Nothing was sent");
    good(&["answer", &session, &third, "2", "3,1"], &third);
    let fourth = request(4);
    good(&["answer", &session, &fourth, "--decline"], &fourth);
    let results = [
        "allowed".to_string(),
        format!("denied by device {DEVICE}"),
        "answered: Green; Three, One".into(),
        "The user declined to answer the questions.".into(),
    ];
    setup.until_logged(&session, 4, "a result", is_msg("tool_result"));
    assert_eq!(outputs(&setup, &session), results);

    let mut stop = setup.client(&["--json", "interrupt", &session]);
    setup.until_stops_are_done(1);
    // It waits for the end of the turn.
    assert!(stop.is_running());
    setup.let_go("go");
    assert_eq!(stop.end(), 0, "{}", text(&stop.errors));
    assert_eq!(stop.messages()[0]["type"], "accepted");
    let ended = chat.until(1, "the end of the turn", is_msg("result"));
    assert_eq!(ended["msg"]["stop_reason"], "interrupted");
    // Without a turn there is nothing to stop.
    assert_eq!(setup.ask(&["interrupt", &session])["type"], "accepted");
    assert_eq!(setup.ask(&["stop", &session])["result"], "stopped");
    bad(&["interrupt", &session], FAILED, "error: ");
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

#[tokio::test(flavor = "multi_thread")]
async fn client_listen_names_a_new_device() {
    let mut setup = Setup::new(json!([])).await;
    setup.pair();
    let open = setup.pairing();
    let listening = setup.client(&["listen"]);
    until(&listening.errors, "Waiting for");
    let dir = setup.root.join("tablet");
    setup.pair_with(open, &dir, "Tab\u{202e}let");

    let key = Identity::load_or_create(&dir).unwrap().fingerprint;
    let list = std::fs::read(setup.root.join("state/devices.json")).unwrap();
    let list: Value = serde_json::from_slice(&list).unwrap();
    let mut devices = list["devices"].as_array().unwrap().iter();
    let device = devices.find(|d| d["fingerprint"] == key.to_string());
    let paired_at = device.unwrap()["paired_at"].as_u64().unwrap();
    // The time as this machine shows it.
    let mut date = std::process::Command::new("/bin/date");
    date.args(["-r", &(paired_at / 1000).to_string(), "+%Y-%m-%d %H:%M"]);
    let date = String::from_utf8(date.output().unwrap().stdout).unwrap();
    let line = format!(
        "Another device was paired with the Mac: \"Tab\\u202elet\", key {}, on {}. If you don't know it, \
         look on the Mac with `jack-pilot devices` and remove it with `jack-pilot revoke`.\n",
        key.short(),
        date.trim()
    );
    until(&listening.said, &line);

    // One that starts later says it too. A program gets the message as it came.
    let later = setup.client(&["listen"]);
    until(&later.said, &line);
    let program = setup.client(&["--json", "listen"]);
    let event = program.until(1, "a new device", |m| m["event"] == "device_paired");
    let expected = json!({
        "event": "device_paired",
        "fingerprint": key.to_string(),
        "name": "Tab\u{202e}let",
        "ts": paired_at,
    });
    assert_eq!(event, expected);
    // Every other command prints only its own answer.
    assert_eq!(setup.ask(&["sessions"])["result"], "sessions");
}

#[tokio::test(flavor = "multi_thread")]
async fn client_says_that_jack_does_not_stop_its_own_turn() {
    const WHY: &str = "Jack did not take this stop. This turn goes on, and Jack may ask again. If it had only just \
                       begun, another stop may work. The open request was denied. Stopping the session \
                       ends the turn, but commands that still run may go on. The README of Jack Pilot has the steps \
                       to end a command that goes on: \"End a command that still runs\".";
    let own = json!([{ "ask": "touch a.txt" }, { "ask": "touch b.txt" }, { "wait": "go" }]);
    let mut setup = Setup::new(json!([[{ "say": "one" }, { "own": own }]])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut chat = setup.client(&["chat", &session]);
    chat.types("Go on");
    until(&chat.said, "[Jack goes on by itself]");
    until(&chat.said, "touch a.txt");
    until(&chat.errors, "May Jack use Bash for this?");
    chat.interrupt();
    until(&chat.errors, &format!("\n[{WHY}]\n"));
    until(&chat.said, &format!("denied by {DEVICE}"));

    // The same from a command of its own, which fails.
    until(&chat.said, "touch b.txt");
    let mut command = setup.client(&["interrupt", &session]);
    assert_eq!(command.end(), FAILED);
    assert_eq!(text(&command.said), "");
    assert_eq!(text(&command.errors), format!("error: {WHY}\n"));

    // The chat waits for the end of this turn, and has not called it over or interrupted before.
    chat.close_input();
    assert_eq!(text(&chat.said).matches("[the turn is over]").count(), 1);
    setup.let_go("go");
    assert_eq!(chat.end(), 0);
    let said = text(&chat.said) + &text(&chat.errors);
    assert_eq!(said.matches("[the turn is over]").count(), 2, "{said}");
    assert!(!said.contains("interrupted"), "{said}");
}
