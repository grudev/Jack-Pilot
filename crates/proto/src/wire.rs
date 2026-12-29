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
//! 2. daemon: [`ControlLink::Ready`]. Its `push` says whether the daemon has a push server;
//! 3. daemon: [`ControlEvent::Addresses`], then a [`ControlEvent::DevicePaired`] for each device that was
//!    paired after this one and not long ago, and then each [`ControlEvent::Attention`] that the client
//!    missed, if its hello named the last one it has;
//! 4. client: any number of [`ControlRequest`]s. The daemon answers each with one [`ControlReply`]
//!    that has the same `id`, not always in order. A [`ControlEvent`] can come at any time. To
//!    [`ControlEvent::TestMessage`] and [`ControlEvent::TestNotification`] the client answers with
//!    the request [`ControlOp::ConfirmTest`], once it has shown them.
//!
//! **Push**, for a client that isn't connected: the daemon sends each new [`ControlEvent::Attention`] that is
//! not `handled` also through the owner's ntfy server, to each device that gave it an address with
//! [`ControlOp::RegisterPush`]. A push can be missing, and nothing is ever answered through it. The facts are
//! on the connection.
//!
//! **Session**, one for each session the client follows:
//! 1. client: [`ClientFrame::Hello`];
//! 2. daemon: [`AgentFrame::Ready`];
//! 3. daemon: the numbered messages, first the replayed ones, then live. These are
//!    [`AgentFrame::Frame`], the requests [`AgentFrame::PermissionRequest`] and
//!    [`AgentFrame::QuestionRequest`], and [`AgentFrame::PermissionResolved`] and
//!    [`AgentFrame::QuestionResolved`], which close them. They share one sequence of `seq`;
//! 4. client, at any time after `Ready`: [`ClientFrame::Say`], [`ClientFrame::Interrupt`],
//!    [`ClientFrame::PermissionReply`] and [`ClientFrame::QuestionReply`]. The daemon answers each
//!    with one [`AgentFrame::Accepted`] or one [`AgentFrame::Error`] that has its `id` in `ref`, not
//!    always in order.
//!
//! The path names the session, not a message. If there is no such session, the daemon still completes
//! the handshake and reads the hello, so that the client gets a reason and not just a failed connect.
//!
//! **Requests.** Jack waits for an answer to a request, without limit. The first answer that the
//! daemon takes counts, from whichever client. Then every client gets the `*_resolved` message, also
//! the one that answered, before or after its `Accepted`. A reply that comes too late gets
//! [`error_code::NOT_PENDING`] and changes nothing.
//! - A replayed request can be closed already. Open are only those in `pending` of `Ready`, and those
//!   with a `seq` above the one in `Ready`, until their `*_resolved` comes.
//! - A lost connection, an error or a countdown at zero is never an answer.
//! - A request also closes without a person: when its turn is interrupted, or when its session ends.
//!   Then the daemon says `deny` or `declined`, by [`resolved_by::DAEMON`].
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
//! If no `id` could be read, it is a [`ControlLink::Error`]. On a session connection, `ref` has the
//! `id` whenever one could be read, also for `BAD_FRAME`.
//!
//! **Rules for all messages:**
//! - Receivers read messages as [`Incoming`], and ignore types and fields they do not know.
//! - `id` numbers, `seq`, `bytes`, `timeout_ms`, `ts` and all other times stay below 2^53, so that
//!   every JSON reader can hold them exactly.
//! - Senders never repeat a key in an object. A receiver takes the last one or refuses the message.
//!   [`Incoming`] refuses it if any key at its top level is there twice.
//! - The size limits, [`crate::MAX_CLIENT_FRAME`] and [`crate::MAX_DAEMON_FRAME`], apply to the raw
//!   message, before it is decoded.

use std::collections::BTreeMap;
use std::fmt;
use std::net::IpAddr;

use serde::de::{DeserializeOwned, Error as _, MapAccess, Visitor};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{Map, Value};

use crate::Fingerprint;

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
    /// No paired device has this fingerprint, or not any more.
    pub const NO_SUCH_DEVICE: &str = "no_such_device";
    /// The session exists, but Jack does not run in it. `start_session` and `resume_session` get it too,
    /// when Jack could not be started, or was stopped because its first message did not come in time or
    /// is not the one that the daemon expects. Then there is no new session, a resumed one is as before,
    /// and `message` says why.
    ///
    /// Also for [`super::ControlOp::RegisterPush`] and [`super::ControlOp::UnregisterPush`] when the daemon has no
    /// push server.
    pub const NOT_RUNNING: &str = "not_running";
    /// The session cannot do this now, for example because it is still stopping. Try again later.
    pub const BUSY: &str = "busy";
    /// A reply to a request that is not open: it was already answered, its turn was interrupted, its
    /// session ended, or there never was one of that kind with this `request_id`. A reply gets this
    /// and not [`NOT_RUNNING`], so that a second phone can say "already answered" and not "failed".
    ///
    /// Also for a test that this device was not asked to confirm, or not any more.
    pub const NOT_PENDING: &str = "not_pending";
    /// The push endpoint is not on the daemon's push server, or it is not a topic of ntfy. Nothing was stored.
    pub const BAD_ENDPOINT: &str = "bad_endpoint";
    /// An interrupt had no effect: Jack refused it, or nothing was heard from Jack in time. As far as the
    /// daemon knows, the turn goes on. `message` says so for a person, and what became of the request that
    /// was open.
    pub const CANNOT_INTERRUPT: &str = "cannot_interrupt";
}

