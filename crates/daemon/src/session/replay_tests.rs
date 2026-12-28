//! Clients that follow a session over the real entrance, with a stand-in for Jack behind it.

use std::io::{BufRead, BufReader};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use jack_pilot_proto::tls::client_config;
use jack_pilot_proto::{Fingerprint, Identity, MAX_DAEMON_FRAME};
use rustls::pki_types::ServerName;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::time::{sleep, timeout};
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{client_async_with_config, WebSocketStream};

use super::tests::{
    again, begins_with, frames, jacks, runs, turn_is_over, unsupported, wait_for, within, Setup,
    CHILD_DIR, SILENT, TIMES,
};
use super::{serve, Error, Session, Times};
use crate::devices::Device;
use crate::net::{Entrance, Options, Present};
use crate::state::tests::private_tempdir;

const DEVICE: &str = "My Android";
const FAKE_JACK: &str = include_str!("../../tests/fake_jack/jack.py");
/// The same, and it can also wait for a file.
const PACED_JACK: &str = include_str!("../../tests/common/jack.py");
/// For one message. Only reached when something is broken.
const PATIENCE: Duration = Duration::from_secs(20);

/// The daemon as phones see it, and one paired phone.
struct Daemon {
    setup: Setup,
    entrance: Entrance,
    phone: Phone,
}

#[derive(Clone)]
struct Phone {
    key: Arc<Identity>,
    daemon: Fingerprint,
    addr: SocketAddr,
}

impl Daemon {
    async fn new(script: Value) -> Self {
        Self::open(Setup::new(script, TIMES), None).await
    }

    /// With a new phone if there is none yet.
    async fn open(setup: Setup, key: Option<Arc<Identity>>) -> Self {
        let key = key.unwrap_or_else(|| {
            let key = Identity::generate().unwrap();
            let device = Device::new(key.fingerprint, DEVICE.into(), "alex".into());
            setup.state.devices().add(device).unwrap();
            Arc::new(key)
        });
        let manager = setup.manager.clone();
        let handler = move |connection| serve(connection, manager.clone());
        let mut options = Options::new(setup.state.config(), handler);
        options.source = Box::new(|| {
            Ok(vec![Present {
                interface: "lan0".into(),
                addr: [127, 0, 0, 1].into(),
            }])
        });
        options.listen.interfaces = vec!["lan0".into()];
        options.port = 0;
        // Only a full queue may end a slow connection here.
        options.limits.stall = Duration::from_secs(600);
        options.log = Arc::new(|_| {});
        let entrance = Entrance::open(&setup.state, options).await.unwrap();
        let phone = Phone {
            key,
            daemon: setup.state.identity().unwrap().fingerprint,
            addr: entrance.listening().borrow()[0],
        };
        Self {
            setup,
            entrance,
            phone,
        }
    }

    /// Ends this daemon and starts another one with the same folders. No session may run.
    async fn restart(self) -> Self {
        let Self {
            mut setup,
            entrance,
            phone,
        } = self;
        entrance.close().await;
        let dir = setup._dir.take();
        let root = setup.root.clone();
        // With it goes the lock on the state folder, or the next line would fail.
        drop(setup);
        let mut setup = Setup::again(&root, TIMES);
        setup._dir = dir;
        Self::open(setup, Some(phone.key)).await
    }

    /// The prompts that the stand-in got.
    fn received(&self) -> Vec<String> {
        let file = std::fs::read_to_string(self.setup.root.join("received")).unwrap_or_default();
        let parse = |line| serde_json::from_str(line).unwrap();
        file.lines().map(parse).collect()
    }

    fn audited(&self, action: &str) -> Vec<Value> {
        let file = std::fs::read_to_string(self.setup.root.join("state/audit.log")).unwrap();
        let parse = |line| serde_json::from_str::<Value>(line).unwrap();
        let entries = file.lines().map(parse);
        entries.filter(|e| e["action"] == action).collect()
    }

    fn newest_file(&self, session: &Session) -> PathBuf {
        let dir = self.setup.root.join("state/sessions");
        let dir = dir.join(session.id().to_string());
        let files = std::fs::read_dir(dir).unwrap().map(|e| e.unwrap().path());
        files
            .filter(|f| f.extension().is_some_and(|e| e == "log"))
            .max()
            .unwrap()
    }
}

struct Client(WebSocketStream<TlsStream<TcpStream>>);

impl Phone {
    async fn open(&self, session: &str) -> Client {
        let connect = async {
            let config = client_config(&self.key, self.daemon).unwrap();
            let tcp = TcpStream::connect(self.addr).await.unwrap();
            let name = ServerName::try_from("jack-pilot").unwrap();
            let tls = TlsConnector::from(config).connect(name, tcp).await.unwrap();
            // As much as the protocol lets the daemon send.
            let config = WebSocketConfig::default()
                .max_message_size(Some(MAX_DAEMON_FRAME))
                .max_frame_size(Some(MAX_DAEMON_FRAME));
            let request = format!("ws://jack-pilot/session/{session}");
            let opened = client_async_with_config(request, tls, Some(config)).await;
            Client(opened.unwrap().0)
        };
        within(connect).await
    }

