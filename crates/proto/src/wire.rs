//! Messages. Session frames keep the names and shape of Jack's `herdr-agent-stream/1`.
//!
//! Each WebSocket text message is one JSON object. There are three kinds of connection, and the path
//! of the WebSocket request chooses the kind: see [`path`]. The daemon refuses any other path during
//! the handshake, with HTTP 404.
//!
//! **Pairing**, on its own port, for a device that is not trusted yet:
//! 1. client: [`PairRequest`], the only message it sends;
//! 2. daemon: [`PairReply::Confirming`] while a person decides on the machine;
//! 3. daemon: [`PairReply::Paired`] or [`PairReply::Refused`], then it closes. `Refused` can also
//!    come straight away, for example for another `proto`.
//!
//! **Control**, for everything that is not inside one session:
//! 1. client: [`ControlHello`];
//! 2. daemon: [`ControlLink::Ready`];
//! 3. daemon: [`ControlEvent::Addresses`];
//! 4. client: any number of [`ControlRequest`]s. The daemon answers each with one [`ControlReply`]
//!    that has the same `id`, not always in order. A [`ControlEvent`] can come at any time.
//!
//! **Session**, one for each session the client follows:
//! 1. client: [`ClientFrame::Hello`];
//! 2. daemon: [`AgentFrame::Ready`];
//! 3. daemon: [`AgentFrame::Frame`]s, first the replayed ones, then live. Meanwhile the client can
//!    send [`ClientFrame::Say`] and [`ClientFrame::Interrupt`].
//!
//! The path names the session, not a message. If there is no such session, the daemon still completes
//! the handshake and reads the hello, so that the client gets a reason and not just a failed connect.
//!
//! **Errors that close the connection.** On control and session connections the daemon sends these in
//! place of `Ready`, and closes:
//! - [`error_code::BAD_FRAME`], when the first message is not a valid hello;
//! - [`error_code::PROTO_MISMATCH`], for a hello with another `proto`. So that this always works,
//!   `type`, `proto` and `client` in a hello mean the same in every version;
//! - [`error_code::NO_SUCH_SESSION`], on a session connection, checked after `proto`.
//!
//! [`error_code::TOO_LARGE`] closes the connection at any time.
//!
//! **Any other error leaves the connection open**, also `BAD_FRAME` for a later message. On control,
//! an error that belongs to a request is a [`ControlResult::Error`] with its `id`, whatever the code.
//! If no `id` could be read, it is a [`ControlLink::Error`].
//!
//! **Rules for all messages:**
//! - Receivers read messages as [`Incoming`], and ignore types and fields they do not know.
//! - `id` numbers, `seq` and `ts` stay below 2^53, so that every JSON reader can hold them exactly.
//! - Senders never repeat a key in an object. A receiver takes the last one or refuses the message.
//! - The size limits, [`crate::MAX_CLIENT_FRAME`] and [`crate::MAX_DAEMON_FRAME`], apply to the raw
//!   message, before it is decoded.

use std::fmt;
use std::net::IpAddr;

use serde::de::{DeserializeOwned, Error as _};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

/// Paths of the WebSocket request.
pub mod path {
    /// On the pairing port. The other paths are on the main port.
    pub const PAIR: &str = "/pair";
    pub const CONTROL: &str = "/control";
    const SESSION: &str = "/session/";

    pub fn session(id: &str) -> String {
        format!("{SESSION}{id}")
    }

    /// The session id in a path. `None` if it is another path, or if the id has anything but ASCII
    /// letters, digits, `-` and `_`: no real id does, and so nothing in a path is ever escaped.
    pub fn session_id(path: &str) -> Option<&str> {
        let id = path.strip_prefix(SESSION)?;
        let plain = |b: u8| b.is_ascii_alphanumeric() || b == b'-' || b == b'_';
        (!id.is_empty() && id.bytes().all(plain)).then_some(id)
    }
}

/// Values of `code` in an error. The list is open: treat an unknown code as a plain failure and show
/// the message.
pub mod error_code {
    /// The other side speaks another protocol version. The connection closes.
    pub const PROTO_MISMATCH: &str = "proto_mismatch";
    /// Not JSON, or a known type with missing or wrong fields. The connection closes only if it was
    /// the first message.
    pub const BAD_FRAME: &str = "bad_frame";
    /// Over the size limit. The connection closes.
    pub const TOO_LARGE: &str = "too_large";
    /// A control request with an `op` this daemon does not know.
    pub const UNKNOWN_OP: &str = "unknown_op";
    pub const NO_SUCH_PROJECT: &str = "no_such_project";
    /// A session connection closes. In a control reply it only fails the request.
    pub const NO_SUCH_SESSION: &str = "no_such_session";
    /// The session exists, but its Jack process does not run. Resume it first.
    pub const NOT_RUNNING: &str = "not_running";
    /// The session cannot do this now, for example because it is still stopping. Try again later.
    pub const BUSY: &str = "busy";
}

