//! Messages. Session frames keep the names and shape of Jack's `herdr-agent-stream/1`.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// First message on the pairing port.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PairRequest {
    pub proto: u8,
    /// Base64url of the secret in the pairing code.
    pub secret: String,
    pub device_name: String,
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlRequest {
    pub id: u64,
    #[serde(flatten)]
    pub op: ControlOp,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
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
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlReply {
    /// The request this answers.
    pub id: u64,
    #[serde(flatten)]
    pub result: ControlResult,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "result", rename_all = "snake_case")]
pub enum ControlResult {
    Projects { projects: Vec<String> },
    Sessions { sessions: Vec<SessionInfo> },
    Started { session: SessionInfo },
    Renamed { session: SessionInfo },
    Stopped,
    Error { message: String },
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
    /// Must come first. With `from_seq`, frames after that number are replayed.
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
        /// One whole `stream-json` message from Jack, or one of our `pilot_*` messages.
        msg: Value,
    },
    /// The prompt with this id was handed to Jack, now or earlier.
    Accepted {
        #[serde(rename = "ref")]
        reference: String,
    },
    Error {
        code: String,
        #[serde(default, rename = "ref", skip_serializing_if = "Option::is_none")]
        reference: Option<String>,
        message: String,
    },
}
