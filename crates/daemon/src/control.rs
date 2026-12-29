//! What clients ask for on a control connection: the projects, to list, start, resume, name and stop
//! sessions, to list and revoke devices, and to read the audit log. And what the daemon says by itself: what the
//! setup sends to a device to try it out, see [`Tests`], which session wants to be looked at, see
//! `events.rs`, and which other device was paired, see [`Devices::follow`].
//!
//! What changes something is in the audit log first, with the device that asked. If that fails, it does not
//! happen. A client names a project by a name from the list and a session by its id, and never a path. Where to
//! push events for a device is not in that log: it is about nobody but the device that asks, and it is secret.

use std::collections::HashMap;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jack_pilot_proto::wire::{
    error_code, ControlEvent, ControlLink, ControlMessage, ControlOp, ControlReply, ControlRequest,
    ControlResult, DeviceInfo, Incoming, PushSubscription, SessionInfo,
};
use jack_pilot_proto::{Fingerprint, PROTO};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::sync::{oneshot, watch};
use tokio::task::JoinSet;
use tokio::time::timeout;
use uuid::Uuid;

use crate::admin::printable;
use crate::audit::{self, Action, Recorded, Who};
use crate::devices::{Device, Devices, Revoked};
use crate::net::{last_event, Connection, Live, Outgoing, Path, SendError};
use crate::push::{Push, PushError};
use crate::session::{self, blocking, note, session_id, Error, ErrorKind, Manager, Session, State};

/// Requests of one connection that run at a time. The next one waits. A start or a stop can take many
/// seconds, and a person does not have more of them going than leaves room for a list.
const AT_ONCE: usize = 8;

/// Serves any connection of a paired device, by its path. `push` is `None` without a push server.
pub(crate) async fn handle(
    connection: Connection,
    manager: Manager,
    tests: Tests,
    push: Option<Push>,
) {
    match connection.path {
        Path::Control => serve(connection, manager, tests, push).await,
        Path::Session(_) => session::serve(connection, manager).await,
    }
}

/// What the person at the Mac sends to a device to try it out.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Test {
    Message,
    Notification,
}

/// How a test ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum Tested {
    Confirmed,
    /// The device has no control connection, and didn't get one in time.
    NotConnected,
    /// It was connected and didn't confirm, and then the last of its control connections ended, also of those
    /// that it opened after the test.
    WentAway,
    /// It is connected, but it didn't confirm in time.
    NoAnswer,
}

/// The tests that wait for a confirmation, and the control connections that can take one. A cheap handle:
/// every clone is the same list.
///
/// A test is in no log: nobody sent a prompt with it, or approved or denied anything.
#[derive(Clone, Default)]
pub(crate) struct Tests(Arc<Mutex<List>>);

#[derive(Default)]
struct List {
    next: u64,
    /// Those that are ready, by a number that is never used again.
    connections: HashMap<u64, (Fingerprint, Outgoing)>,
    /// By the id that only the device that was asked gets to know.
    open: HashMap<String, Open>,
    /// Told of each new connection.
    changed: watch::Sender<()>,
}

struct Open {
    device: Fingerprint,
    /// Dropped when the device has no connection any more.
    confirmed: oneshot::Sender<()>,
}

type Opened<'a> = (OpenId<'a>, oneshot::Receiver<()>, Vec<Outgoing>);

impl Tests {
    /// Sends a test to one device, on each control connection that it has, and waits for the confirmation. It
    /// may take up to `connect` until the device is connected, and then up to `answer`.
    pub async fn send(
        &self,
        device: &Fingerprint,
        test: Test,
        connect: Duration,
        answer: Duration,
    ) -> Tested {
        let mut changed = self.list().changed.subscribe();
        let connected = async {
            loop {
                changed.borrow_and_update();
                let opened = self.open(device);
                // The sender is in the list, so it is never gone.
                if opened.is_some() || changed.changed().await.is_err() {
                    return opened;
                }
            }
        };
        let Ok(Some((id, mut confirmed, connections))) = timeout(connect, connected).await else {
            return Tested::NotConnected;
        };

        let message = encode(&ControlMessage::Event(event(test, &id.0)));
        let sends = async {
            for to_client in connections {
                // An error means that this one is gone.
                let _ = to_client.send(message.clone()).await;
            }
            // How it ends, only `confirmed` tells.
            std::future::pending().await
        };
        let end = async {
            tokio::select! {
                biased;
                end = &mut confirmed => end,
                end = sends => end,
            }
        };
        match timeout(answer, end).await {
            Ok(Ok(())) => Tested::Confirmed,
            Ok(Err(_)) => Tested::WentAway,
            Err(_) => Tested::NoAnswer,
        }
    }