/// Values of `by` that are not the name of a device. No device can take them: a device name never
/// starts with `@`, and the daemon refuses to pair one that does.
pub mod resolved_by {
    /// The person at the Mac.
    pub const MAC: &str = "@mac";
    /// The daemon itself, because nobody could answer any more. Always a `deny` or `declined`.
    pub const DAEMON: &str = "@daemon";
}

/// Values of `kind` in [`Attention`]. The list is open: with an unknown one, a client still says that the
/// session wants to be looked at.
pub mod attention_kind {
    /// A turn has finished.
    pub const DONE: &str = "done";
    /// A turn ended with an error, or its answer never came.
    pub const PROBLEM: &str = "problem";
    /// Jack asks something, or needs a yes, and waits. The only kind that is ever `handled`.
    pub const QUESTION: &str = "question";
}

/// Values of `why` in [`PilotMessage::LineDropped`]. The list is open: with an unknown one, a client
/// still says that something is missing, just not why.
pub mod drop_reason {
    /// Over the limit for one line.
    pub const TOO_LONG: &str = "too_long";
    pub const NOT_UTF8: &str = "not_utf8";
    /// Not a JSON object, one that a client could not read, or one that poses as the daemon's own.
    pub const NOT_A_MESSAGE: &str = "not_a_message";
}

/// Values of `was` in [`PilotMessage::LineDropped`]. The list is open: treat an unknown one like an
/// absent one.
pub mod dropped_type {
    /// Jack's `system` message with the subtype `init`: a turn began.
    pub const INIT: &str = "init";
    /// Jack's `result`: the turn is over, and nothing else will say so.
    pub const RESULT: &str = "result";
}

/// The fields that can name a message's type, each with the names this build knows. The first one
/// that is there counts.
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
    let (key, name, known) = T::TAGS
        .iter()
        .find_map(|(key, known)| Some((*key, raw.get(*key)?, *known)))?;
    Some((key, name.as_str()?, known))
}

/// For a part that names its own type, inside a message that serde reads through a buffer of its own:
/// one with `flatten` or `untagged`. From that buffer serde also takes a number for the name, as the
/// position of the variant: `"op": 0` for the first one. From a [`Value`] it does not.
fn by_name<'de, D: Deserializer<'de>, T: DeserializeOwned>(deserializer: D) -> Result<T, D::Error> {
    T::deserialize(Value::deserialize(deserializer)?).map_err(D::Error::custom)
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

/// Reads the fields of a message. With one that is there twice, two readers could take different values: a
/// reply that says both `deny` and `allow` must not count as either.
struct Fields;

impl<'de> Visitor<'de> for Fields {
    type Value = Map<String, Value>;

    fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("an object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut from: A) -> Result<Self::Value, A::Error> {
        let mut fields = Map::new();
        while let Some((name, value)) = from.next_entry::<String, Value>()? {
            if fields.insert(name, value).is_some() {
                return Err(A::Error::custom("a field is there twice"));
            }
        }
        Ok(fields)
    }
}

impl<'de, T: Tagged> Deserialize<'de> for Incoming<T> {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let raw = deserializer.deserialize_map(Fields)?;
        let (_, name, known) = tag::<T>(&raw).ok_or_else(|| D::Error::custom("no type"))?;
        if !known.contains(&name) {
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
    /// Must not start with `@`: see [`resolved_by`].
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

/// First message on a control connection. `type`, `proto` and `client` are the same as in
/// [`ClientFrame::Hello`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlHello {
    Hello {
        proto: u8,
        client: String,
        /// The largest `id` of an [`Attention`] that the client has. It gets what it missed since then.
        /// Without it, the client gets nothing that was there before it connected.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        last_event: Option<u64>,
    },
}

/// Client to daemon, on a control connection, after the hello.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlRequest {
    pub id: u64,
    #[serde(flatten, deserialize_with = "by_name")]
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
            "list_devices",
            "revoke_device",
            "list_audit",
            "confirm_test",
            "register_push",
            "unregister_push",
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
    ListDevices,
    /// Stop trusting a device, also the one that asks. All its connections close; the sessions go on.
    ///
    /// Until there are roles, any paired device may do this, so a stolen phone could revoke the others:
    /// `jack-pilot devices` and `jack-pilot revoke` on the Mac are the way back.
    RevokeDevice {
        /// In full. Names and short fingerprints of two devices can look the same.
        fingerprint: Fingerprint,
    },
    /// Read the audit log, newest first, in pages. Any paired device may, and nothing changes it.
    ListAudit {
        /// The `next` of the page before this one. Without it, the page begins with the newest entry.
        /// A number that only the daemon understands.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        before: Option<u64>,
        /// The most entries in the page: 1 to 100, and 50 without it. A page can have fewer and still
        /// not be the last.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u64>,
    },
    /// This device has shown a [`ControlEvent::TestMessage`] or a [`ControlEvent::TestNotification`]. It
    /// counts once, and only from the device that got the test.
    ConfirmTest {
        /// The `id` of the event. The `id` of the request is its own, as in every request.
        test: String,
    },
    /// Where to push events for this device. It takes the place of an earlier one. Only if [`ControlLink::Ready`]
    /// has `push`, and only an endpoint on the server that is named there.
    RegisterPush(PushSubscription),
    /// Forget where to push for this device. It is no error if there is nothing to forget.
    UnregisterPush,
}

/// What UnifiedPush gives to an app, so that it can be woken. All of it is secret: whoever knows the endpoint can
/// read and write the topic.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushSubscription {
    /// The whole URL, with the topic.
    pub endpoint: String,
    /// The public key of the app for this subscription: base64url, without padding, of an uncompressed P-256 point.
    pub public_key: String,
    /// 16 bytes, encoded like the key.
    pub auth_secret: String,
}

