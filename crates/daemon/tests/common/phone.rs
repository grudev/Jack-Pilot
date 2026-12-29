//! A paired device that is no terminal: it can interrupt, and answer what Jack asks.

use std::sync::Arc;

use futures_util::{SinkExt, StreamExt};
use jack_pilot::devices::Device;
use jack_pilot::state::State;
use jack_pilot_proto::tls::client_config;
use jack_pilot_proto::Identity;
use rustls::pki_types::ServerName;
use serde_json::{json, Value};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{client_async, WebSocketStream};

use super::{Setup, DEVICE, PATIENCE};

impl Setup {
    /// Makes the daemon trust a new device with each of these names. It starts anew for that.
    pub fn trust(&mut self, names: &[&str]) -> Vec<Identity> {
        self.kill_daemon();
        let state = State::open(&self.root.join("state")).unwrap();
        let add = |name: &&str| {
            let key = Identity::generate().unwrap();
            let device = Device::new(key.fingerprint, (*name).into(), "alex".into());
            state.devices().add(device).unwrap();
            key
        };
        let keys = names.iter().map(add).collect();
        drop(state);
        self.start_daemon();
        keys
    }
}

/// A connection of a paired device.
pub struct Phone {
    socket: WebSocketStream<TlsStream<TcpStream>>,
    /// The answer to its hello.
    pub ready: Value,
    /// All messages of the session that came.
    pub frames: Vec<Value>,
    /// Answers of the daemon that nobody has waited for yet.
    outcomes: Vec<Value>,
    asked: usize,
}

impl Phone {
    /// Follows a session from its beginning, with the key of the terminal client.
    pub async fn follow(setup: &Setup, session: &str) -> Self {
        let key = Identity::load_or_create(&setup.client_dir()).unwrap();
        Self::follow_as(setup, &key, session).await
    }

    pub async fn follow_as(setup: &Setup, key: &Identity, session: &str) -> Self {
        Self::follow_from(setup, key, session, 0).await
    }

    /// Without the messages up to this number.
    pub async fn follow_from(setup: &Setup, key: &Identity, session: &str, from: u64) -> Self {
        let mut phone = Self::connect(setup, key, &format!("session/{session}")).await;
        let hello = json!({ "type": "hello", "proto": 1, "client": DEVICE, "from_seq": from });
        phone.send(&hello).await;
        phone.ready = phone.next().await;
        assert_eq!(phone.ready["type"], "ready", "{}", phone.ready);
        phone
    }

    /// The control connection. Its requests are for [`Phone::requests`].
    pub async fn control(setup: &Setup, key: &Identity) -> Self {
        Self::control_after(setup, key, None).await
    }

    /// The same, with the last event that it has, if it knows of events.
    pub async fn control_after(setup: &Setup, key: &Identity, last: Option<u64>) -> Self {
        let mut phone = Self::connect(setup, key, "control").await;
        let mut hello = json!({ "type": "hello", "proto": 1, "client": DEVICE });
        if let Some(last) = last {
            hello["last_event"] = last.into();
        }
        phone.send(&hello).await;
        phone.ready = phone.next().await;
        assert_eq!(phone.ready["type"], "ready", "{}", phone.ready);
        assert_eq!(phone.next().await["event"], "addresses");
        phone
    }

    async fn connect(setup: &Setup, key: &Identity, path: &str) -> Self {
        let daemon = setup.daemon_identity().fingerprint;
        let connect = async {
            let config = client_config(key, daemon).unwrap();
            let tcp = TcpStream::connect(setup.daemon_addr()).await.unwrap();
            let name = ServerName::try_from("jack-pilot").unwrap();
            let connector = TlsConnector::from(Arc::clone(&config));
            let tls = connector.connect(name, tcp).await.unwrap();
            let request = format!("ws://jack-pilot/{path}");
            client_async(request, tls).await.unwrap().0
        };
        Self {
            socket: timeout(PATIENCE, connect).await.unwrap(),
            ready: Value::Null,
            frames: Vec::new(),
            outcomes: Vec::new(),
            asked: 0,
        }
    }