    /// Returns the client after its `ready`.
    async fn follow(&self, session: &Session, from: Option<u64>) -> (Client, Value) {
        let mut client = self.open(&session.id().to_string()).await;
        let mut hello = json!({ "type": "hello", "proto": 1, "client": DEVICE });
        if let Some(from) = from {
            hello["from_seq"] = from.into();
        }
        client.send(&hello).await;
        let ready = client.json().await;
        assert_eq!(ready["type"], "ready", "{ready}");
        assert_eq!(ready["session"], session.id().to_string());
        (client, ready)
    }
}

impl Client {
    async fn send(&mut self, message: &Value) {
        let message = Message::text(message.to_string());
        self.0.send(message).await.unwrap();
    }

    /// `None` when the daemon has closed the connection.
    async fn next(&mut self) -> Option<String> {
        let next = async {
            loop {
                match self.0.next().await {
                    Some(Ok(Message::Text(text))) => return Some(text.to_string()),
                    Some(Ok(Message::Ping(_))) => {}
                    _ => return None,
                }
            }
        };
        // Around all of it, or the pings would begin the time anew.
        timeout(PATIENCE, next).await.expect("no message came")
    }

    async fn json(&mut self) -> Value {
        let text = self.next().await.expect("the daemon closed the connection");
        serde_json::from_str(&text).unwrap()
    }

    /// The next frame. Passes over answers.
    async fn frame(&mut self) -> Option<Frame> {
        loop {
            let frame = Frame::new(self.next().await?);
            if frame.is_some() {
                return frame;
            }
        }
    }

    /// The answer to the message with this id. Passes over frames.
    async fn answer(&mut self, id: &str) -> Value {
        loop {
            let message = self.json().await;
            if message["type"] != "frame" {
                assert_eq!(message["ref"], id, "{message}");
                return message;
            }
        }
    }

    async fn say(&mut self, id: &str, text: &str) {
        let say = json!({ "type": "say", "id": id, "text": text });
        self.send(&say).await;
    }

    /// Says it and waits for the answer: `accepted` or the code of an error.
    async fn ask(&mut self, id: &str, text: &str) -> String {
        self.say(id, text).await;
        let answer = self.answer(id).await;
        let what = match answer["type"].as_str() {
            Some("error") => &answer["code"],
            _ => &answer["type"],
        };
        what.as_str().unwrap().into()
    }

    async fn frames_until(&mut self, kind: &str) -> Vec<Frame> {
        let mut all = Vec::new();
        loop {
            all.push(self.frame().await.expect("the connection ended"));
            if all.last().is_some_and(|f| f.kind == kind) {
                return all;
            }
        }
    }

    async fn no_frame_for(&mut self, time: Duration) {
        if let Ok(message) = timeout(time, self.0.next()).await {
            panic!("{message:?}");
        }
    }
}

/// Exactly as it came.
#[derive(Clone, Debug, PartialEq)]
struct Frame {
    seq: u64,
    kind: String,
    text: String,
}

impl Frame {
    fn new(text: String) -> Option<Self> {
        let frame: Value = serde_json::from_str(&text).unwrap();
        Some(Self {
            seq: (frame["type"] == "frame").then(|| frame["seq"].as_u64())??,
            kind: frame["msg"]["type"].as_str().unwrap().into(),
            text,
        })
    }
}

fn numbers(frames: &[Frame]) -> Vec<u64> {
    frames.iter().map(|f| f.seq).collect()
}

fn count(frames: &[Frame], kind: &str) -> usize {
    frames.iter().filter(|f| f.kind == kind).count()
}

/// The whole log, read beside any connection.
fn on_disk(session: &Session) -> Vec<Value> {
    frames(session).1
}

fn same(frames: &[Frame], disk: &[Value]) {
    let parse = |f: &Frame| serde_json::from_str::<Value>(&f.text).unwrap();
    // Not `assert_eq`, which would print it all.
    assert!(frames.iter().map(parse).eq(disk.iter().cloned()));
}

/// Good enough to pick places, and the same again from the same seed.
struct Random(u64);

impl Random {
    fn new() -> Self {
        let seed = std::env::var("JACK_PILOT_REPLAY_SEED").ok();
        let seed = seed.map(|s| s.parse().unwrap());
        let seed = seed.unwrap_or_else(|| uuid::Uuid::new_v4().as_u128() as u64 | 1);
        println!("to repeat this: JACK_PILOT_REPLAY_SEED={seed}");
        Self(seed)
    }