// Nothing of it gets into debug output.
impl fmt::Debug for PushSubscription {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("PushSubscription(..)")
    }
}

/// Daemon to client, on a control connection. Each kind names its type in a field of its own, so an
/// event can never be taken for a reply.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum ControlMessage {
    /// Has `type`.
    #[serde(deserialize_with = "by_name")]
    Link(ControlLink),
    /// Has `result`, and the `id` of the request.
    Reply(ControlReply),
    /// Has `event`.
    #[serde(deserialize_with = "by_name")]
    Event(ControlEvent),
}

impl Tagged for ControlMessage {
    const TAGS: Tags = &[
        ("type", &["ready", "error"]),
        (
            "result",
            &[
                "projects",
                "sessions",
                "started",
                "resumed",
                "renamed",
                "stopped",
                "devices",
                "revoked",
                "audit",
                "confirmed",
                "push_registered",
                "push_unregistered",
                "error",
            ],
        ),
        (
            "event",
            &[
                "addresses",
                "test_message",
                "test_notification",
                "attention",
                "device_paired",
            ],
        ),
    ];
}

/// About the control connection itself, not about one request.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlLink {
    /// The answer to the hello.
    Ready {
        proto: u8,
        /// Absent if the daemon has no push server. Then a client asks nobody for a push address.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        push: Option<PushInfo>,
    },
    /// See [`error_code`]. For a request that failed, the daemon sends [`ControlResult::Error`].
    Error { code: String, message: String },
}

/// The push server of the daemon, and whether this device can be reached through it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushInfo {
    /// Scheme, host and port, such as `https://ntfy.example.internal`. The usual port is left out.
    pub server: String,
    /// The daemon has an address of this device on that server. If not, the client registers, also if it did
    /// before: the daemon forgets a subscription that the server does not know any more.
    pub registered: bool,
}

/// Something the daemon tells the client without being asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
pub enum ControlEvent {
    /// All private addresses the daemon listens on now. Sent when the connection opens and each time
    /// the list changes, so a phone paired on the LAN learns the VPN address without pairing again.
    /// A client ignores addresses in it that are not private.
    Addresses { addrs: Vec<IpAddr> },
    /// The person at the Mac tries out whether messages get to this device, at the end of the setup. The
    /// client shows the text and answers with [`ControlOp::ConfirmTest`]. It belongs to no session.
    TestMessage {
        /// Only for the confirmation.
        id: String,
        text: String,
    },
    /// The same for notifications: the client shows it as one.
    TestNotification { id: String, text: String },
    /// A session wants to be looked at. It comes again with the same `id` when it is `handled`.
    Attention(Attention),
    /// Another device was paired. That says nothing about who wanted it: a program that runs on the Mac as the
    /// same user can pair a key too. It can come again, also with each new connection: a client that wants to
    /// show it once compares `fingerprint` and `ts`.
    DevicePaired {
        /// In full, as in [`DeviceInfo`].
        fingerprint: Fingerprint,
        /// As the device sent it, so escape it before showing it.
        name: String,
        /// When it was paired, in milliseconds since the Unix epoch.
        ts: u64,
    },
}