    /// Whether this was the confirmation of an open test. From anybody but the device that was asked it changes
    /// nothing.
    fn confirm(&self, test: &str, device: &Fingerprint) -> bool {
        let mut list = self.list();
        if list
            .open
            .get(test)
            .is_none_or(|open| open.device != *device)
        {
            return false;
        }
        let open = list.open.remove(test);
        open.is_some_and(|open| open.confirmed.send(()).is_ok())
    }

    /// A new test for a device, and the connections that it has now. `None` if it has none.
    ///
    /// Both in one step, so that a test is only open while the device is connected.
    fn open(&self, device: &Fingerprint) -> Option<Opened<'_>> {
        let mut list = self.list();
        let connections = list.connections.values().filter(|(d, _)| d == device);
        let connections: Vec<_> = connections
            .map(|(_, to_client)| to_client.clone())
            .collect();
        if connections.is_empty() {
            return None;
        }
        let (confirmed, wait) = oneshot::channel();
        let (id, device) = (Uuid::new_v4().to_string(), *device);
        list.open.insert(id.clone(), Open { device, confirmed });
        Some((OpenId(id, self), wait, connections))
    }

    /// From now on this connection gets the tests for its device, until the result is dropped.
    fn enter(&self, device: Fingerprint, to_client: Outgoing) -> Ready {
        let mut list = self.list();
        let number = list.next;
        list.next += 1;
        list.connections.insert(number, (device, to_client));
        list.changed.send_replace(());
        Ready(number, self.clone())
    }

    fn list(&self) -> MutexGuard<'_, List> {
        // No change here can panic halfway.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// A test is open until this is dropped, until it is confirmed, or until its device has no connection any more.
struct OpenId<'a>(String, &'a Tests);

impl Drop for OpenId<'_> {
    fn drop(&mut self) {
        self.1.list().open.remove(&self.0);
    }
}

/// A control connection that can take a test.
struct Ready(u64, Tests);

impl Drop for Ready {
    fn drop(&mut self) {
        let mut list = self.1.list();
        let Some((device, _)) = list.connections.remove(&self.0) else {
            return;
        };
        if !list.connections.values().any(|(d, _)| *d == device) {
            list.open.retain(|_, open| open.device != device);
        }
    }
}

fn event(test: Test, id: &str) -> ControlEvent {
    let id = id.into();
    match test {
        Test::Message => ControlEvent::TestMessage {
            id,
            text: "Messages from your Mac arrive here.".into(),
        },
        Test::Notification => ControlEvent::TestNotification {
            id,
            text: "Notifications from your Mac arrive here.".into(),
        },
    }
}

/// The connection that a request came on, and what only it knows.
#[derive(Clone)]
struct Here {
    to_client: Outgoing,
    devices: Devices,
    live: Live,
    tests: Tests,
    push: Option<Push>,
}

