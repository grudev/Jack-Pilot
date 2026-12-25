//! What clients ask for on a control connection: the projects, and to list, start, resume, name
//! and stop sessions.
//!
//! What changes something is in the audit log first, with the device that asked. If that fails, it does not
//! happen. A client names a project by a name from the list and a session by its id, and never a path.

use std::net::SocketAddr;

use jack_pilot_proto::wire::{
    error_code, ControlEvent, ControlLink, ControlMessage, ControlOp, ControlReply, ControlRequest,
    ControlResult, Incoming, SessionInfo,
};
use jack_pilot_proto::PROTO;
use serde_json::Value;
use tokio::sync::watch;
use tokio::task::JoinSet;

use crate::admin::printable;
use crate::audit::{self, Action, Recorded, Who};
use crate::devices::Device;
use crate::net::{check_hello, Connection, Outgoing, Path, SendError};
use crate::session::{self, blocking, note, session_id, Error, ErrorKind, Manager, Session, State};

/// Requests of one connection that run at a time. The next one waits. A start or a stop can take many
/// seconds, and a person does not have more of them going than leaves room for a list.
const AT_ONCE: usize = 8;

/// Serves any connection of a paired device, by its path.
pub(crate) async fn handle(connection: Connection, manager: Manager) {
    match connection.path {
        Path::Control => serve(connection, manager).await,
        Path::Session(_) => session::serve(connection, manager).await,
    }
}

async fn serve(mut connection: Connection, manager: Manager) {
    let Some(hello) = connection.incoming.next().await else {
        return;
    };
    let to_client = connection.outgoing;
    let mut listening = connection.listening;
    if let Err((code, message)) = check_hello(&hello) {
        // It takes the place of `ready`, and then the connection closes.
        return drop(send(&to_client, &link_error(code, message)).await);
    }
    let ready = ControlMessage::Link(ControlLink::Ready { proto: PROTO });
    if send(&to_client, &ready).await.is_err()
        || send_addresses(&to_client, &mut listening).await.is_err()
    {
        return;
    }

    let mut running = JoinSet::new();
    loop {
        tokio::select! {
            message = connection.incoming.next(), if running.len() < AT_ONCE => {
                let Some(message) = message else { break };
                // It may have got another name in the meantime, or be gone.
                let Some(device) = manager.device(&connection.device) else { break };
                let (manager, to_client) = (manager.clone(), to_client.clone());
                running.spawn(async move {
                    let reply = answer(&message, &manager, device).await;
                    // An error means that the client is gone.
                    let _ = send(&to_client, &reply).await;
                });
            }
            Some(_) = running.join_next() => {}
            Ok(()) = listening.changed() => {
                // For a moment between two networks there is no address. A phone must not forget the old
                // ones for that.
                let none = listening.borrow().is_empty();
                if !none && send_addresses(&to_client, &mut listening).await.is_err() {
                    break;
                }
            }
        }
    }
    // What has begun is in the audit log, so it is also done, with or without the client.
    while running.join_next().await.is_some() {}
}

async fn send_addresses(
    to_client: &Outgoing,
    listening: &mut watch::Receiver<Vec<SocketAddr>>,
) -> Result<(), SendError> {
    let addrs = listening.borrow_and_update().clone();
    let addrs = addrs.iter().map(SocketAddr::ip).collect();
    send(
        to_client,
        &ControlMessage::Event(ControlEvent::Addresses { addrs }),
    )
    .await
}

async fn send(to_client: &Outgoing, message: &ControlMessage) -> Result<(), SendError> {
    let text = serde_json::to_string(message).expect("strings and numbers always encode");
    to_client.send(text).await
}

fn link_error(code: &str, message: &str) -> ControlMessage {
    ControlMessage::Link(ControlLink::Error {
        code: code.into(),
        message: message.into(),
    })
}

fn error(code: &str, message: &str) -> ControlResult {
    ControlResult::Error {
        code: code.into(),
        message: message.into(),
    }
}

/// The one answer to a message. It has the `id` of the request whenever one could be read.
async fn answer(message: &str, manager: &Manager, device: Device) -> ControlMessage {
    let (id, result) = match serde_json::from_str::<Incoming<ControlRequest>>(message) {
        Ok(Incoming::Known(request)) => {
            let result = carry_out(request.op, manager, device).await;
            (Some(request.id), result.unwrap_or_else(|e| refusal(&e)))
        }
        Ok(unknown) => {
            let what = "this daemon does not know this request";
            (unknown.unknown_id(), error(error_code::UNKNOWN_OP, what))
        }
        Err(_) => {
            let id = serde_json::from_str::<Value>(message).ok();
            let id = id.and_then(|m| m.get("id")?.as_u64());
            (id, error(error_code::BAD_FRAME, "the request is not valid"))
        }
    };
    match id {
        Some(id) => ControlMessage::Reply(ControlReply { id, result }),
        None => link_error(error_code::BAD_FRAME, "the message is not a request"),
    }
}

