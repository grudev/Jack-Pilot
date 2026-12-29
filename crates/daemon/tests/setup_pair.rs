//! The last step of `jack-pilot setup`: it pairs a device and sends it a test message and a test notification.
//! With the real daemon and the real terminal client, and also with devices that do less than they should.

mod common;

use std::cell::RefCell;
use std::future::Future;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use anyhow::Result;
use common::service::*;
use common::*;
use futures_util::{SinkExt, StreamExt};
use jack_pilot::setup::{self, Change, Found, PairDevice, Place, Plan, Step, Thing};
use jack_pilot_proto::tls::client_config;
use jack_pilot_proto::{Fingerprint, Identity};
use rustls::pki_types::ServerName;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{client_async, WebSocketStream};

const DO_IT: (&str, &str) = ("Do this now?", "y");
const AGAIN: &str = "Try again?";
/// For something that never happens, however long somebody waits.
const NEVER: Duration = Duration::from_millis(200);

type SharedSetup = Rc<RefCell<Setup>>;

/// The wizard on the Mac of this daemon. Its terminal pairs with the real `jack-pilot pair` and the real client,
/// and then `paired` happens.
fn wizard(setup: &SharedSetup, mut paired: impl FnMut(&Setup) + 'static) -> Wizard {
    let root = setup.borrow().root.clone();
    let (folders, programs) = pretend_names(&root);
    let nothing = root.join("nothing");
    let wizard = Wizard::new(folders, programs, nothing.clone(), nothing);
    let setup = setup.clone();
    wizard.world.borrow_mut().pair = Some(Box::new(move || {
        let mut setup = setup.borrow_mut();
        setup.pair();
        paired(&setup);
        Ok(device_key(&setup.client_dir()).fingerprint)
    }));
    wizard
}

fn go(wizard: &Wizard, connect: Duration, answer: Duration) -> Ended {
    let step: Box<dyn Step> = Box::new(PairDevice::pretend(connect, answer));
    wizard.go_with(false, vec![step])
}

fn device_key(dir: &Path) -> Identity {
    Identity::load_or_create(dir).unwrap()
}

fn listed(setup: &Setup) -> Vec<Value> {
    let mut reply = ask_daemon(setup, &json!({ "type": "devices" }));
    serde_json::from_value(reply["devices"].take()).unwrap()
}

/// What the audit log says that was done, without what is in it for every connection.
fn audited(setup: &Setup) -> Vec<String> {
    let log = std::fs::read_to_string(setup.root.join("state/audit.log")).unwrap();
    let entries = log
        .lines()
        .map(|l| serde_json::from_str::<Value>(l).unwrap());
    entries
        .map(|e| e["action"].as_str().unwrap().to_string())
        .filter(|action| !["log_created", "connected"].contains(&action.as_str()))
        .collect()
}

/// Asks on the socket of the state folder, as the wizard does.
fn ask_daemon(setup: &Setup, request: &Value) -> Value {
    let mut socket = UnixStream::connect(setup.root.join("state/admin.sock")).unwrap();
    socket.set_read_timeout(Some(PATIENCE)).unwrap();
    socket.write_all(format!("{request}\n").as_bytes()).unwrap();
    let mut line = String::new();
    BufReader::new(socket).read_line(&mut line).unwrap();
    serde_json::from_str(&line).unwrap()
}

/// The same while the test does something else.
fn send_test(setup: &Setup, device: &Fingerprint, answer: Duration) -> JoinHandle<Value> {
    let request = json!({ "type": "test", "device": device, "test": "message",
                          "connect_ms": PATIENCE.as_millis() as u64,
                          "answer_ms": answer.as_millis() as u64 });
    let socket = setup.root.join("state/admin.sock");
    thread::spawn(move || {
        let mut socket = UnixStream::connect(socket).unwrap();
        socket.set_read_timeout(Some(PATIENCE)).unwrap();
        socket.write_all(format!("{request}\n").as_bytes()).unwrap();
        let mut line = String::new();
        BufReader::new(socket).read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    })
}

/// A paired device that does only what the test says, on a control connection.
struct Device(WebSocketStream<TlsStream<TcpStream>>);

