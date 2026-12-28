//! One client that follows a session: first what it missed, then what happens, and its own messages in
//! between.

use std::sync::Arc;

use jack_pilot_proto::wire::{error_code, AgentFrame, ClientFrame, Incoming};
use jack_pilot_proto::PROTO;
use serde_json::Value;
use tokio::task::JoinSet;

use super::log::note;
use super::manager::{blocking, session_id};
use super::{Error, ErrorKind, Follower, Manager, Prompt, Session};
use crate::audit::{self, Action, Who};
use crate::devices::Device;
use crate::net::{check_hello, Connection, Outgoing, Path, Refusal, SendError, NO_HELLO};

/// Serves a session connection until it is over. Other connections are not for this function, and it
/// closes them.
pub async fn serve(mut connection: Connection, manager: Manager) {
    let Path::Session(id) = &connection.path else {
        return;
    };
    let Some(hello) = connection.incoming.next().await else {
        return;
    };
    let to_client = &connection.outgoing;
    let opened = match from_seq(&hello) {
        Ok(from) => open(&manager, id, from)
            .await
            .map_err(|e| refusal(None, &e)),
        Err((code, message)) => Err(error(None, code, message)),
    };
    let (session, ready, follower) = match opened {
        Ok(opened) => opened,
        // It takes the place of `ready`, and then the connection closes.
        Err(refused) => return drop(send(to_client, &refused).await),
    };
    if send(to_client, &ready).await.is_err() {
        return;
    }

    // Beside the client's own messages, so that a long replay does not hold up a prompt. The set stops
    // it when this function returns.
    let mut messages = JoinSet::new();
    messages.spawn(pass_on(follower, to_client.clone()));
    loop {
        let message = tokio::select! {
            message = connection.incoming.next() => message,
            // The client has to connect again, or it is gone already.
            _ = messages.join_next() => return,
        };
        let Some(message) = message else { return };
        // The device may have got another name in the meantime, or be gone.
        let Some(device) = manager.device(&connection.device) else {
            return;
        };
        // Its Jack can be another one by now. What the client follows stays the same.
        let session = manager.current(&session).await;
        if let Some(reply) = answer(&message, &session, &manager, device).await {
            if send(to_client, &reply).await.is_err() {
                return;
            }
        }
    }
}

/// Where the client wants to go on, or the code and the text for a first message that is not right.
fn from_seq(hello: &str) -> Result<u64, Refusal> {
    // The fields that mean the same in every version come first.
    check_hello(hello)?;
    match serde_json::from_str(hello) {
        Ok(ClientFrame::Hello { from_seq, .. }) => Ok(from_seq.unwrap_or(0)),
        _ => Err(NO_HELLO),
    }
}

async fn open(
    manager: &Manager,
    id: &str,
    from: u64,
) -> Result<(Arc<Session>, AgentFrame, Follower), Error> {
    let unknown = || Error::new(ErrorKind::NoSuchSession, "not an id of a session");
    let session = manager.get(session_id(id).ok_or_else(unknown)?)?;
    let this = session.clone();
    let (position, follower) = blocking(move || this.follow(from)).await?;
    let ready = AgentFrame::Ready {
        proto: PROTO,
        session: id.into(),
        seq: position.newest,
        oldest_seq: position.oldest,
        running: position.in_turn,
        pending: Vec::new(),
    };
    Ok((session, ready, follower))
}

/// Sends the messages of the session, until the client is gone or too slow.
async fn pass_on(mut follower: Follower, to_client: Outgoing) {
    // A replay may take the time it needs. Once the client has everything, it has to keep up.
    let mut live = false;
    loop {
        let read = blocking(move || follower.read().map(|messages| (follower, messages)));
        let messages;
        (follower, messages) = match read.await {
            Ok(read) => read,
            Err(e) => return note(&format!("a client has to connect again: {}", e.detail())),
        };
        if messages.is_empty() {
            live = true;
            if !follower.wait().await {
                return;
            }
        }
        for message in messages {
            let sent = if live {
                to_client.try_send(message)
            } else {
                to_client.send(message).await
            };
            if sent.is_err() {
                return;
            }
        }
    }
}

/// `None` for a type that this daemon does not know.
async fn answer(
    message: &str,
    session: &Arc<Session>,
    manager: &Manager,
    device: Device,
) -> Option<AgentFrame> {
    let message = match serde_json::from_str(message) {
        Ok(Incoming::Known(message)) => message,
        Ok(Incoming::Unknown(_)) => return None,
        Err(_) => {
            let id = serde_json::from_str::<Value>(message).ok();
            let id = id.and_then(|m| Some(m.get("id")?.as_str()?.to_string()));
            let what = "the message is not valid";
            return Some(error(id, error_code::BAD_FRAME, what));
        }
    };
    Some(match message {
        ClientFrame::Hello { .. } => {
            error(None, error_code::BAD_FRAME, "there was a hello already")
        }
        ClientFrame::Say { id, text } => {
            let done = say(session, manager, device, &id, text).await;
            outcome(id, "a prompt", done)
        }
        ClientFrame::Interrupt { id } => {
            let done = interrupt(session, manager, device).await;
            outcome(id, "an interrupt", done)
        }
        // Nobody is asked anything yet.
        ClientFrame::PermissionReply { id, .. } | ClientFrame::QuestionReply { id, .. } => {
            let what = "this request is not open";
            error(Some(id), error_code::NOT_PENDING, what)
        }
    })
}

/// Of what the message with this id asked for.
fn outcome(id: String, what: &str, done: Result<(), Error>) -> AgentFrame {
    match done {
        Ok(()) => AgentFrame::Accepted { reference: id },
        Err(e) => {
            if e.kind == ErrorKind::NotRecorded {
                note(&format!("{what} was refused: {}", e.detail()));
            }
            refusal(Some(id), &e)
        }
    }
}

async fn say(
    session: &Arc<Session>,
    manager: &Manager,
    device: Device,
    id: &str,
    text: String,
) -> Result<(), Error> {
    let prompt = Prompt {
        id: id.into(),
        text: text.clone(),
        author: Some(device.name.clone()),
    };
    let (this, audit) = (session.clone(), manager.audit().clone());
    let record = move || {
        let id = this.id().to_string();
        let session = audit::Session {
            id: &id,
            name: &this.name(),
        };
        let text = &text;
        audit.record(Who::device(&device), Action::Prompt { session, text })
    };
    session.prompt(prompt, record).await
}

async fn interrupt(session: &Arc<Session>, manager: &Manager, device: Device) -> Result<(), Error> {
    let (this, audit) = (session.clone(), manager.audit().clone());
    let by = device.name.clone();
    let record = move || {
        let id = this.id().to_string();
        let session = audit::Session {
            id: &id,
            name: &this.name(),
        };
        audit.record(Who::device(&device), Action::Interrupt { session })
    };
    session.interrupt(by, record).await
}

fn error(reference: Option<String>, code: &str, message: &str) -> AgentFrame {
    AgentFrame::Error {
        code: code.into(),
        reference,
        message: message.into(),
    }
}

/// Without the details, which are only for this Mac.
fn refusal(reference: Option<String>, e: &Error) -> AgentFrame {
    error(reference, e.kind.code(), &e.to_string())
}

async fn send(to_client: &Outgoing, message: &AgentFrame) -> Result<(), SendError> {
    let text = serde_json::to_string(message).expect("strings and numbers always encode");
    to_client.send(text).await
}