/// The details are only for the log on this Mac, and only if something there needs a look.
fn refusal(e: &Error) -> ControlResult {
    if let ErrorKind::CannotStart
    | ErrorKind::OldJackRuns
    | ErrorKind::FolderReplaced
    | ErrorKind::NotRecorded
    | ErrorKind::Unreadable = e.kind
    {
        note(&format!("{e}: {}", printable(e.detail())));
    }
    error(e.kind.code(), &e.to_string())
}

async fn carry_out(
    op: ControlOp,
    manager: &Manager,
    device: Device,
) -> Result<ControlResult, Error> {
    let this = manager.clone();
    match op {
        ControlOp::ListProjects => {
            let projects = blocking(move || Ok(this.projects())).await?;
            Ok(ControlResult::Projects { projects })
        }
        ControlOp::ListSessions => {
            let list = move || Ok(this.list().iter().map(|s| info(&this, s)).collect());
            let sessions = blocking(list).await?;
            Ok(ControlResult::Sessions { sessions })
        }
        ControlOp::StartSession { project, name } => {
            let prepare = move || {
                let folder = this.project(&project)?;
                let new = this.new_session(name.as_deref(), folder)?;
                let id = new.id().to_string();
                let session = audit::Session {
                    id: &id,
                    name: new.name(),
                };
                let recorded = record(&this, &device, Action::Started { session })?;
                Ok((recorded, new))
            };
            let (recorded, new) = blocking(prepare).await?;
            let session = manager.start(recorded, new).await?;
            for warning in session.warnings() {
                note(&printable(warning));
            }
            let this = manager.clone();
            let session = blocking(move || Ok(info(&this, &session))).await?;
            Ok(ControlResult::Started { session })
        }
        ControlOp::RenameSession { session, name } => {
            let rename = move || {
                let new = this.new_name(known(&session)?, &name)?;
                let (id, old) = (new.session().id().to_string(), new.session().name());
                let session = audit::Session {
                    id: &id,
                    name: &old,
                };
                let new_name = new.name();
                let recorded = record(&this, &device, Action::Renamed { session, new_name })?;
                Ok(info(&this, &*new.save(recorded)?))
            };
            let session = blocking(rename).await?;
            Ok(ControlResult::Renamed { session })
        }
        ControlOp::StopSession { session } => {
            let session = manager.get(known(&session)?)?;
            if session.state() == State::Stopped {
                return Err(Error::new(ErrorKind::NotRunning, "already ended"));
            }
            let (id, name) = (session.id().to_string(), session.name());
            let stop = move || {
                let session = audit::Session {
                    id: &id,
                    name: &name,
                };
                record(&this, &device, Action::Stopped { session })
            };
            let recorded = blocking(stop).await?;
            session.stop(recorded).await?;
            Ok(ControlResult::Stopped)
        }
        // If it runs already, that is what the client wants to hear, whoever resumed it.
        ControlOp::ResumeSession { session } => {
            let id = known(&session)?;
            let resume = move |session: &Session| {
                let (id, name) = (session.id().to_string(), session.name());
                let session = audit::Session {
                    id: &id,
                    name: &name,
                };
                record(&this, &device, Action::Resumed { session })
            };
            let session = manager.resume(id, resume).await?;
            for warning in session.warnings() {
                note(&printable(warning));
            }
            let this = manager.clone();
            let session = blocking(move || Ok(info(&this, &session))).await?;
            Ok(ControlResult::Resumed { session })
        }
    }
}

fn known(session: &str) -> Result<uuid::Uuid, Error> {
    let unknown = || Error::new(ErrorKind::NoSuchSession, "not an id of a session");
    session_id(session).ok_or_else(unknown)
}

/// Waits for the disk.
fn record(manager: &Manager, device: &Device, action: Action<'_>) -> Result<Recorded, Error> {
    let recorded = manager.audit().record(Who::device(device), action);
    recorded.map_err(|e| Error::new(ErrorKind::NotRecorded, format!("{e:#}")))
}

/// Can read files.
fn info(manager: &Manager, session: &Session) -> SessionInfo {
    // One with a damaged log must not keep the others from being listed.
    let seq = session.newest().unwrap_or_else(|e| {
        note(&format!("{e}: {}", printable(e.detail())));
        0
    });
    SessionInfo {
        session: session.id().to_string(),
        name: session.name(),
        project: manager.project_of(session),
        started_at: session.started_at(),
        running: session.state() != State::Stopped,
        seq,
    }
}