/// What a notification is made from. It can be on a lock screen, so apart from the name of the session it says
/// nothing about the work: the client reads the rest from the session.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Attention {
    /// Larger for a newer one, and never used again.
    pub id: u64,
    pub session: String,
    /// The name that the session had then.
    pub name: String,
    /// One of [`attention_kind`].
    pub kind: String,
    /// Milliseconds since the Unix epoch.
    pub ts: u64,
    /// The message of the session to open.
    pub seq: u64,
    /// The question was answered, or it is closed: a client takes its notification away.
    pub handled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlReply {
    /// The request this answers.
    pub id: u64,
    #[serde(flatten, deserialize_with = "by_name")]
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
    /// The oldest pairing first.
    Devices {
        devices: Vec<DeviceInfo>,
    },
    /// A device that revoked itself gets this as its last message, or only sees the connection close.
    Revoked,
    /// A page of the audit log, newest first.
    Audit {
        entries: Vec<AuditEntry>,
        /// What to send as `before` for the page after this one. Absent at the end of the log.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        next: Option<u64>,
    },
    /// The daemon has taken the [`ControlOp::ConfirmTest`].
    Confirmed,
    /// The subscription is saved, and the next new event goes there too.
    PushRegistered,
    /// The daemon has no subscription of this device any more.
    PushUnregistered,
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

/// A paired device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceInfo {
    /// In full, for [`ControlOp::RevokeDevice`]. People compare [`Fingerprint::short`].
    pub fingerprint: Fingerprint,
    /// As the device sent it, so escape it before showing it.
    pub name: String,
    /// Milliseconds since the Unix epoch.
    pub paired_at: u64,
    /// When it last connected, in milliseconds since the Unix epoch. Absent if it never has.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_seen: Option<u64>,
    /// It has a connection now.
    pub connected: bool,
    /// It is the one that asks.
    pub this_device: bool,
}

/// One entry of the audit log. It says that something was about to happen, not that it worked. Which of
/// the optional fields it has depends on `action`. The texts are escaped by the daemon, so that
/// invisible and direction-changing characters show.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditEntry {
    /// Unique, and larger for a newer entry. A number that only the daemon understands.
    pub id: u64,
    /// Milliseconds since the Unix epoch. 0 for `unreadable`.
    pub ts: u64,
    /// The list is open: show one you don't know with its name.
    pub action: String,
    /// The device that did it. Absent means at the Mac itself, except for `unreadable`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub by: Option<AuditDevice>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<AuditSession>,
    /// The device that was revoked.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub device: Option<AuditDevice>,
    /// The prompt. Or the command that was approved or denied, or the questions with their answers, as a text
    /// for people. Line breaks and tabs stay in it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub new_name: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub count: Option<u64>,
    /// The short form of the key of the last device that is counted in `count`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last: Option<String>,
}

/// A device in an [`AuditEntry`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditDevice {
    /// Absent if it was refused before it said.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    pub fingerprint: Fingerprint,
}

/// A session in an [`AuditEntry`], with the name it had then.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AuditSession {
    pub id: String,
    pub name: String,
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
    /// Stop the current turn. Open requests of that turn close with it. The answer comes when the turn is
    /// over, or with [`error_code::CANNOT_INTERRUPT`] if it goes on. That can take some seconds, and
    /// other messages are carried out meanwhile. If Jack runs but no turn does, there is nothing to do
    /// and the answer is still [`AgentFrame::Accepted`]. In a stopped session it is
    /// [`error_code::NOT_RUNNING`].
    Interrupt { id: String },
    /// The answer to a [`PermissionRequest`]. It has no `author`: the daemon knows the device by the
    /// key of its connection, and ignores a name in the message.
    ///
    /// Sending it again is safe, because a request takes one answer. The second one gets
    /// [`error_code::NOT_PENDING`], and [`AgentFrame::PermissionResolved`] says what was decided.
    PermissionReply {
        request_id: String,
        decision: Decision,
        id: String,
    },
    /// The answer to a [`QuestionRequest`]. What [`ClientFrame::PermissionReply`] says about `author`
    /// and about sending again is true here too.
    QuestionReply {
        request_id: String,
        /// The person does not want to answer. Then `answers` is empty, and ignored if it is not.
        declined: bool,
        /// From the `id` of a [`Question`] to the labels chosen for it, or the person's own words.
        /// Always a list, also for a single choice. A question without an answer is left out.
        answers: BTreeMap<String, Vec<String>>,
        id: String,
    },
}

impl Tagged for ClientFrame {
    const TAGS: Tags = &[(
        "type",
        &[
            "hello",
            "say",
            "interrupt",
            "permission_reply",
            "question_reply",
        ],
    )];
}

/// The answer to a permission request. Only the exact strings `allow` and `deny` decode. Anything
/// else is a wrong field, and so an error. Jack knows two more, and neither gets through here:
/// - it takes `always` for a plain allow, although the word promises more;
/// - it sends `cancelled` when a request closes without an answer. The daemon turns that into a
///   `deny` by [`resolved_by::DAEMON`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case", try_from = "String")]
pub enum Decision {
    Allow,
    Deny,
}