impl Device {
    /// With the key in this client folder.
    fn connect(setup: &Setup, dir: &Path) -> impl Future<Output = Self> + Send + 'static {
        let (addr, daemon) = (setup.daemon_addr(), setup.daemon_identity().fingerprint);
        Self::connect_to(addr, daemon, device_key(dir))
    }

    async fn connect_to(addr: std::net::SocketAddr, daemon: Fingerprint, key: Identity) -> Self {
        let connect = async {
            let config = client_config(&key, daemon).unwrap();
            let tcp = TcpStream::connect(addr).await.unwrap();
            let name = ServerName::try_from("jack-pilot").unwrap();
            let tls = TlsConnector::from(config).connect(name, tcp).await.unwrap();
            let opened = client_async("ws://jack-pilot/control", tls).await;
            Self(opened.unwrap().0)
        };
        let mut device = timeout(PATIENCE, connect).await.unwrap();
        let hello = json!({ "type": "hello", "proto": 1, "client": "test" });
        device.send(&hello).await;
        assert_eq!(device.next().await["type"], "ready");
        assert_eq!(device.next().await["event"], "addresses");
        device
    }

    async fn send(&mut self, message: &Value) {
        self.0.send(message.to_string().into()).await.unwrap();
    }

    async fn next(&mut self) -> Value {
        let next = async {
            loop {
                match self.0.next().await {
                    Some(Ok(Message::Text(text))) => return serde_json::from_str(&text).unwrap(),
                    Some(Ok(Message::Ping(_))) => {}
                    other => panic!("expected a message, got {other:?}"),
                }
            }
        };
        timeout(PATIENCE, next).await.expect("no message came")
    }

    /// The id of the test that comes next. Before it, the device can hear of one that was paired after it.
    async fn test(&mut self) -> String {
        let mut event = self.next().await;
        while event["event"] == "device_paired" {
            event = self.next().await;
        }
        assert_eq!(event["event"], "test_message", "{event}");
        event["id"].as_str().unwrap().into()
    }

    /// Confirms a test, and returns `confirmed` or the code of the error. Nothing else may come before that.
    async fn confirm(&mut self, test: &str) -> String {
        self.send(&json!({ "id": 7, "op": "confirm_test", "test": test }))
            .await;
        let reply = self.next().await;
        assert_eq!(reply["id"], 7, "{reply}");
        let said = match reply["result"].as_str().unwrap() {
            "error" => &reply["code"],
            _ => &reply["result"],
        };
        said.as_str().unwrap().into()
    }

    /// Goes on reading, as a connection needs it, and never answers.
    fn ignores_everything(mut self) {
        tokio::spawn(async move { while let Some(Ok(_)) = self.0.next().await {} });
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_pair_ends_with_two_confirmations() {
    let setup = Rc::new(RefCell::new(Setup::new(json!([])).await));
    let listening = Rc::new(RefCell::new(None));
    let wizard = {
        let listening = listening.clone();
        wizard(&setup, move |setup| {
            *listening.borrow_mut() = Some(setup.client(&["listen"]));
        })
    };
    wizard.answers(&[DO_IT]);
    assert_eq!(go(&wizard, PATIENCE, PATIENCE), Ended::Well);
    wizard.says(&[
        "paired device 1: now no, then yes",
        "Test message: the device has confirmed it.",
        "Test notification: the device has confirmed it.",
        "Done and checked.",
        "Pair a device and test it: changed paired device 1",
    ]);
    // It was on the screen before it was confirmed.
    let client = listening.borrow_mut().take().unwrap();
    let said = text(&client.said);
    let lines: Vec<_> = said.lines().collect();
    assert_eq!(
        lines,
        [
            "Message: Messages from your Mac arrive here.",
            "*** Notification: Notifications from your Mac arrive here. ***"
        ]
    );
    drop(client);

    let setup_now = setup.borrow();
    assert_eq!(listed(&setup_now).len(), 1);
    // The pairing is recorded as always, and the test is not. It is in no session's log either.
    assert_eq!(audited(&setup_now), ["paired"]);
    let sessions = std::fs::read_dir(setup_now.root.join("state/sessions"));
    assert_eq!(sessions.map_or(0, Iterator::count), 0);
    let record = std::fs::read_to_string(setup_now.root.join("state/setup.json")).unwrap();
    for text in [&record, &setup_now.daemon_log(), &wizard.said()] {
        assert!(!text.contains("jackpilot:"), "{text}");
    }
    drop(setup_now);

    // The undo leaves the device, and says how to remove it.
    let step: Box<dyn Step> = Box::new(PairDevice::default());
    assert_eq!(wizard.go_with(true, vec![step]), Ended::Well);
    wizard.says(&["paired device 1: this stays.", "`jack-pilot revoke <name>"]);
    assert_eq!(listed(&setup.borrow()).len(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_pair_tries_again_without_pairing_twice() {
    let setup = Rc::new(RefCell::new(Setup::new(json!([])).await));
    // Gets the first test, and goes away without a word.
    let wizard = wizard(&setup, |setup| {
        let device = Device::connect(setup, &setup.client_dir());
        tokio::spawn(async move { device.await.test().await });
    });
    let listening = Rc::new(RefCell::new(None));
    {
        // The person opens the app before they say yes.
        let (setup, listening) = (setup.clone(), listening.clone());
        let hook = move || *listening.borrow_mut() = Some(setup.borrow().client(&["listen"]));
        wizard.world.borrow_mut().meanwhile = Some((AGAIN.into(), Box::new(hook)));
    }
    wizard.answers(&[DO_IT, (AGAIN, "y")]);
    assert_eq!(go(&wizard, PATIENCE, PATIENCE), Ended::Well);

    let said = wizard.said();
    let (first, second) = said.split_once(AGAIN).expect("it never asks");
    for part in [
        "Test message: not confirmed. The device was connected and went away before it answered.",
        "Test notification: not sent, for the same reason.",
    ] {
        assert!(first.contains(part), "{first}");
    }
    for part in [
        "Test message: the device has confirmed it.",
        "Test notification: the device has confirmed it.",
        "Done and checked.",
    ] {
        assert!(second.contains(part), "{second}");
    }
    assert!(!second.contains(AGAIN), "{second}");
    let setup = setup.borrow();
    assert_eq!(listed(&setup).len(), 1);
    assert_eq!(audited(&setup), ["paired"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_pair_says_what_failed() {
    let setup = Rc::new(RefCell::new(Setup::new(json!([])).await));
    let wizard = wizard(&setup, |_| {});
    wizard.answers(&[DO_IT, (AGAIN, "n")]);

    // Nobody starts the client. A no to another try ends the step well, and the device stays.
    assert_eq!(go(&wizard, NEVER, PATIENCE), Ended::Well);
    wizard.says(&[
        "Test message: not sent, because the device has never connected",
        "Test notification: not sent, for the same reason.",
        "The device is paired, but the test is not confirmed.",
    ]);
    assert!(!wizard.said().contains("Done and checked."));

    // From now on the step offers to repeat it.
    wizard.answers(&[("Its number", "2"), (AGAIN, "n")]);
    let client_dir = setup.borrow().client_dir();
    let device = Device::connect(&setup.borrow(), &client_dir);
    let device = device.await;
    drop(device);
    eventually("a closed connection", || {
        (listed(&setup.borrow())[0]["connected"] == false).then_some(())
    });
    assert_eq!(go(&wizard, NEVER, PATIENCE), Ended::Well);
    wizard.says(&[
        "Already right: 1 device is paired.",
        &format!("2. Send the test to \"{DEVICE}\" ("),
        "Test message: not sent, because the device is not connected now. It was connected before",
        "it has not confirmed the whole test",
    ]);

    // One that is there and doesn't know the test gets both, because it may know the other one.
    let device = Device::connect(&setup.borrow(), &client_dir);
    let device = device.await;
    device.ignores_everything();
    assert_eq!(go(&wizard, PATIENCE, NEVER), Ended::Well);
    let what =
        "not confirmed. The device is connected, but it did not answer. An older app does not \
                know the test. A phone does not confirm a notification while Android's settings do not \
                allow the app to show any.";
    wizard.says(&[
        &format!("Test message: {what}"),
        &format!("Test notification: {what}"),
    ]);
    assert_eq!(audited(&setup.borrow()), ["paired"]);

    // Enter means neither another device nor a test.
    wizard.answers(&[("Its number", "")]);
    assert_eq!(go(&wizard, NEVER, NEVER), Ended::Well);
    wizard.says(&["Skipped: 1 device is paired."]);

    setup.borrow_mut().kill_daemon();
    wizard.answers(&[]);
    assert_eq!(go(&wizard, NEVER, NEVER), Ended::Well);
    wizard.says(&["Skipped: No daemon answers", "`jack-pilot run --state "]);
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_pair_goes_on_after_a_pairing_that_failed() {
    let setup = Rc::new(RefCell::new(Setup::new(json!([])).await));
    let wizard = wizard(&setup, |_| {});
    let works = wizard.world.borrow_mut().pair.take();
    let refused = || anyhow::bail!("no device was added: you said no");
    wizard.world.borrow_mut().pair = Some(Box::new(refused));
    wizard.answers(&[DO_IT, (AGAIN, "n")]);
    let error = go(&wizard, NEVER, NEVER).error();
    assert!(error.contains("you said no"), "{error}");
    assert_eq!(listed(&setup.borrow()).len(), 0);

    wizard.world.borrow_mut().pair = works;
    assert_eq!(go(&wizard, NEVER, NEVER), Ended::Well);
    wizard.says(&["stopped right before it changed paired device 1"]);
    assert_eq!(listed(&setup.borrow()).len(), 1);

    // The person wants to pair another device, and the one that answers is paired already.
    let key = device_key(&setup.borrow().client_dir()).fingerprint;
    wizard.world.borrow_mut().pair = Some(Box::new(move || Ok(key)));
    wizard.answers(&[("Its number", "1"), DO_IT, (AGAIN, "n")]);
    assert_eq!(go(&wizard, NEVER, NEVER), Ended::Well);
    wizard.says(&[
        "paired device 2: now no, then yes",
        "Test message: not sent",
    ]);
    assert_eq!(listed(&setup.borrow()).len(), 1);
    assert_eq!(audited(&setup.borrow()), ["paired"]);
    let step: Box<dyn Step> = Box::new(PairDevice::default());
    assert_eq!(wizard.go_with(true, vec![step]), Ended::Well);
    wizard.says(&[
        "paired device 2: it is no again already.",
        "paired device 1: this stays.",
    ]);
}

/// A step before the pairing. It makes one file.
struct Earlier(PathBuf);

impl Step for Earlier {
    fn id(&self) -> &'static str {
        "earlier"
    }
    fn title(&self) -> &'static str {
        "Earlier"
    }
    fn check(&mut self, _: &mut Place) -> Result<Found> {
        Ok(Found::ToDo)
    }
    fn explain(&self) -> String {
        "This makes a file.".into()
    }
    fn plan(&mut self, _: &mut Place) -> Result<Plan> {
        let thing = Thing::at("file of the earlier step", &self.0);
        Ok(Plan::Changes(vec![(thing, setup::Value::flag(true))]))
    }
    fn look(&mut self, _: &mut Place, _: &Thing) -> Result<setup::Value> {
        Ok(setup::Value::flag(self.0.exists()))
    }
    fn make(&mut self, _: &mut Place, _: &Change) -> Result<()> {
        Ok(std::fs::write(&self.0, "")?)
    }
    fn undo(&mut self, _: &mut Place, _: &Change) -> Result<()> {
        Ok(std::fs::remove_file(&self.0)?)
    }
    fn verify(&mut self, _: &mut Place) -> Result<()> {
        Ok(())
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn setup_pair_undo_goes_on_without_a_readable_list() {
    let setup = Rc::new(RefCell::new(Setup::new(json!([])).await));
    let wizard = wizard(&setup, |_| {});
    let root = setup.borrow().root.clone();
    let earlier = root.join("made-earlier");
    let steps = || -> Vec<Box<dyn Step>> {
        vec![
            Box::new(Earlier(earlier.clone())),
            Box::new(PairDevice::pretend(NEVER, NEVER)),
        ]
    };
    wizard.answers(&[DO_IT, (AGAIN, "n")]);
    assert_eq!(wizard.go_with(false, steps()), Ended::Well);
    assert!(earlier.exists());
    setup.borrow_mut().kill_daemon();

    let (list, record) = (
        root.join("state/devices.json"),
        root.join("state/setup.json"),
    );
    let (good, recorded) = (
        std::fs::read(&list).unwrap(),
        std::fs::read(&record).unwrap(),
    );
    let damaged = || std::fs::write(&list, "{ no list").unwrap();
    let open_to_others = || mode(&list, 0o666);
    for spoil in [&damaged as &dyn Fn(), &open_to_others] {
        std::fs::write(&list, &good).unwrap();
        std::fs::write(&record, &recorded).unwrap();
        mode(&record, 0o600);
        std::fs::write(&earlier, "").unwrap();
        spoil();
        let before = std::fs::read(&list).unwrap();
        assert_eq!(wizard.go_with(true, steps()), Ended::Well);
        wizard.says(&[
            "paired device 1: this stays.",
            "`jack-pilot revoke <name>",
            "Nothing that the setup changed is left to undo.",
        ]);
        assert!(!earlier.exists(), "the earlier change is still there");
        assert_eq!(std::fs::read(&list).unwrap(), before);
    }
}

/// Pairs one more client, with a folder of its own.
fn pair_another(setup: &mut Setup, dir: &Path) {
    let (mut window, code) = setup.pairing();
    let mut command = std::process::Command::new(client_program());
    command.arg("--dir").arg(dir).args(["pair", "-"]);
    command.args(["--name", "Another terminal"]);
    command.env("HOME", setup.root.join("alex"));
    let mut client = Client::start(command);
    client.types(&code.to_uri());
    until(&window.said, "Allow this phone? [y/N] ");
    window.types("y\n");
    assert!(window.end().0.success());
    assert_eq!(client.end(), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_is_confirmed_only_by_the_device_that_was_asked() {
    let mut setup = Setup::new(json!([])).await;
    setup.pair();
    let other_dir = setup.root.join("other-client");
    pair_another(&mut setup, &other_dir);
    let asked_dir = setup.client_dir();
    let asked_key = device_key(&asked_dir).fingerprint;
    let mut asked = Device::connect(&setup, &asked_dir).await;
    let mut other = Device::connect(&setup, &other_dir).await;

    let waits = send_test(&setup, &asked_key, PATIENCE);
    let test = asked.test().await;
    // The other one knows the id only because this test tells it. The test itself didn't get there: the answer
    // is the first thing that comes.
    assert_eq!(other.confirm(&test).await, "not_pending");
    assert_eq!(asked.confirm("another-id").await, "not_pending");
    assert!(!waits.is_finished(), "somebody else has confirmed it");
    assert_eq!(asked.confirm(&test).await, "confirmed");
    let reply = waits.join().unwrap();
    assert_eq!(
        reply,
        json!({ "type": "tested", "tested": "confirmed", "seen": true })
    );
    assert_eq!(asked.confirm(&test).await, "not_pending", "only once");

    // One that nobody waits for any more.
    let waits = send_test(&setup, &asked_key, NEVER);
    let test = asked.test().await;
    assert_eq!(waits.join().unwrap()["tested"], "no_answer");
    assert_eq!(asked.confirm(&test).await, "not_pending", "too late");

    // Somebody who is not paired gets none.
    let stranger = Identity::generate().unwrap().fingerprint;
    let reply = send_test(&setup, &stranger, PATIENCE).join().unwrap();
    assert_eq!(reply, json!({ "type": "unknown" }));
    assert_eq!(audited(&setup), ["paired", "paired"]);
}

/// As a phone does it that changes its network.
#[tokio::test(flavor = "multi_thread")]
async fn a_test_stays_open_while_the_device_has_a_connection() {
    let mut setup = Setup::new(json!([])).await;
    setup.pair();
    let dir = setup.client_dir();
    let key = device_key(&dir).fingerprint;
    let ended = |count: usize| {
        eventually("the end of a connection", || {
            let log = setup.daemon_log();
            (log.matches(" disconnected").count() == count).then_some(())
        });
    };

    let mut first = Device::connect(&setup, &dir).await;
    let waits = send_test(&setup, &key, PATIENCE);
    let test = first.test().await;
    let mut second = Device::connect(&setup, &dir).await;
    drop(first);
    ended(1);
    // The first answer that comes is the one to this, so the second connection didn't get the test.
    assert_eq!(second.confirm(&test).await, "confirmed");
    assert_eq!(waits.join().unwrap()["tested"], "confirmed");

    // Without any connection it ends, and a later one can't confirm it any more.
    let waits = send_test(&setup, &key, PATIENCE);
    let test = second.test().await;
    drop(second);
    let reply = waits.join().unwrap();
    assert_eq!(reply["tested"], "went_away", "{reply}");
    let mut third = Device::connect(&setup, &dir).await;
    assert_eq!(third.confirm(&test).await, "not_pending");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_of_another_device_stays_open_when_one_leaves() {
    let mut setup = Setup::new(json!([])).await;
    setup.pair();
    let leaving_dir = setup.root.join("other-client");
    pair_another(&mut setup, &leaving_dir);
    let (dir, leaving_key) = (setup.client_dir(), device_key(&leaving_dir).fingerprint);
    let mut stays = Device::connect(&setup, &dir).await;
    let mut leaves = Device::connect(&setup, &leaving_dir).await;

    let waits = send_test(&setup, &device_key(&dir).fingerprint, PATIENCE);
    let test = stays.test().await;
    // Its own test ends in the moment in which the daemon has noticed that it is gone.
    let ends = send_test(&setup, &leaving_key, PATIENCE);
    leaves.test().await;
    drop(leaves);
    assert_eq!(ends.join().unwrap()["tested"], "went_away");

    assert_eq!(stays.confirm(&test).await, "confirmed");
    assert_eq!(waits.join().unwrap()["tested"], "confirmed");
}

#[tokio::test(flavor = "multi_thread")]
async fn a_test_reaches_each_connection_of_the_device() {
    let mut setup = Setup::new(json!([])).await;
    setup.pair();
    let dir = setup.client_dir();
    let mut connections = Vec::new();
    for _ in 0..3 {
        let mut connection = Device::connect(&setup, &dir).await;
        // The daemon answers only on a connection that already counts for the next test.
        assert_eq!(connection.confirm("no-test").await, "not_pending");
        connections.push(connection);
    }

    let waits = send_test(&setup, &device_key(&dir).fingerprint, PATIENCE);
    let mut tests = Vec::new();
    for connection in &mut connections {
        tests.push(connection.test().await);
    }
    assert!(tests.iter().all(|test| *test == tests[0]), "{tests:?}");
    // One confirmation is enough, on any of them.
    assert_eq!(connections[2].confirm(&tests[0]).await, "confirmed");
    assert_eq!(waits.join().unwrap()["tested"], "confirmed");
    assert_eq!(connections[0].confirm(&tests[0]).await, "not_pending");
}

/// A paired client, and in place of the daemon somebody who says these messages after `ready` and one more
/// after each confirmation but the last. What the client sends is kept.
async fn with_events(events: Vec<Value>) -> (Setup, Arc<std::sync::Mutex<Vec<Value>>>) {
    let mut setup = Setup::new(json!([])).await;
    setup.pair();
    setup.kill_daemon();
    let got = Arc::new(std::sync::Mutex::new(Vec::new()));
    let seen = got.clone();
    let host: Host = Arc::new(move |_, mut ws| {
        let (events, seen) = (events.clone(), seen.clone());
        Box::pin(async move {
            while let Some(Ok(message)) = ws.next().await {
                let Message::Text(text) = message else {
                    continue;
                };
                let message: Value = serde_json::from_str(&text).unwrap();
                let answers = if message["type"] == "hello" {
                    let mut answers = vec![json!({ "type": "ready", "proto": 1 })];
                    answers.extend(events.iter().cloned());
                    answers
                } else {
                    seen.lock().unwrap().push(message.clone());
                    vec![
                        json!({ "event": "later", "id": message["id"] }),
                        json!({ "id": message["id"], "result": "confirmed" }),
                    ]
                };
                for answer in answers {
                    if ws.send(answer.to_string().into()).await.is_err() {
                        return;
                    }
                }
            }
        })
    });
    let identity = Arc::new(setup.daemon_identity());
    setup.door.leads_to(Behind::Host(identity, host));
    (setup, got)
}

/// What a client of today does with an event from a later version. One from before the test does the same with
/// the test: to it, that is such an event.
#[tokio::test(flavor = "multi_thread")]
async fn an_unknown_event_is_skipped() {
    let (setup, got) = with_events(vec![
        json!({ "event": "later", "id": "t-0", "text": "Nobody knows this" }),
        json!({ "event": "test_message", "id": "t-1", "text": "Hello" }),
    ])
    .await;
    let client = setup.client(&["--json", "listen"]);
    client.until(1, "a confirmation", |m| m["result"] == "confirmed");
    let shown = client.messages();
    assert!(!text(&client.said).contains("later"), "{shown:?}");
    assert_eq!(shown[1]["event"], "test_message", "{shown:?}");
    let got = got.lock().unwrap();
    let expected = json!({ "id": 1, "op": "confirm_test", "test": "t-1" });
    assert_eq!(*got, [expected]);
}

#[tokio::test(flavor = "multi_thread")]
async fn client_listen_shows_and_confirms_both_tests() {
    // The second one comes while the client waits for the answer to its first confirmation.
    let (setup, got) = with_events(vec![
        json!({ "event": "test_message", "id": "t-1", "text": "One\u{1b}[2J" }),
        json!({ "event": "test_notification", "id": "t-2", "text": "Two\nlines" }),
    ])
    .await;
    let client = setup.client(&["listen"]);
    eventually("two confirmations", || {
        (got.lock().unwrap().len() == 2).then_some(())
    });
    let said = text(&client.said);
    let lines: Vec<_> = said.lines().collect();
    assert_eq!(lines.len(), 2, "{said}");
    assert!(lines[0].starts_with("Message: One"), "{said}");
    assert!(lines[1].starts_with("*** Notification: Two"), "{said}");
    assert!(!said.contains('\u{1b}'), "{said}");
    let tests: Vec<_> = got
        .lock()
        .unwrap()
        .iter()
        .map(|m| m["test"].clone())
        .collect();
    assert_eq!(tests, ["t-1", "t-2"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn client_listen_shows_an_event_and_does_not_confirm_it() {
    let attention = |id: u64, kind: &str, handled: bool| {
        json!({
            "event": "attention", "id": id, "session": "s-1", "name": "login\n\u{1b}[2Jfix", "kind": kind,
            "ts": 1_800_000_000_000_u64, "seq": 7, "handled": handled,
        })
    };
    let (setup, got) = with_events(vec![
        attention(1, "done", false),
        attention(2, "problem", false),
        attention(3, "question", false),
        attention(3, "question", true),
        attention(4, "later", false),
        json!({ "event": "test_message", "id": "t-1", "text": "Hello" }),
    ])
    .await;
    let client = setup.client(&["listen"]);
    eventually("a confirmation", || {
        (!got.lock().unwrap().is_empty()).then_some(())
    });
    let said = text(&client.said);
    let lines: Vec<_> = said.lines().collect();
    assert_eq!(lines.len(), 6, "{said}");
    assert!(!said.contains('\u{1b}'), "{said}");
    for (line, what) in lines.iter().zip([
        "the turn has finished",
        "the turn ended with a problem",
        "Jack asks something",
        "the question is closed",
        "something happened",
    ]) {
        assert!(line.starts_with("login"), "{line}");
        assert!(
            line.contains(&format!("fix: {what}. Session s-1, message 7")),
            "{line}"
        );
    }
    let expected = json!({ "id": 1, "op": "confirm_test", "test": "t-1" });
    assert_eq!(*got.lock().unwrap(), [expected]);
}