/// The fields that can name a message's type, each with the names this build knows.
pub type Tags = &'static [(&'static str, &'static [&'static str])];

/// A message family whose JSON names its own type.
pub trait Tagged: DeserializeOwned {
    const TAGS: Tags;
}

/// A message as it arrives. A newer peer may send types this build does not know, and that must not
/// break the connection. A known type with wrong fields is still an error.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(untagged)]
pub enum Incoming<T> {
    Known(T),
    /// Ignore it, except on a control connection: see [`Incoming::unknown_id`].
    Unknown(Map<String, Value>),
}

/// The field that names the type of this message, the name in it, and the names known there.
fn tag<T: Tagged>(
    raw: &Map<String, Value>,
) -> Option<(&'static str, &str, &'static [&'static str])> {
    T::TAGS
        .iter()
        .find_map(|(key, known)| Some((*key, raw.get(*key)?.as_str()?, *known)))
}

impl<T: Tagged> Incoming<T> {
    /// The request `id` in a control message with an unknown `op` or `result`. The daemon answers
    /// that id with [`error_code::UNKNOWN_OP`]; a client gives up on the request that has it. A
    /// request without an id is a [`error_code::BAD_FRAME`].
    ///
    /// An `id` in any other unknown message is not a request's, and there is none to report.
    pub fn unknown_id(&self) -> Option<u64> {
        let Self::Unknown(raw) = self else {
            return None;
        };
        match tag::<T>(raw)? {
            ("op" | "result", ..) => raw.get("id")?.as_u64(),
            _ => None,
        }
    }
}

impl<'de, T: Tagged> Deserialize<'de> for Incoming<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = Map::deserialize(deserializer)?;
        if tag::<T>(&raw).is_some_and(|(_, name, known)| !known.contains(&name)) {
            return Ok(Self::Unknown(raw));
        }
        T::deserialize(Value::Object(raw))
            .map(Self::Known)
            .map_err(D::Error::custom)
    }
}

/// First message on the pairing port.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PairRequest {
    pub proto: u8,
    /// Base64url of the secret in the pairing code.
    pub secret: String,
    pub device_name: String,
}

// The secret stays out of debug output.
impl fmt::Debug for PairRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "PairRequest({}, {:?})", self.proto, self.device_name)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PairReply {
    /// The code was right; a person now has to confirm on the machine.
    Confirming,
    Paired {
        daemon_name: String,
    },
    Refused {
        reason: String,
    },
}

impl Tagged for PairReply {
    const TAGS: Tags = &[("type", &["confirming", "paired", "refused"])];
}

/// First message on a control connection. The same shape as [`ClientFrame::Hello`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlHello {
    Hello { proto: u8, client: String },
}

/// Client to daemon, on a control connection, after the hello.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlRequest {
    pub id: u64,
    #[serde(flatten)]
    pub op: ControlOp,
}

impl Tagged for ControlRequest {
    const TAGS: Tags = &[(
        "op",
        &[
            "list_projects",
            "list_sessions",
            "start_session",
            "rename_session",
            "stop_session",
            "resume_session",
        ],
    )];
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum ControlOp {
    ListProjects,
    ListSessions,
    /// Without a name, the daemon picks a short id that says nothing about the work.
    StartSession {
        project: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name: Option<String>,
    },
    RenameSession {
        session: String,
        name: String,
    },
    StopSession {
        session: String,
    },
    /// Start Jack again for a stopped session. A session that already runs is left as it is.
    ResumeSession {
        session: String,
    },
}

/// Daemon to client, on a control connection. Each kind names its type in a field of its own, so an
/// event can never be taken for a reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ControlMessage {
    /// Has `type`.
    Link(ControlLink),
    /// Has `result`, and the `id` of the request.
    Reply(ControlReply),
    /// Has `event`.
    Event(ControlEvent),
}