// Through a string, because a derived enum would also read `{"allow":null}` as an allow.
impl TryFrom<String> for Decision {
    type Error = &'static str;

    fn try_from(decision: String) -> Result<Self, Self::Error> {
        match decision.as_str() {
            "allow" => Ok(Self::Allow),
            "deny" => Ok(Self::Deny),
            _ => Err("a decision is `allow` or `deny`"),
        }
    }
}

/// Jack asks if it may use a tool.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PermissionRequest {
    /// Names one request in the whole history of the session. Jack counts from 1 again each time it
    /// starts, so the daemon must not pass Jack's own id on: a late reply could then allow another
    /// command than the one the person saw.
    pub request_id: String,
    pub tool: String,
    /// What the tool gets, as Jack sent it. Its shape depends on the tool.
    pub input: Value,
    /// Why Jack has to ask.
    pub reason: String,
    /// Advice for a countdown, and nothing more. Jack still waits when the time is over, so the
    /// request stays open and can still be answered.
    pub timeout_ms: u64,
    pub seq: u64,
    pub ts: u64,
}

/// Jack asks the person one or more questions, answered together.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionRequest {
    /// As in [`PermissionRequest`]. The two kinds never share an id.
    pub request_id: String,
    /// As in [`PermissionRequest`].
    pub timeout_ms: u64,
    pub seq: u64,
    pub questions: Vec<Question>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Question {
    /// Unique only inside its request.
    pub id: String,
    /// A short label for the question.
    pub header: String,
    pub question: String,
    /// More than one option can be chosen. The name in JSON is Jack's.
    #[serde(rename = "multiSelect")]
    pub multi_select: bool,
    pub options: Vec<QuestionOption>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuestionOption {
    /// This is what goes into `answers`.
    pub label: String,
    pub description: String,
    /// A longer text to show for this option. Jack sends `null` for none; the daemon leaves it out.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<String>,
}

/// A request that is still open: the same message that [`AgentFrame`] has under the same name.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum PendingRequest {
    PermissionRequest(PermissionRequest),
    QuestionRequest(QuestionRequest),
}

impl Tagged for PendingRequest {
    const TAGS: Tags = &[("type", &["permission_request", "question_request"])];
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
        /// The requests that are open at `seq`, oldest first, so that a client that comes back knows
        /// them at once, even if the history no longer has them. The replay can bring the same ones
        /// again. An older daemon does not send this field; that means none. A kind of request that
        /// this build does not know is ignored, like any unknown message.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        pending: Vec<Incoming<PendingRequest>>,
    },
    Frame {
        seq: u64,
        ts: u64,
        /// The device that sent a prompt; absent for Jack's own output. The daemon takes it from the
        /// key of the connection, never from a message.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        author: Option<String>,
        /// One whole `stream-json` message from Jack, or a [`PilotMessage`].
        msg: Value,
    },
    PermissionRequest(PermissionRequest),
    /// The request is closed, for every client.
    PermissionResolved {
        request_id: String,
        decision: Decision,
        /// Who decided: the name of the device, or one of [`resolved_by`]. The daemon takes the name
        /// from the key of the connection, never from a message.
        by: String,
        seq: u64,
    },
    QuestionRequest(QuestionRequest),
    /// The request is closed, for every client.
    QuestionResolved {
        request_id: String,
        /// As in `PermissionResolved`.
        by: String,
        /// Nobody answered the questions: a person declined, or nobody could answer.
        declined: bool,
        seq: u64,
    },
    /// The daemon did what the message with this id asks:
    /// - a prompt was handed to Jack, now or earlier;
    /// - the turn that an interrupt was for is over, interrupted or not, or no turn was running;
    /// - a reply was the one that answered its request.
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
    const TAGS: Tags = &[(
        "type",
        &[
            "ready",
            "frame",
            "permission_request",
            "permission_resolved",
            "question_request",
            "question_resolved",
            "accepted",
            "error",
        ],
    )];
}