    /// The requests that were open when it connected.
    pub fn pending(&self) -> Vec<Value> {
        let pending = self.ready.get("pending").map(|all| all.as_array().unwrap());
        pending.cloned().unwrap_or_default()
    }

    /// What a client gets that comes only now.
    pub async fn follow_all(setup: &Setup, session: &str) -> Vec<Value> {
        let mut late = Self::follow(setup, session).await;
        let count = setup.log(session).len();
        late.until_frames(count, |_| true).await;
        late.frames
    }

    pub async fn send(&mut self, message: &Value) {
        self.send_text(message.to_string()).await;
    }

    pub async fn send_text(&mut self, message: String) {
        self.socket.send(Message::text(message)).await.unwrap();
    }

    /// `None` if the daemon has closed the connection.
    async fn receive(&mut self) -> Option<Value> {
        let next = async {
            loop {
                match self.socket.next().await {
                    Some(Ok(Message::Text(text))) => {
                        return Some(serde_json::from_str(&text).unwrap())
                    }
                    Some(Ok(Message::Ping(_))) => {}
                    Some(Ok(Message::Close(_)) | Err(_)) | None => return None,
                    other => panic!("expected a message, got {other:?}"),
                }
            }
        };
        timeout(PATIENCE, next).await.expect("no message came")
    }

    async fn next(&mut self) -> Value {
        self.receive().await.expect("the connection is closed")
    }

    /// Waits until the daemon closes the connection.
    pub async fn until_closed(&mut self) {
        while let Some(message) = self.receive().await {
            self.keep(message);
        }
    }

    fn keep(&mut self, message: Value) {
        // Each message of the session has a number, and an answer to the client has none.
        let kept = if message["seq"].is_u64() {
            &mut self.frames
        } else {
            &mut self.outcomes
        };
        kept.push(message);
    }

    /// Sends a message with an id of its own, which it returns. No other connection has the same: a prompt runs
    /// once for each id.
    pub async fn begin(&mut self, mut message: Value) -> String {
        let id = uuid::Uuid::new_v4().to_string();
        message["id"] = id.clone().into();
        self.send(&message).await;
        id
    }

    /// The answer to the message with this id.
    pub async fn outcome(&mut self, id: &str) -> Value {
        loop {
            let known = self.outcomes.iter().position(|answer| answer["ref"] == id);
            if let Some(known) = known {
                let mut answer = self.outcomes.remove(known);
                answer.as_object_mut().unwrap().remove("ref");
                return answer;
            }
            let message = self.next().await;
            self.keep(message);
        }
    }

    /// Whether the daemon has answered this message by now, as far as it was read.
    pub fn has_outcome(&self, id: &str) -> bool {
        self.outcomes.iter().any(|answer| answer["ref"] == id)
    }

    /// The next error about a message that the daemon could not read.
    pub async fn until_refused(&mut self) -> Value {
        loop {
            let is_it = |answer: &Value| answer["code"] == "bad_frame";
            if let Some(refused) = self.outcomes.iter().position(is_it) {
                return self.outcomes.remove(refused);
            }
            let message = self.next().await;
            self.keep(message);
        }
    }

    pub async fn ask(&mut self, message: Value) -> Value {
        let id = self.begin(message).await;
        self.outcome(&id).await
    }

    /// A request on the control connection, and its reply.
    pub async fn requests(&mut self, mut request: Value) -> Value {
        self.asked += 1;
        request["id"] = self.asked.into();
        self.send(&request).await;
        loop {
            let reply = self.next().await;
            if reply["id"] == self.asked {
                return reply;
            }
        }
    }

    /// The next event about a session on the control connection.
    pub async fn attention(&mut self) -> Value {
        loop {
            let event = self.next().await;
            if event["event"] == "attention" {
                return event;
            }
        }
    }