async fn serve(mut connection: Connection, manager: Manager, tests: Tests, push: Option<Push>) {
    let Some(hello) = connection.incoming.next().await else {
        return;
    };
    let here = Here {
        to_client: connection.outgoing,
        devices: connection.devices,
        live: connection.live,
        tests,
        push,
    };
    let to_client = here.to_client.clone();
    let mut listening = connection.listening;
    let last = match last_event(&hello) {
        Ok(last) => last,
        // It takes the place of `ready`, and then the connection closes.
        Err((code, message)) => {
            return drop(send(&to_client, &link_error(code, message)).await);
        }
    };
    // From here on, so that a client which knows that it is connected misses nothing.
    let mut events = manager.events().follow(last);
    let (missed, mut pairings) = here.devices.follow(&connection.device);
    let push = here.push.as_ref();
    let ready = ControlMessage::Link(ControlLink::Ready {
        proto: PROTO,
        push: push.map(|push| push.info(&connection.device)),
    });
    if send(&to_client, &ready).await.is_err()
        || send_addresses(&to_client, &mut listening).await.is_err()
    {
        return;
    }
    for device in missed {
        if send_paired(&to_client, device).await.is_err() {
            return;
        }
    }

    let ready = here.tests.enter(connection.device, to_client.clone());

    let mut running = JoinSet::new();
    'connection: loop {
        tokio::select! {
            message = connection.incoming.next(), if running.len() < AT_ONCE => {
                let Some(message) = message else { break };
                // It may have got another name in the meantime, or be gone.
                let Some(device) = manager.device(&connection.device) else { break };
                let (manager, here) = (manager.clone(), here.clone());
                running.spawn(async move {
                    let reply = answer(&message, &manager, device, &here).await;
                    // An error means that the client is gone.
                    let _ = send(&here.to_client, &reply).await;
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
            // A client that takes nothing holds up only its own connection here.
            new = events.next() => {
                for event in new {
                    let event = ControlMessage::Event(ControlEvent::Attention(event));
                    if send(&to_client, &event).await.is_err() {
                        break 'connection;
                    }
                }
            }
            Some(device) = pairings.recv() => {
                if send_paired(&to_client, device).await.is_err() {
                    break;
                }
            }
        }
    }
    // What has begun is in the audit log, so it is also done, with or without the client. That includes
    // a device that was revoked meanwhile: it does not get the replies, and starts nothing new.
    while running.join_next().await.is_some() {}
    // Only now, because one of them can be the confirmation of a test.
    drop(ready);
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

/// The name goes out as it is stored, and the client makes it safe to show.
async fn send_paired(to_client: &Outgoing, device: Device) -> Result<(), SendError> {
    let event = ControlEvent::DevicePaired {
        fingerprint: device.fingerprint,
        name: device.name,
        ts: device.paired_at,
    };
    send(to_client, &ControlMessage::Event(event)).await
}

async fn send(to_client: &Outgoing, message: &ControlMessage) -> Result<(), SendError> {
    to_client.send(encode(message)).await
}

pub(crate) fn encode(message: &ControlMessage) -> String {
    serde_json::to_string(message).expect("strings and numbers always encode")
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
async fn answer(message: &str, manager: &Manager, device: Device, here: &Here) -> ControlMessage {
    let (id, result) = match serde_json::from_str::<Incoming<ControlRequest>>(message) {
        Ok(Incoming::Known(request)) => {
            let id = request.id;
            let result = carry_out(id, request.op, manager, device, here).await;
            (Some(id), result.unwrap_or_else(|e| refusal(&e)))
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
    | ErrorKind::ModelSettings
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
    id: u64,
    op: ControlOp,
    manager: &Manager,
    device: Device,
    here: &Here,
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
        // A Jack that runs does not hear of this: we know of no way to tell it. Jack 0.2.5175 takes only
        // prompts on its input, and in a session like ours `/rename` goes to the model as one of them. The
        // private line, which that version does not have yet, takes `hello`, `say`, `ping`, `interrupt`,
        // `permission_reply` and `question_reply` (Jack's source of 24 December 2026). So the name that
        // people see is the daemon's, and the next resume starts Jack with it, as `--name`.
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
        ControlOp::ListDevices => Ok(list_devices(&device, here)),
        ControlOp::RevokeDevice { fingerprint } => {
            revoke(id, fingerprint, manager, device, here).await
        }
        ControlOp::ListAudit { before, limit } => list_audit(manager, before, limit).await,
        ControlOp::ConfirmTest { test } => {
            Ok(match here.tests.confirm(&test, &device.fingerprint) {
                true => ControlResult::Confirmed,
                false => error(error_code::NOT_PENDING, "this test is not open"),
            })
        }
        ControlOp::RegisterPush(to) => register_push(device.fingerprint, to, here).await,
        ControlOp::UnregisterPush => unregister_push(device.fingerprint, here).await,
    }
}

fn no_push() -> ControlResult {
    let message = "this Mac has no push server";
    error(error_code::NOT_RUNNING, message)
}

/// The path and what else is in the error is only for the log on this Mac.
fn push_not_saved(e: &anyhow::Error) -> ControlResult {
    note(&printable(&format!("{e:#}")));
    let message = "the Mac could not save this; try again";
    error(error_code::BUSY, message)
}

async fn register_push(
    device: Fingerprint,
    to: PushSubscription,
    here: &Here,
) -> Result<ControlResult, Error> {
    let Some(push) = here.push.clone() else {
        return Ok(no_push());
    };
    // Before anything is stored. None of these errors quotes what the device sent.
    let to = match push.check(&to) {
        Ok(to) => to,
        Err(e) => {
            let code = match e {
                PushError::Endpoint(_) => error_code::BAD_ENDPOINT,
                _ => error_code::BAD_FRAME,
            };
            return Ok(error(code, &e.to_string()));
        }
    };
    Ok(
        match blocking(move || Ok(push.register(&device, to))).await? {
            Ok(true) => ControlResult::PushRegistered,
            Ok(false) => error(error_code::NO_SUCH_DEVICE, "there is no such device"),
            Err(e) => push_not_saved(&e),
        },
    )
}

async fn unregister_push(device: Fingerprint, here: &Here) -> Result<ControlResult, Error> {
    if here.push.is_none() {
        return Ok(no_push());
    }
    let devices = here.devices.clone();
    let forget = move || Ok(devices.forget_push(&device, None));
    Ok(match blocking(forget).await? {
        Ok(()) => ControlResult::PushUnregistered,
        Err(e) => push_not_saved(&e),
    })
}

/// The names go out as they are stored, and the client makes them safe to show.
fn list_devices(asking: &Device, here: &Here) -> ControlResult {
    let about = |device: Device| DeviceInfo {
        connected: here.live.count(&device.fingerprint) > 0,
        this_device: device.fingerprint == asking.fingerprint,
        fingerprint: device.fingerprint,
        name: device.name,
        paired_at: device.paired_at,
        last_seen: device.last_seen,
    };
    let devices = here.devices.list().into_iter().map(about).collect();
    ControlResult::Devices { devices }
}

/// Reading is not an action, so it is not recorded. Any paired device may, as it may list devices.
async fn list_audit(
    manager: &Manager,
    before: Option<u64>,
    limit: Option<u64>,
) -> Result<ControlResult, Error> {
    let audit = manager.audit().clone();
    let limit = limit.unwrap_or(50).clamp(1, 100) as usize;
    let page = blocking(move || Ok(audit.page(before, limit))).await?;
    Ok(match page {
        Ok(Some(audit::Page { entries, next })) => ControlResult::Audit { entries, next },
        Ok(None) => {
            let what = "the audit log is another one now; load it again";
            error(error_code::BAD_FRAME, what)
        }
        // The path is only for the log on this Mac.
        Err(e) => {
            note(&printable(&format!("{e:#}")));
            error(error_code::BUSY, "the Mac cannot read the audit log now")
        }
    })
}

/// Until there are roles, any paired device may do this, so a stolen phone could revoke the others:
/// `jack-pilot devices` and `jack-pilot revoke` on the Mac are the way back.
async fn revoke(
    id: u64,
    fingerprint: Fingerprint,
    manager: &Manager,
    asking: Device,
    here: &Here,
) -> Result<ControlResult, Error> {
    let (this, here) = (manager.clone(), here.clone());
    let revoke = move || {
        // A device that revokes itself has no connection left for the reply, so it goes out with the end
        // of this one.
        let before_closing = |saved: &anyhow::Result<()>| {
            if fingerprint == asking.fingerprint {
                let result = revoked(saved.is_ok());
                let reply = ControlMessage::Reply(ControlReply { id, result });
                here.to_client.set_last(encode(&reply));
            }
        };
        let (by, live) = (Who::device(&asking), Some(&here.live));
        let done = here
            .devices
            .revoke(&fingerprint, by, this.audit(), live, before_closing);
        Ok(done)
    };
    let saved = match blocking(revoke).await? {
        Revoked::Done { saved, .. } => saved,
        Revoked::NotPaired(Ok(())) | Revoked::AskerNotPaired => {
            return Ok(error(error_code::NO_SUCH_DEVICE, "there is no such device"));
        }
        Revoked::NotPaired(not_saved) => not_saved,
        Revoked::NotRecorded(e) => {
            return Err(Error::new(ErrorKind::NotRecorded, format!("{e:#}")));
        }
    };
    if let Err(e) = &saved {
        note(&printable(&format!("{e:#}")));
    }
    Ok(revoked(saved.is_ok()))
}

fn revoked(saved: bool) -> ControlResult {
    if saved {
        return ControlResult::Revoked;
    }
    let message = "the device is refused now, but the Mac could not save that; try again";
    error(error_code::BUSY, message)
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