/// The daemon's own messages in a session's history. They travel as `msg` in [`AgentFrame::Frame`],
/// in Jack's style, so a replay shows them in the right place.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum PilotMessage {
    /// A device sent this prompt. The frame's `author` says which one; `id` is from its `Say`.
    #[serde(rename = "pilot_prompt")]
    Prompt { id: String, text: String },
    /// Jack ended in the middle of a turn. This stands for the running turn and for every accepted
    /// prompt that waited behind it: their answers never come, and nobody sends them again by itself.
    /// Jack may have done a part of the work already.
    #[serde(rename = "pilot_turn_lost")]
    TurnLost,
    /// Jack has begun a turn by itself, without a prompt, because work in the background has ended. It runs
    /// until the next `result`, or until Jack ends. Comes before the first message or request of that turn.
    /// One in which Jack says and asks nothing is seen only by its `result`, and does not have this.
    #[serde(rename = "pilot_turn_started")]
    TurnStarted,
    /// Jack runs now. `resumed` is false only the first time.
    #[serde(rename = "pilot_session_started")]
    SessionStarted {
        resumed: bool,
        /// Whether this Jack asks the daemon for approvals and its turns can be interrupted. The next one
        /// can be different. Absent if that is not known: older daemons did not say it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        approvals: Option<bool>,
    },
    /// The daemon has lost its line to a Jack that goes on. Until the session is resumed, nothing can be
    /// approved or interrupted. Comes only after a `SessionStarted` with `approvals` true.
    #[serde(rename = "pilot_approvals_lost")]
    ApprovalsLost,
    /// Jack no longer runs. `requested` is false when it ended by itself.
    #[serde(rename = "pilot_session_stopped")]
    SessionStopped { requested: bool },
    /// Jack wrote a line that cannot be passed on, and its text is gone. A client shows that something
    /// is missing here.
    #[serde(rename = "pilot_line_dropped")]
    LineDropped {
        /// See [`drop_reason`].
        why: String,
        /// The length of the line.
        bytes: u64,
        /// What the line was, if that says where a turn begins or ends: see [`dropped_type`]. Absent
        /// for any other line, and when the daemon could not tell.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        was: Option<String>,
    },
}

impl Tagged for PilotMessage {
    const TAGS: Tags = &[(
        "type",
        &[
            "pilot_prompt",
            "pilot_turn_lost",
            "pilot_turn_started",
            "pilot_session_started",
            "pilot_approvals_lost",
            "pilot_session_stopped",
            "pilot_line_dropped",
        ],
    )];
}