    /// The next event about a new device on the control connection.
    pub async fn paired(&mut self) -> Value {
        loop {
            let event = self.next().await;
            if event["event"] == "device_paired" {
                return event;
            }
        }
    }

    /// What the daemon has sent by itself on the control connection before it answers a request.
    pub async fn events_until_a_reply(&mut self) -> Vec<Value> {
        self.asked += 1;
        self.send(&json!({ "op": "list_projects", "id": self.asked }))
            .await;
        let mut events = Vec::new();
        loop {
            let message = self.next().await;
            if message["id"] == self.asked {
                return events;
            }
            events.push(message);
        }
    }

    pub async fn says(&mut self, text: &str) {
        let answer = self.ask(json!({ "type": "say", "text": text })).await;
        assert_eq!(answer, accepted());
    }

    pub async fn interrupts(&mut self) -> Value {
        self.ask(json!({ "type": "interrupt" })).await
    }

    /// Sends an interrupt, and waits until so many have come to Jack since its start. Returns the id of this one.
    pub async fn stops(&mut self, setup: &Setup, count: usize) -> String {
        let id = self.begin(json!({ "type": "interrupt" })).await;
        setup.until_asked_to_stop(count);
        id
    }

    /// Waits until so many messages of Jack or the daemon are like this.
    pub async fn until(&mut self, count: usize, is: impl Fn(&Value) -> bool) {
        self.until_frames(count, |frame| frame["type"] == "frame" && is(&frame["msg"]))
            .await;
    }

    /// Waits until so many messages of the session are like this, and returns the last of them.
    pub async fn until_frames(&mut self, count: usize, is: impl Fn(&Value) -> bool) -> Value {
        loop {
            let mut found = self.frames.iter().filter(|frame| is(frame));
            if count == 0 {
                return Value::Null;
            }
            if let Some(last) = found.nth(count - 1) {
                return last.clone();
            }
            let message = self.next().await;
            self.keep(message);
        }
    }

    /// Waits for the text, which Jack says in the middle of a turn.
    pub async fn until_said(&mut self, text: &str) {
        self.until(1, |msg| msg["message"]["content"][0]["text"] == text)
            .await;
    }

    pub async fn until_turns(&mut self, count: usize) {
        self.until(count, |msg| msg["type"] == "result").await;
    }

    /// Waits for the request with this number, counted from 1.
    pub async fn request(&mut self, number: usize) -> Value {
        self.until_frames(number, is_request).await
    }

    /// Waits for the end of this request.
    pub async fn resolved(&mut self, request: &Value) -> Value {
        let is_end = |frame: &Value| {
            let kind = frame["type"].as_str().unwrap();
            kind.ends_with("_resolved") && frame["request_id"] == request["request_id"]
        };
        self.until_frames(1, is_end).await
    }

    /// Answers a request, and returns what the daemon says to it.
    pub async fn decides(&mut self, request: &Value, decision: &str) -> Value {
        self.ask(reply(request, decision)).await
    }

    /// `None` declines.
    pub async fn chooses(&mut self, request: &Value, answers: Option<Value>) -> Value {
        self.ask(choice(request, answers)).await
    }
}

pub fn is_request(frame: &Value) -> bool {
    frame["type"].as_str().unwrap().ends_with("_request")
}

/// The answer to a permission request, still without an id.
pub fn reply(request: &Value, decision: &str) -> Value {
    let id = &request["request_id"];
    json!({ "type": "permission_reply", "request_id": id, "decision": decision })
}

/// The answer to a question, still without an id. `None` declines.
pub fn choice(request: &Value, answers: Option<Value>) -> Value {
    let (id, declined) = (&request["request_id"], answers.is_none());
    let answers = answers.unwrap_or(json!({}));
    json!({ "type": "question_reply", "request_id": id, "declined": declined, "answers": answers })
}

pub fn accepted() -> Value {
    json!({ "type": "accepted" })
}