    fn below(&mut self, limit: u64) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0 % limit
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_after_100_random_cuts_is_the_same_list() {
    const STEPS: u64 = 400;
    /// The start, Jack's first message and the prompt.
    const BEFORE: u64 = 3;
    /// So many connects Jack may be ahead of the client. Then there is something to replay, and more comes
    /// meanwhile.
    const AHEAD: usize = 10;
    let mut random = Random::new();
    // The result comes after the steps.
    let total = BEFORE + STEPS + 1;
    let mut cuts = std::collections::BTreeSet::new();
    while cuts.len() < 100 {
        cuts.insert(random.below(total));
    }
    // Jack goes at the pace of the connects, or a slow machine would make most of them after the turn.
    let connected = |n: usize| format!("connect-{n}");
    let mut steps = Vec::new();
    for seq in BEFORE + 1..=total {
        // The number of the connect that reads this frame.
        let reads = cuts.range(..seq).count();
        if let Some(n) = reads.checked_sub(AHEAD) {
            steps.push(json!({ "wait": connected(n) }));
        }
        if seq == total {
            break;
        }
        // Some are long, so that a cut can come in the middle of one.
        steps.push(match random.below(20) {
            0 => json!({ "long": 1 + random.below(2_000_000) }),
            _ => json!({ "say": seq.to_string() }),
        });
        steps.push(json!({ "wait": random.below(20) as f64 / 1000.0 }));
    }
    let daemon = Daemon::new(json!([steps])).await;
    let root = daemon.setup.root.clone();
    std::fs::write(root.join("stand_in.py"), FAKE_JACK).unwrap();
    std::fs::write(root.join("jack"), PACED_JACK).unwrap();
    let session = daemon.setup.start().await;
    let (mut steady, _) = daemon.phone.follow(&session, None).await;
    let steady = tokio::spawn(async move { steady.frames_until("result").await });

    let mut got: Vec<Frame> = Vec::new();
    let mut during = 0;
    for (n, until) in cuts.into_iter().chain([total]).enumerate() {
        let from = got.last().map(|f| f.seq);
        let (mut client, ready) = daemon.phone.follow(&session, from).await;
        assert_eq!(ready["oldest_seq"], 1);
        during += usize::from(ready["running"] == true);
        std::fs::write(root.join(connected(n)), "").unwrap();
        // The answer can get lost with the connection, so it says the same each time.
        client.say("p-1", "go").await;
        while (got.len() as u64) < until {
            got.push(client.frame().await.expect("the connection ended"));
        }
        // Dropped here without a goodbye, whatever is on its way.
    }
    let steady = within(steady).await.unwrap();
    assert_eq!(numbers(&got), (1..=total).collect::<Vec<_>>());
    assert!(got == steady, "the two clients have different lists");
    same(&got, &on_disk(&session));
    assert_eq!(daemon.received(), ["go"]);
    // All but the last ones, for which Jack doesn't wait, and the few before the prompt.
    assert!(during > 80, "only {during} connects came during the turn");
    daemon.setup.stop(&session).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_a_prompt_id_reaches_jack_once_also_after_a_restart() {
    let daemon = Daemon::new(json!([[{ "wait": 0.5 }, { "say": "done" }]])).await;
    let session = daemon.setup.start().await;
    let (mut one, _) = daemon.phone.follow(&session, None).await;
    let (mut two, _) = daemon.phone.follow(&session, None).await;
    // At the same time, and once more.
    let (first, second) = tokio::join!(one.ask("p-1", "go"), two.ask("p-1", "go"));
    let third = two.ask("p-1", "another text").await;
    assert_eq!([first, second, third], ["accepted"; 3]);
    turn_is_over(&session).await;
    assert_eq!(one.ask("p-1", "go").await, "accepted");
    assert_eq!(daemon.received(), ["go"]);

    let prompts = daemon.audited("prompt");
    assert_eq!(prompts.len(), 1);
    assert_eq!(prompts[0]["who"]["device"]["name"], DEVICE);
    assert_eq!(prompts[0]["session"]["id"], session.id().to_string());
    let logged = |all: &[Value]| -> Vec<Value> {
        let prompts = all.iter().filter(|f| f["msg"]["type"] == "pilot_prompt");
        prompts.cloned().collect()
    };
    let all = on_disk(&session);
    assert_eq!(logged(&all).len(), 1);
    assert_eq!(logged(&all)[0]["author"], DEVICE);
    let msg = json!({ "type": "pilot_prompt", "id": "p-1", "text": "go" });
    assert_eq!(logged(&all)[0]["msg"], msg);
    // A new id is a new prompt, also with the same text.
    assert_eq!(one.ask("p-2", "go").await, "accepted");
    turn_is_over(&session).await;
    daemon.setup.stop(&session).await.unwrap();
    assert_eq!(one.ask("p-1", "go").await, "accepted");
    assert_eq!(one.ask("p-3", "go").await, "not_running");
    let all = on_disk(&session);
    let id = session.id();
    drop((session, one, two));

    let daemon = daemon.restart().await;
    let session = daemon.setup.manager.get(id).unwrap();
    let (mut client, ready) = daemon.phone.follow(&session, None).await;
    assert_eq!(ready["running"], false);
    assert_eq!(ready["seq"], all.len());
    for id in ["p-1", "p-2"] {
        assert_eq!(client.ask(id, "go").await, "accepted");
    }
    assert_eq!(client.ask("p-3", "go").await, "not_running");
    assert_eq!(daemon.received(), ["go", "go"]);
    assert_eq!(daemon.audited("prompt").len(), 2);
    let (mut client, _) = daemon.phone.follow(&session, None).await;
    same(&client.frames_until("pilot_session_stopped").await, &all);
    client.no_frame_for(Duration::from_millis(200)).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_a_stalled_client_is_dropped_and_others_go_on() {
    // More than may wait for one client, and than the system holds on the way.
    let step = [json!({ "long": 4 << 20 }), json!({ "wait": 0.1 })];
    let steps: Vec<_> = std::iter::repeat_n(step, 14).flatten().collect();
    let daemon = Daemon::new(json!([steps])).await;
    let session = daemon.setup.start().await;
    wait_for(&session, "system", 1).await;
    let (mut stalled, ready) = daemon.phone.follow(&session, None).await;
    let last = ready["seq"].as_u64().unwrap();
    let mut before = Vec::new();
    while before.len() < last as usize {
        before.push(stalled.frame().await.unwrap());
    }
    // From here on it reads nothing.
    let (mut other, _) = daemon.phone.follow(&session, None).await;
    let live = daemon.entrance.live();
    let connections = || live.count(&daemon.phone.key.fingerprint);
    assert_eq!(connections(), 2);
    other.say("p-1", "go").await;
    let all = other.frames_until("result").await;
    same(&all, &on_disk(&session));
    within(async {
        while connections() > 1 {
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await;
    assert_eq!(other.ask("p-1", "go").await, "accepted");

    // It misses nothing when it comes back.
    let (mut back, _) = daemon.phone.follow(&session, Some(last)).await;
    before.extend(back.frames_until("result").await);
    assert!(before == all, "the two clients have different lists");
    daemon.setup.stop(&session).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_dropped_history_reports_the_oldest_seq() {
    // How many messages a file gets depends on how they come to the disk. So this goes on until the first
    // file is gone, which has to happen long before the last turn.
    const TURNS: usize = 20;
    let script = vec![[json!({ "many": 1000 })]; TURNS];
    let daemon = Daemon::new(json!(script)).await;
    let session = daemon.setup.start().await;
    let first_file = daemon.newest_file(&session);
    let mut turns = 0;
    while first_file.exists() {
        assert!(turns < TURNS, "nothing was dropped in {turns} turns");
        turns += 1;
        // A client of its own for each prompt, because nobody reads the answers.
        let newest = session.newest().unwrap();
        let (mut client, ready) = daemon.phone.follow(&session, Some(newest)).await;
        assert_eq!(ready["oldest_seq"], 1);
        let id = format!("p-{turns}");
        assert_eq!(client.ask(&id, "go").await, "accepted");
        turn_is_over(&session).await;
    }
    daemon.setup.stop(&session).await.unwrap();
    let newest = session.newest().unwrap();
    let id = session.id();
    drop(session);

    let mut daemon = daemon;
    for restarted in [false, true] {
        if restarted {
            daemon = daemon.restart().await;
        }
        let session = daemon.setup.manager.get(id).unwrap();
        // Nothing, all, and a number from the dropped ones.
        for from in [None, Some(0), Some(500)] {
            let (mut client, ready) = daemon.phone.follow(&session, from).await;
            assert_eq!(ready["seq"], newest);
            let oldest = ready["oldest_seq"].as_u64().unwrap();
            assert!((502..=newest - 10_000 + 1).contains(&oldest), "{oldest}");
            let all = client.frames_until("pilot_session_stopped").await;
            assert_eq!(numbers(&all), (oldest..=newest).collect::<Vec<_>>());
        }
        let (mut client, _) = daemon.phone.follow(&session, Some(newest - 2)).await;
        let last = client.frames_until("pilot_session_stopped").await;
        assert_eq!(numbers(&last), [newest - 1, newest]);
        // Everything is there already, or the phone knows numbers that never were.
        for from in [newest, newest + 1000] {
            let (mut client, ready) = daemon.phone.follow(&session, Some(from)).await;
            assert_eq!(ready["seq"], newest);
            client.no_frame_for(Duration::from_millis(100)).await;
        }
        // Its message is gone, and the id is not.
        assert_eq!(client.ask("p-1", "go").await, "accepted");
        assert_eq!(daemon.received(), vec!["go"; turns]);
    }
}

/// What the daemon of the next test prints before the session's id and its port.
const SERVES: &str = "replay daemon: ";

#[tokio::test(flavor = "multi_thread")]
#[ignore = "only the daemon in the test after this one"]
async fn replay_daemon_for_the_next_test() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    let setup = Setup::again(dir.as_ref(), TIMES);
    // It connects with a key that is in the folder already.
    let daemon = Daemon::open(setup, Some(Identity::generate().unwrap().into())).await;
    let session = daemon.setup.start().await;
    println!("{SERVES}{} {}", session.id(), daemon.phone.addr);
    std::future::pending::<()>().await;
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_goes_on_after_the_daemon_was_killed() {
    let dir = private_tempdir();
    let script = json!([[{ "say": "one" }, { "wait": 2 }, { "say": "two" }]]);
    let setup = Setup::in_folder(dir.path(), script, TIMES);
    let daemon = Daemon::open(setup, None).await;
    let root = daemon.setup.root.clone();
    let mut phone = daemon.phone.clone();
    daemon.entrance.close().await;
    drop(daemon.setup);

    let test = "session::replay_tests::replay_daemon_for_the_next_test";
    let mut child = again(test, &root).stdout(Stdio::piped()).spawn().unwrap();
    let mut lines = BufReader::new(child.stdout.take().unwrap()).lines();
    let line = lines.find_map(|l| Some(l.unwrap().split_once(SERVES)?.1.to_string()));
    let line = line.expect("the daemon ended early");
    let (id, addr) = line.split_once(' ').unwrap();
    phone.addr = addr.parse().unwrap();
    let mut client = phone.open(id).await;
    let hello = json!({ "type": "hello", "proto": 1, "client": DEVICE });
    client.send(&hello).await;
    assert_eq!(client.json().await["type"], "ready");
    client.say("p-1", "go").await;
    let mut got = client.frames_until("assistant").await;
    child.kill().unwrap();
    child.wait().unwrap();
    assert!(client.frame().await.is_none());

    let daemon = Daemon::open(Setup::again(&root, TIMES), Some(phone.key)).await;
    let session = daemon.setup.manager.get(id.parse().unwrap()).unwrap();
    let last = got.last().unwrap().seq;
    let (mut client, ready) = daemon.phone.follow(&session, Some(last)).await;
    assert_eq!(ready["running"], false);
    let rest = client.frames_until("pilot_session_stopped").await;
    let kinds: Vec<_> = rest.iter().map(|f| f.kind.as_str()).collect();
    assert_eq!(kinds, ["pilot_turn_lost", "pilot_session_stopped"]);
    assert!(rest[1].text.contains(r#""requested":false"#));
    got.extend(rest);
    same(&got, &on_disk(&session));
    assert_eq!(client.ask("p-1", "go").await, "accepted");
    assert_eq!(client.ask("p-2", "go").await, "not_running");
    assert_eq!(daemon.received(), ["go"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_shows_nothing_that_is_not_on_disk() {
    let script = json!([[{ "say": "one" }, { "wait": 1 }, { "say": "two" }]]);
    let daemon = Daemon::new(script).await;
    let session = daemon.setup.start().await;
    let (mut client, _) = daemon.phone.follow(&session, None).await;
    client.say("p-1", "go").await;
    let mut got = client.frames_until("assistant").await;
    // With a second name the file is refused, as if the disk were full.
    let file = daemon.newest_file(&session);
    let link = daemon.setup.root.join("link");
    std::fs::hard_link(&file, &link).unwrap();
    assert_eq!(client.ask("p-2", "more").await, "busy");
    // Meanwhile Jack says the second text and ends its turn.
    client.no_frame_for(Duration::from_secs(2)).await;
    assert!(
        *session.in_turn().borrow(),
        "the end of the turn is not on disk"
    );
    assert_eq!(client.ask("p-2", "more").await, "busy");
    assert_eq!(client.ask("p-1", "go").await, "accepted");
    let (_, ready) = daemon.phone.follow(&session, None).await;
    assert_eq!(ready["seq"], got.last().unwrap().seq);
    assert_eq!(ready["running"], true);

    std::fs::remove_file(&link).unwrap();
    got.extend(client.frames_until("result").await);
    assert_eq!(count(&got, "assistant"), 2);
    assert_eq!(count(&got, "pilot_prompt"), 1);
    assert_eq!(numbers(&got), (1..=got.len() as u64).collect::<Vec<_>>());
    assert_eq!(client.ask("p-2", "more").await, "accepted");
    turn_is_over(&session).await;
    assert_eq!(daemon.received(), ["go", "more"]);

    // Stopping works without a disk too. What is missing is written when there is one again.
    std::fs::hard_link(&file, &link).unwrap();
    let end = daemon.setup.stop(&session).await.unwrap();
    assert!(end.asked && !end.in_turn);
    std::fs::remove_file(&link).unwrap();
    let (mut client, _) = daemon.phone.follow(&session, None).await;
    let all = client.frames_until("pilot_session_stopped").await;
    assert_eq!(count(&all, "pilot_turn_lost"), 0);
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_does_not_call_a_turn_lost_whose_answer_waits_for_the_disk() {
    let script = json!([[{ "say": "one" }, { "wait": 1 }, { "say": "two" }]]);
    let daemon = Daemon::new(script).await;
    let session = daemon.setup.start().await;
    let (mut client, _) = daemon.phone.follow(&session, None).await;
    client.say("p-1", "go").await;
    let mut got = client.frames_until("assistant").await;
    let link = daemon.setup.root.join("link");
    std::fs::hard_link(daemon.newest_file(&session), &link).unwrap();
    // Jack finishes its turn and ends. The daemon stops waiting for the disk before the disk is back.
    let end = daemon.setup.stop(&session).await.unwrap();
    assert!(end.status.unwrap().success());
    assert!(end.in_turn, "the answer is not on disk yet");
    std::fs::remove_file(&link).unwrap();

    got.extend(client.frames_until("pilot_session_stopped").await);
    let kinds: Vec<_> = got.iter().rev().take(3).map(|f| f.kind.as_str()).collect();
    assert_eq!(kinds, ["pilot_session_stopped", "result", "assistant"]);
    assert_eq!(count(&got, "pilot_turn_lost"), 0);
    same(&got, &on_disk(&session));
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_a_prompt_without_an_audit_entry_does_not_run() {
    let daemon = Daemon::new(json!([])).await;
    let session = daemon.setup.start().await;
    let (mut client, _) = daemon.phone.follow(&session, None).await;
    let link = daemon.setup.root.join("link");
    std::fs::hard_link(daemon.setup.root.join("state/audit.log"), &link).unwrap();
    for id in ["p-1", "p-1", "p-2"] {
        assert_eq!(client.ask(id, "go").await, "busy");
    }
    // The log has the first text, and Jack must not get another one.
    assert_eq!(client.ask("p-1", "something else").await, "bad_frame");
    assert!(!*session.in_turn().borrow());
    assert_eq!(daemon.received(), [""; 0]);
    std::fs::remove_file(&link).unwrap();
    // The same id again is a second try, and a third one is not.
    for _ in 0..2 {
        assert_eq!(client.ask("p-1", "go").await, "accepted");
    }
    turn_is_over(&session).await;
    assert_eq!(daemon.received(), ["go"]);
    assert_eq!(daemon.audited("prompt").len(), 1);

    // Jack never got the other one, and the log says so at the end.
    assert!(daemon.setup.stop(&session).await.unwrap().in_turn);
    let (mut client, _) = daemon.phone.follow(&session, None).await;
    let all = client.frames_until("pilot_session_stopped").await;
    assert_eq!(count(&all, "pilot_prompt"), 2);
    assert_eq!(count(&all, "pilot_turn_lost"), 1);
    assert_eq!(client.ask("p-2", "go").await, "not_running");
}

#[tokio::test(flavor = "multi_thread")]
async fn replay_answers_every_message_once() {
    // Without a line to Jack, an interrupt during a turn is refused.
    let daemon = Daemon::new(json!({ "first": [[{ "wait": 1 }]], "bridge": false })).await;
    let session = daemon.setup.start().await;
    let id = session.id().to_string();
    let hello = |proto: u8| json!({ "type": "hello", "proto": proto, "client": DEVICE });
    let mut wrong_cursor = hello(1);
    wrong_cursor["from_seq"] = "7".into();
    let unknown = "00000000-0000-4000-8000-000000000000";
    for (session, first, code) in [
        (
            id.as_str(),
            json!({ "type": "say", "id": "p-1", "text": "go" }),
            "bad_frame",
        ),
        (&id, json!({ "type": "later" }), "bad_frame"),
        (&id, wrong_cursor, "bad_frame"),
        (&id, hello(2), "proto_mismatch"),
        // The version counts before the session.
        (unknown, hello(2), "proto_mismatch"),
        (unknown, hello(1), "no_such_session"),
        (&id.to_uppercase(), hello(1), "no_such_session"),
        ("s-0001", hello(1), "no_such_session"),
    ] {
        let mut client = daemon.phone.open(session).await;
        client.send(&first).await;
        let error = client.json().await;
        assert_eq!(
            (&error["type"], &error["code"]),
            (&"error".into(), &code.into())
        );
        assert_eq!(client.next().await, None);
    }

    let (mut client, _) = daemon.phone.follow(&session, None).await;
    let long = "x".repeat(129);
    let reply =
        json!({ "type": "permission_reply", "request_id": "r", "decision": "allow", "id": "a" });
    let answers = json!({ "type": "question_reply", "request_id": "r", "declined": true, "answers": {}, "id": "b" });
    let interrupt = json!({ "type": "interrupt", "id": "i" });
    for (message, reference, code) in [
        // Nothing comes for the first one.
        (json!({ "type": "later", "id": "x" }), None, None),
        (json!([]), None, Some("bad_frame")),
        (hello(1), None, Some("bad_frame")),
        (
            json!({ "type": "say", "id": "p-1" }),
            Some("p-1"),
            Some("bad_frame"),
        ),
        (
            json!({ "type": "say", "id": "p-1", "text": " \n" }),
            Some("p-1"),
            Some("bad_frame"),
        ),
        (
            json!({ "type": "say", "id": "", "text": "go" }),
            Some(""),
            Some("bad_frame"),
        ),
        (
            json!({ "type": "say", "id": "a\nb", "text": "go" }),
            Some("a\nb"),
            Some("bad_frame"),
        ),
        (
            json!({ "type": "say", "id": long, "text": "go" }),
            Some(long.as_str()),
            Some("bad_frame"),
        ),
        (reply, Some("a"), Some("not_pending")),
        (answers, Some("b"), Some("not_pending")),
        (interrupt.clone(), Some("i"), None),
        (
            json!({ "type": "say", "id": "p-1", "text": "go" }),
            Some("p-1"),
            None,
        ),
        (interrupt.clone(), Some("i"), Some("busy")),
    ] {
        client.send(&message).await;
        if message["type"] == "later" {
            continue;
        }
        let answer = loop {
            let answer = client.json().await;
            if answer["type"] != "frame" {
                break answer;
            }
        };
        let kind = if code.is_some() { "error" } else { "accepted" };
        assert_eq!(answer["type"], kind, "{message}: {answer}");
        assert_eq!(
            answer.get("ref").and_then(Value::as_str),
            reference,
            "{message}"
        );
        assert_eq!(
            answer.get("code").and_then(Value::as_str),
            code,
            "{message}"
        );
        assert!(!answer["message"].to_string().contains('/'));
    }
    turn_is_over(&session).await;
    assert_eq!(daemon.received(), ["go"]);
    daemon.setup.stop(&session).await.unwrap();
    client.send(&interrupt).await;
    assert_eq!(client.answer("i").await["code"], "not_running");
}

/// A resume that stops in the gap between its message to the clients and the place of the new Jack.
struct InGap {
    gap: Arc<super::manager::Gap>,
    resumed: tokio::task::JoinHandle<Result<Arc<Session>, super::Error>>,
}

impl Drop for InGap {
    /// Also if the test fails, or it would wait for the resume for ever.
    fn drop(&mut self) {
        self.gap.open.notify_one();
    }
}

/// Resumes a session as a person at this Mac.
fn resume(
    setup: &Setup,
    id: uuid::Uuid,
) -> impl std::future::Future<Output = Result<Arc<Session>, Error>> {
    let (manager, audit) = (setup.manager.clone(), setup.state.audit());
    let record = move |session: &Session| {
        let id = session.id().to_string();
        let session = super::tests::named(&id);
        let action = crate::audit::Action::Resumed { session };
        Ok(audit
            .record(crate::audit::Who::ThisMachine, action)
            .unwrap())
    };
    async move { manager.resume(id, record).await }
}

#[tokio::test(flavor = "multi_thread")]
async fn contract_a_refused_resume_leaves_the_session_as_it_was() {
    let times = Times {
        first: Duration::from_secs(10),
        ..TIMES
    };
    let daemon = Daemon::open(Setup::new(json!([]), times), None).await;
    let session = daemon.setup.start().await;
    let (mut client, _) = daemon.phone.follow(&session, None).await;
    assert_eq!(client.ask("p-1", "Fix the login").await, "accepted");
    turn_is_over(&session).await;
    daemon.setup.stop(&session).await.unwrap();
    let mut all = on_disk(&session);
    let id = session.id();
    drop(session);
    let dir = daemon
        .setup
        .root
        .join("state/sessions")
        .join(id.to_string());
    let files = || {
        let files = std::fs::read_dir(&dir).unwrap().map(|e| e.unwrap().path());
        // The note says which Jack was the last, and that is another one now.
        let files = files.filter(|f| !f.ends_with("jack.json"));
        let mut files: Vec<_> = files
            .map(|f| (f.clone(), std::fs::read(f).unwrap()))
            .collect();
        files.sort();
        files
    };
    let before = files();
    let plays = |script: Value| {
        std::fs::write(daemon.setup.root.join("script.json"), script.to_string()).unwrap();
    };

    let other = json!({ "session_id": null, "jack_code_version": "jack 9.0.0" });
    let expected = [
        (other, unsupported("jack 9.0.0")),
        (json!(false), SILENT.into()),
    ];
    for (init, text) in expected {
        let silent = init == json!(false);
        plays(begins_with(&init));
        let ran = jacks(&daemon.setup).len();
        let resumed = tokio::spawn(resume(&daemon.setup, id));
        if silent {
            // Jack runs, and nobody knows yet whether it can be used.
            within(async {
                while jacks(&daemon.setup).len() == ran {
                    sleep(Duration::from_millis(5)).await;
                }
            })
            .await;
            assert_eq!(client.ask("p-2", "Too early").await, "not_running");
            assert!(!resumed.is_finished());
        }
        let refused = within(resumed).await.unwrap().map(|_| ()).unwrap_err();
        assert_eq!(refused.to_string(), text);
        let jacks = jacks(&daemon.setup);
        assert_eq!(jacks.len(), ran + 1);
        assert!(!runs(jacks[ran]));
        assert_eq!(client.ask("p-2", "Too late").await, "not_running");
        assert!(files() == before, "the session has changed");
    }

    // With a Jack that it knows, the session goes on, and nobody has missed a number.
    plays(json!([]));
    let session = within(resume(&daemon.setup, id)).await.unwrap();
    assert_eq!(client.ask("p-2", "Go on").await, "accepted");
    turn_is_over(&session).await;
    assert_eq!(daemon.received(), ["Fix the login", "Go on"]);
    let more = on_disk(&session).split_off(all.len());
    assert_eq!(more[0]["seq"], all.len() + 1);
    assert_eq!(more[0]["msg"]["type"], "pilot_session_started");
    all.extend(more);
    let (mut late, _) = daemon.phone.follow(&session, None).await;
    let mut got = Vec::new();
    while got.len() < all.len() {
        got.push(late.frame().await.unwrap());
    }
    same(&got, &all);
    daemon.setup.stop(&session).await.unwrap();
}

/// A session that has ended after one prompt, a client that follows it, and its resume.
async fn resume_in_gap(daemon: &Daemon) -> (Client, InGap) {
    let session = daemon.setup.start().await;
    let (mut client, _) = daemon.phone.follow(&session, None).await;
    assert_eq!(client.ask("p-1", "Fix the login").await, "accepted");
    turn_is_over(&session).await;
    daemon.setup.stop(&session).await.unwrap();
    client.frames_until("pilot_session_stopped").await;
    assert_eq!(client.ask("p-2", "Too late").await, "not_running");
    let gap = daemon.setup.manager.hold_gap();
    let resumed = tokio::spawn(resume(&daemon.setup, session.id()));
    let resuming = InGap { gap, resumed };
    client.frames_until("pilot_session_started").await;
    (client, resuming)
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_takes_a_prompt_as_soon_as_it_is_announced() {
    let daemon = Daemon::new(json!([])).await;
    let (mut client, mut resuming) = resume_in_gap(&daemon).await;
    client.say("p-3", "Go on").await;
    tokio::select! {
        answer = client.answer("p-3") => panic!("answered too early: {answer}"),
        () = resuming.gap.reached.notified() => {}
    }
    assert!(!resuming.resumed.is_finished());
    resuming.gap.open.notify_one();
    let answer = client.answer("p-3").await;
    assert_eq!(answer, json!({ "type": "accepted", "ref": "p-3" }));
    let session = within(&mut resuming.resumed).await.unwrap().unwrap();
    // The same prompt again does not run again.
    assert_eq!(client.ask("p-3", "Go on").await, "accepted");
    turn_is_over(&session).await;
    assert_eq!(daemon.received(), ["Fix the login", "Go on"]);
    let prompts = on_disk(&session);
    let prompts = prompts
        .iter()
        .filter(|f| f["msg"]["type"] == "pilot_prompt");
    assert_eq!(prompts.count(), 2);
    daemon.setup.stop(&session).await.unwrap();
}

#[tokio::test(flavor = "multi_thread")]
async fn resume_refuses_a_prompt_if_the_announced_jack_is_gone() {
    let daemon = Daemon::new(json!([])).await;
    let (mut client, mut resuming) = resume_in_gap(&daemon).await;
    client.frames_until("system").await;
    let started = std::fs::read_to_string(daemon.setup.root.join("started")).unwrap();
    let jack: Value = serde_json::from_str(started.lines().last().unwrap()).unwrap();
    // SAFETY: only sends a signal, to a Jack that this test has started.
    let killed = unsafe { libc::kill(jack["pid"].as_i64().unwrap() as i32, libc::SIGKILL) };
    assert_eq!(killed, 0);
    client.frames_until("pilot_session_stopped").await;
    // The gap is still there, and the answer does not wait for its end.
    assert_eq!(client.ask("p-3", "Go on").await, "not_running");
    assert!(!resuming.resumed.is_finished());
    resuming.gap.open.notify_one();
    within(&mut resuming.resumed).await.unwrap().unwrap();
    assert_eq!(client.ask("p-3", "Go on").await, "not_running");
    assert_eq!(daemon.received(), ["Fix the login"]);
}