impl Tagged for ControlMessage {
    const TAGS: Tags = &[
        ("type", &["ready", "error"]),
        (
            "result",
            &[
                "projects", "sessions", "started", "resumed", "renamed", "stopped", "error",
            ],
        ),
        ("event", &["addresses"]),
    ];
}

/// About the control connection itself, not about one request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlLink {
    /// The answer to the hello.
    Ready { proto: u8 },
    /// See [`error_code`]. For a request that failed, the daemon sends [`ControlResult::Error`].
    Error { code: String, message: String },
}

/// Something the daemon tells the client without being asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ControlEvent {
    /// All private addresses the daemon listens on now. Sent when the connection opens and each time
    /// the list changes, so a phone paired on the LAN learns the VPN address without pairing again.
    /// A client ignores addresses in it that are not private.
    Addresses { addrs: Vec<IpAddr> },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlReply {
    /// The request this answers.
    pub id: u64,
    #[serde(flatten)]
    pub result: ControlResult,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum ControlResult {
    Projects {
        projects: Vec<String>,
    },
    Sessions {
        sessions: Vec<SessionInfo>,
    },
    Started {
        session: SessionInfo,
    },
    Resumed {
        session: SessionInfo,
    },
    Renamed {
        session: SessionInfo,
    },
    Stopped,
    /// See [`error_code`].
    Error {
        code: String,
        message: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionInfo {
    pub session: String,
    /// Shown in the app and at the start of every notification, including on the lock screen.
    pub name: String,
    pub project: String,
    /// Milliseconds since the Unix epoch.
    pub started_at: u64,
    pub running: bool,
    /// Sequence number of the newest frame.
    pub seq: u64,
}

/// Client to daemon, on a session connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientFrame {
    /// Must come first. With `from_seq`, frames after that number are replayed. Without it, the daemon
    /// replays everything it still holds. Either way it then goes live. Sequence numbers start at 1,
    /// so `from_seq: 0` is the same as none. In both cases an `oldest_seq` above 1 in the answer
    /// means that older history is gone.
    Hello {
        proto: u8,
        client: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_seq: Option<u64>,
    },
    /// A prompt. Sending the same `id` again is safe: it runs once.
    Say { id: String, text: String },
    /// Stop the current turn.
    Interrupt { id: String },
}

impl Tagged for ClientFrame {
    const TAGS: Tags = &[("type", &["hello", "say", "interrupt"])];
}

/// Daemon to client, on a session connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum AgentFrame {
    Ready {
        proto: u8,
        session: String,
        /// Newest sequence number. Not a cursor.
        seq: u64,
        /// Oldest frame still held. If it is past the client's cursor + 1, history was dropped.
        oldest_seq: u64,
        running: bool,
    },
    Frame {
        seq: u64,
        ts: u64,
        /// The device that sent a prompt; absent for Jack's own output.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<String>,
        /// One whole `stream-json` message from Jack, or a [`PilotMessage`].
        msg: Value,
    },
    /// The prompt with this id was handed to Jack, now or earlier.
    Accepted {
        #[serde(rename = "ref")]
        reference: String,
    },
    /// See [`error_code`]. `ref` is the `id` of the message that failed, when there is one.
    Error {
        code: String,
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        message: String,
    },
}

impl Tagged for AgentFrame {
    const TAGS: Tags = &[("type", &["ready", "frame", "accepted", "error"])];
}

/// The daemon's own messages in a session's history. They travel as `msg` in [`AgentFrame::Frame`],
/// in Jack's style, so a replay shows them in the right place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PilotMessage {
    /// A device sent this prompt. The frame's `author` says which one; `id` is from its `Say`.
    #[serde(rename = "pilot_prompt")]
    Prompt { id: String, text: String },
    /// Jack ended in the middle of a turn, and the rest of that turn will never come.
    #[serde(rename = "pilot_turn_lost")]
    TurnLost,
    /// Jack runs now. `resumed` is false only the first time.
    #[serde(rename = "pilot_session_started")]
    SessionStarted { resumed: bool },
    /// Jack no longer runs. `requested` is false when it ended by itself.
    #[serde(rename = "pilot_session_stopped")]
    SessionStopped { requested: bool },
}

impl Tagged for PilotMessage {
    const TAGS: Tags = &[(
        "type",
        &[
            "pilot_prompt",
            "pilot_turn_lost",
            "pilot_session_started",
            "pilot_session_stopped",
        ],
    )];
}

impl PilotMessage {
    /// The value for `msg` in a frame.
    pub fn to_msg(&self) -> Value {
        serde_json::to_value(self).expect("strings and booleans always encode")
    }