impl PilotMessage {
    /// The value for `msg` in a frame.
    pub fn to_msg(&self) -> Value {
        serde_json::to_value(self).expect("plain fields always encode")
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
        fails::<ControlRequest>(r#"{"id":1,"op":"revoke_device"}"#);
        fails::<ControlRequest>(r#"{"id":1,"op":"revoke_device","fingerprint":"AQEB"}"#);
        fails::<ControlMessage>(r#"{"type":"ready"}"#);
        fails::<ControlMessage>(r#"{"result":"stopped"}"#);
        fails::<ControlMessage>(r#"{"event":"addresses","addrs":["shop-api"]}"#);
        fails::<ControlMessage>(r#"{"event":"test_message","text":"t"}"#);
        fails::<ControlMessage>(r#"{"event":"test_notification","id":"t-0001"}"#);
        // The request has an `id` of its own, which doesn't say which test it confirms.
        fails::<ControlRequest>(r#"{"id":1,"op":"confirm_test"}"#);
        fails::<ClientFrame>(r#"{"type":"say","id":"p1"}"#);
        fails::<AgentFrame>(r#"{"type":"accepted","ref":7}"#);

        // Without a type there is nothing to ignore.
        fails::<ClientFrame>(r#"{"id":"p1"}"#);
        fails::<ClientFrame>(r#"{"type":7}"#);
        fails::<ClientFrame>("[]");

        for bad in [
            serde_json::json!({"type": "pilot_prompt", "id": "p1"}),
            serde_json::json!({"type": "pilot_session_started", "approvals": true}),
            serde_json::json!({"type": "pilot_session_started", "resumed": true, "approvals": "yes"}),
            serde_json::json!({"type": "pilot_line_dropped", "bytes": 12}),
            serde_json::json!({"type": "pilot_line_dropped", "why": 1, "bytes": 12}),
            serde_json::json!({"type": "pilot_line_dropped", "why": "not_utf8", "bytes": -1}),
        ] {
            assert!(
                PilotMessage::from_msg(&bad).unwrap().is_err(),
                "accepted {bad}"
            );
        }
    }

    #[test]
    fn a_dropped_line_can_have_a_reason_from_the_future() {
        let msg = serde_json::json!({
            "type": "pilot_line_dropped", "why": "later", "bytes": 12, "was": "later",
        });
        let expected = PilotMessage::LineDropped {
            why: "later".into(),
            bytes: 12,
            was: Some("later".into()),
        };
        let read = PilotMessage::from_msg(&msg).unwrap().unwrap();
        assert_eq!(read, Incoming::Known(expected));
    }

    /// The part of [`PilotMessage`] that matters here, as it was before a client could learn about approvals.
    #[derive(Debug, PartialEq, Deserialize)]
    #[serde(tag = "type")]
    enum Before {
        #[serde(rename = "pilot_session_started")]
        SessionStarted { resumed: bool },
    }

    impl Tagged for Before {
        const TAGS: Tags = &[("type", &["pilot_session_started"])];
    }

    #[test]
    fn an_older_client_reads_on_without_approvals() {
        let started = PilotMessage::SessionStarted {
            resumed: true,
            approvals: Some(false),
        };
        assert_eq!(
            Incoming::<Before>::deserialize(started.to_msg()).unwrap(),
            Incoming::Known(Before::SessionStarted { resumed: true })
        );
        let lost = Incoming::<Before>::deserialize(PilotMessage::ApprovalsLost.to_msg());
        assert!(matches!(lost.unwrap(), Incoming::Unknown(_)));
    }

    /// Puts other values in the field `key` of a valid message, among them the position of every type.
    fn refuses_a_type_without_a_name<T: DeserializeOwned + fmt::Debug>(key: &str, json: &str) {
        let mut message: Value = serde_json::from_str(json).unwrap();
        serde_json::from_str::<T>(json).unwrap_or_else(|e| panic!("{json}: {e}"));
        let name = message[key].take();
        let mut others: Vec<Value> = (0..20).map(Value::from).collect();
        others.extend([
            Value::Null,
            true.into(),
            serde_json::json!([name]),
            serde_json::json!({name.as_str().unwrap(): null}),
        ]);
        for other in others {
            message[key] = other;
            let text = message.to_string();
            assert!(serde_json::from_str::<T>(&text).is_err(), "accepted {text}");
            assert!(
                serde_json::from_value::<T>(message.clone()).is_err(),
                "accepted {text} as a value"
            );
        }
    }

    #[test]
    fn a_type_is_a_name_and_not_a_number() {
        // Has the fields of every type, so that no other missing field can be the reason.
        const ALL: &str = r#""id":1,"proto":1,"client":"c","daemon_name":"d","reason":"r","project":"p","name":"n","projects":[],"sessions":[],"addrs":[],"code":"busy","message":"m","request_id":"r1","tool":"t","input":{},"timeout_ms":1,"seq":1,"ts":1,"oldest_seq":1,"running":true,"questions":[],"decision":"deny","by":"@mac","declined":true,"answers":{},"ref":"a1","msg":{},"text":"t","resumed":true,"requested":true,"why":"too_long","bytes":1"#;
        let info =
            r#"{"session":"s1","name":"n","project":"p","started_at":1,"running":true,"seq":1}"#;
        // `id` is a number on a control connection and a text elsewhere, and `session` can be either.
        let with = |tag: &str, session: &str| format!(r#"{{{tag},"session":{session},{ALL}}}"#);
        let plain = |tag: &str| with(tag, r#""s1""#).replace(r#""id":1"#, r#""id":"p1""#);

        let reply = plain(r#""type":"confirming""#);
        refuses_a_type_without_a_name::<PairReply>("type", &reply);
        refuses_a_type_without_a_name::<Incoming<PairReply>>("type", &reply);

        let hello = plain(r#""type":"hello""#);
        refuses_a_type_without_a_name::<ControlHello>("type", &hello);
        refuses_a_type_without_a_name::<ClientFrame>("type", &hello);
        refuses_a_type_without_a_name::<Incoming<ClientFrame>>("type", &hello);

        let request = with(r#""op":"list_projects""#, r#""s1""#);
        refuses_a_type_without_a_name::<ControlOp>("op", &request);
        refuses_a_type_without_a_name::<ControlRequest>("op", &request);
        refuses_a_type_without_a_name::<Incoming<ControlRequest>>("op", &request);

        let link = with(r#""type":"ready""#, info);
        refuses_a_type_without_a_name::<ControlLink>("type", &link);
        refuses_a_type_without_a_name::<ControlMessage>("type", &link);
        refuses_a_type_without_a_name::<Incoming<ControlMessage>>("type", &link);
        for session in [r#""s1""#, info] {
            let reply = with(r#""result":"stopped""#, session);
            refuses_a_type_without_a_name::<ControlResult>("result", &reply);
            refuses_a_type_without_a_name::<ControlReply>("result", &reply);
            refuses_a_type_without_a_name::<ControlMessage>("result", &reply);
            refuses_a_type_without_a_name::<Incoming<ControlMessage>>("result", &reply);
        }
        let event = with(r#""event":"addresses""#, info);
        refuses_a_type_without_a_name::<ControlEvent>("event", &event);
        refuses_a_type_without_a_name::<ControlMessage>("event", &event);
        refuses_a_type_without_a_name::<Incoming<ControlMessage>>("event", &event);

        let frame = plain(r#""type":"frame""#);
        refuses_a_type_without_a_name::<AgentFrame>("type", &frame);
        refuses_a_type_without_a_name::<Incoming<AgentFrame>>("type", &frame);

        let pending = plain(r#""type":"permission_request""#);
        refuses_a_type_without_a_name::<PendingRequest>("type", &pending);
        refuses_a_type_without_a_name::<Incoming<PendingRequest>>("type", &pending);

        let own = plain(r#""type":"pilot_turn_lost""#);
        refuses_a_type_without_a_name::<PilotMessage>("type", &own);
        refuses_a_type_without_a_name::<Incoming<PilotMessage>>("type", &own);
    }

    #[test]
    fn a_nested_type_is_a_name_and_not_a_number() {
        let ready = |kind: &str| {
            let json = format!(
                r#"{{"type":"ready","proto":1,"session":"s1","seq":1,"oldest_seq":1,"running":true,"pending":[{{"type":{kind},"request_id":"r1","timeout_ms":1,"seq":1,"questions":[]}}]}}"#
            );
            serde_json::from_str::<Incoming<AgentFrame>>(&json)
        };
        assert!(ready(r#""question_request""#).is_ok());
        for kind in ["0", "1", "null"] {
            assert!(ready(kind).is_err(), "accepted {kind}");
        }
    }

    #[test]
    fn the_first_field_that_can_name_a_control_message_has_to() {
        for json in [
            r#"{"type":0,"result":"stopped","id":1}"#,
            r#"{"type":null,"result":"later","id":1}"#,
            r#"{"result":5,"event":"addresses","addrs":[],"id":1}"#,
            r#"{"type":"ready","result":5,"id":1}"#,
        ] {
            assert!(
                serde_json::from_str::<Incoming<ControlMessage>>(json).is_err(),
                "accepted {json}"
            );
        }
        // After it, such a field is like any other that this build does not know.
        let json = r#"{"type":"ready","proto":1,"result":5}"#;
        assert_eq!(
            serde_json::from_str::<Incoming<ControlMessage>>(json).unwrap(),
            Incoming::Known(ControlMessage::Link(ControlLink::Ready {
                proto: 1,
                push: None
            }))
        );
    }

    #[test]
    fn only_allow_and_deny_are_decisions() {
        let reply = |decision: &str| {
            let json = format!(
                r#"{{"type":"permission_reply","request_id":"r1","decision":{decision},"id":"a1"}}"#
            );
            serde_json::from_str::<Incoming<ClientFrame>>(&json)
        };
        let resolved = |decision: &str| {
            let json = format!(
                r#"{{"type":"permission_resolved","request_id":"r1","decision":{decision},"by":"@mac","seq":1}}"#
            );
            serde_json::from_str::<Incoming<AgentFrame>>(&json)
        };
        for (text, expected) in [
            (r#""allow""#, Decision::Allow),
            (r#""deny""#, Decision::Deny),
        ] {
            assert!(matches!(
                reply(text).unwrap(),
                Incoming::Known(ClientFrame::PermissionReply { decision, .. }) if decision == expected
            ));
            assert!(matches!(
                resolved(text).unwrap(),
                Incoming::Known(AgentFrame::PermissionResolved { decision, .. }) if decision == expected
            ));
        }
        // An error, and not `Unknown`: a receiver ignores those, and nobody would hear of the reply.
        for text in [
            r#""always""#,
            r#""cancelled""#,
            r#""later""#,
            r#""Allow""#,
            r#""ALLOW""#,
            r#"" allow""#,
            r#""""#,
            "null",
            "true",
            "1",
            r#"["allow"]"#,
            r#"{"allow":null}"#,
        ] {
            assert!(reply(text).is_err(), "accepted {text} in a reply");
            assert!(resolved(text).is_err(), "accepted {text} in a resolution");
        }
    }

    #[test]
    fn replies_with_wrong_fields_are_errors() {
        for json in [
            r#"{"type":"permission_reply","request_id":"r1","id":"a1"}"#,
            r#"{"type":"permission_reply","request_id":"r1","decision":"allow"}"#,
            r#"{"type":"permission_reply","decision":"allow","id":"a1"}"#,
            r#"{"type":"question_reply","request_id":"r1","answers":{},"id":"a1"}"#,
            r#"{"type":"question_reply","request_id":"r1","declined":false,"id":"a1"}"#,
            r#"{"type":"question_reply","request_id":"r1","declined":false,"answers":{"q0":"Red"},"id":"a1"}"#,
        ] {
            assert!(
                serde_json::from_str::<Incoming<ClientFrame>>(json).is_err(),
                "accepted {json}"
            );
        }
    }

    #[test]
    fn an_author_in_a_reply_is_dropped() {
        let json = r#"{"type":"permission_reply","request_id":"r1","decision":"deny","id":"a1","author":"@mac","by":"@mac"}"#;
        let reply: Incoming<ClientFrame> = serde_json::from_str(json).unwrap();
        assert_eq!(
            serde_json::to_value(reply).unwrap(),
            serde_json::json!({
                "type": "permission_reply", "request_id": "r1", "decision": "deny", "id": "a1",
            })
        );
    }

    #[test]
    fn a_known_request_with_wrong_fields_makes_ready_an_error() {
        let json = r#"{"type":"ready","proto":1,"session":"s1","seq":1,"oldest_seq":1,"running":true,"pending":[{"type":"permission_request","request_id":"r1"}]}"#;
        assert!(serde_json::from_str::<Incoming<AgentFrame>>(json).is_err());
    }

    #[test]
    fn an_option_from_jack_can_have_a_null_preview() {
        let json = r#"{"label":"Red","description":"Like a rose","preview":null}"#;
        let option: QuestionOption = serde_json::from_str(json).unwrap();
        assert_eq!(option.preview, None);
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