    /// Reads `msg` from a frame. `None` means that the message is Jack's own.
    pub fn from_msg(msg: &Value) -> Option<serde_json::Result<Incoming<Self>>> {
        msg.get("type")?
            .as_str()?
            .starts_with("pilot_")
            .then(|| Incoming::deserialize(msg))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pair_request_debug_hides_the_secret() {
        let request = PairRequest {
            proto: 1,
            secret: "not-a-real-one".into(),
            device_name: "My Android".into(),
        };
        let debug = format!("{request:?}");
        assert!(debug.contains("My Android") && !debug.contains("not-a-real-one"));
    }

    #[test]
    fn known_types_with_wrong_fields_are_errors() {
        fn fails<T: Tagged>(json: &str) {
            assert!(
                serde_json::from_str::<Incoming<T>>(json).is_err(),
                "accepted {json}"
            );
        }
        fails::<PairReply>(r#"{"type":"paired"}"#);
        fails::<ControlRequest>(r#"{"id":1,"op":"stop_session"}"#);
        fails::<ControlRequest>(r#"{"op":"list_projects"}"#);
        fails::<ControlMessage>(r#"{"type":"ready"}"#);
        fails::<ControlMessage>(r#"{"result":"stopped"}"#);
        fails::<ControlMessage>(r#"{"event":"addresses","addrs":["shop-api"]}"#);
        fails::<ClientFrame>(r#"{"type":"say","id":"p1"}"#);
        fails::<AgentFrame>(r#"{"type":"accepted","ref":7}"#);

        // Without a type there is nothing to ignore.
        fails::<ClientFrame>(r#"{"id":"p1"}"#);
        fails::<ClientFrame>(r#"{"type":7}"#);
        fails::<ClientFrame>("[]");

        let bad = serde_json::json!({"type": "pilot_prompt", "id": "p1"});
        assert!(PilotMessage::from_msg(&bad).unwrap().is_err());
    }

    #[test]
    fn unknown_fields_are_ignored() {
        let json = r#"{"id":4,"op":"stop_session","session":"s1","later":true}"#;
        assert_eq!(
            serde_json::from_str::<Incoming<ControlRequest>>(json).unwrap(),
            Incoming::Known(ControlRequest {
                id: 4,
                op: ControlOp::StopSession {
                    session: "s1".into()
                },
            })
        );
    }

    #[test]
    fn unknown_control_messages_keep_their_id() {
        let request: Incoming<ControlRequest> =
            serde_json::from_str(r#"{"id":4,"op":"later"}"#).unwrap();
        assert_eq!(request.unknown_id(), Some(4));
        let reply: Incoming<ControlMessage> =
            serde_json::from_str(r#"{"id":5,"result":"later"}"#).unwrap();
        assert_eq!(reply.unknown_id(), Some(5));
        let event: Incoming<ControlMessage> = serde_json::from_str(r#"{"event":"later"}"#).unwrap();
        assert!(matches!(event, Incoming::Unknown(_)));
        assert_eq!(event.unknown_id(), None);
    }

    #[test]
    fn an_id_outside_requests_and_replies_is_not_a_request_id() {
        for json in [
            r#"{"event":"later","id":5}"#,
            r#"{"type":"later","id":5}"#,
            r#"{"type":"later","result":"later","id":5}"#,
        ] {
            let message: Incoming<ControlMessage> = serde_json::from_str(json).unwrap();
            assert!(matches!(message, Incoming::Unknown(_)), "{json}");
            assert_eq!(message.unknown_id(), None, "{json}");
        }
        let frame: Incoming<ClientFrame> =
            serde_json::from_str(r#"{"type":"later","op":"later","id":5}"#).unwrap();
        assert_eq!(frame.unknown_id(), None);
    }

    #[test]
    fn session_paths() {
        assert_eq!(path::session("s-0001"), "/session/s-0001");
        assert_eq!(path::session_id("/session/s-0001"), Some("s-0001"));
        assert_eq!(path::session_id(&path::session("A_9")), Some("A_9"));
        for other in [
            path::CONTROL,
            path::PAIR,
            "/",
            "/session",
            "/session/",
            "/session/a/b",
            "/session/..",
            "/session/a%2Fb",
            "/session/a?b",
            "/sessions/a",
            "session/a",
        ] {
            assert_eq!(path::session_id(other), None, "{other}");
        }
    }
}
