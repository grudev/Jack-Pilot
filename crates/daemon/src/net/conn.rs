//! One connection: mutual TLS, then the WebSocket upgrade, then messages for the handler.

use std::fmt;
use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use futures_util::future::BoxFuture;
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use jack_pilot_proto::tls::{is_refused_key, Trust};
use jack_pilot_proto::wire::{error_code, path, ControlLink};
use jack_pilot_proto::{Fingerprint, MAX_CLIENT_FRAME, MAX_DAEMON_FRAME};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, watch, OwnedSemaphorePermit, Semaphore, TryAcquireError};
use tokio::task::JoinHandle;
use tokio::time::{interval_at, timeout, Instant, MissedTickBehavior};
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::http::{header, StatusCode};
use tokio_tungstenite::tungstenite::protocol::frame::coding::{CloseCode, Data, OpCode};
use tokio_tungstenite::tungstenite::protocol::frame::Frame;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Bytes, Error as WsError, Message, Utf8Bytes};
use tokio_tungstenite::{accept_hdr_async_with_config, WebSocketStream};

use super::listen::Door;
use super::live::{end, End, Live, Over, Slot, Slots};
use super::progress::Metered;
use super::strangers::Strangers;
use super::{Limits, Log};
use crate::audit::{Action, Audit, Who};
use crate::devices::Devices;

pub(super) type Socket = WebSocketStream<TlsStream<Metered>>;

/// Far longer than any real session id.
const MAX_SESSION_ID: usize = 64;
/// Messages the handler has not taken yet, each at most [`MAX_CLIENT_FRAME`].
const INCOMING: usize = 16;
/// A long message leaves in pieces of this size. In between there is room for a ping, and each piece
/// that gets through shows that the client is only slow and not stuck.
const PIECE: usize = 64 << 10;
/// What the WebSocket library may hold back for a client that does not read. Its replies to pings go
/// past the queue, straight into its own buffer, and without this that buffer has no limit. When it is
/// full, further replies are dropped. It has to be more than the 128 KiB that the library collects
/// before it writes, and leaves room for a piece on top.
const WRITE_BUFFER: usize = 256 << 10;
/// What a message counts in the queue at least, so that many tiny ones fill it too.
const MIN_COST: usize = 512;
/// How long a revoked device may take to say goodbye. Until then it could still read what was already
/// on its way to it.
const REVOKED_LINGER: Duration = Duration::from_millis(500);

/// Which kind of connection the client asked for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Path {
    Control,
    /// With the id from the path. There may be no such session.
    Session(String),
}

impl fmt::Display for Path {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        // Without the id, which is of no use in a log.
        f.write_str(match self {
            Self::Control => "control",
            Self::Session(_) => "session",
        })
    }
}

/// An accepted connection of a paired device.
pub struct Connection {
    pub device: Fingerprint,
    pub path: Path,
    pub incoming: Incoming,
    pub outgoing: Outgoing,
    /// Where the daemon listens, always the current list.
    pub listening: watch::Receiver<Vec<SocketAddr>>,
    /// All paired devices and their connections, not only this one.
    pub devices: Devices,
    pub live: Live,
}

/// Gets each accepted connection. The connection closes when the handler has returned and every clone of
/// its [`Outgoing`] is dropped, after the queued messages are sent. If it closes earlier, the handler is not stopped, so that it can end
/// what it has begun: [`Incoming::next`] returns `None`, and then it should return.
pub type Handler = Arc<dyn Fn(Connection) -> BoxFuture<'static, ()> + Send + Sync>;

/// The messages from the client.
pub struct Incoming {
    queue: mpsc::Receiver<Utf8Bytes>,
    over: watch::Receiver<Option<End>>,
}

impl Incoming {
    /// The next message, not decoded yet. `None` when the connection is over. A device that is revoked
    /// gets nothing more handled, not even what it has already sent.
    pub async fn next(&mut self) -> Option<Utf8Bytes> {
        let message = self.queue.recv().await?;
        self.over.borrow().is_none().then_some(message)
    }
}

/// The way to the client. The queue is bounded in bytes, whatever the client does.
#[derive(Clone)]
pub struct Outgoing {
    queue: mpsc::UnboundedSender<Queued>,
    room: Arc<Semaphore>,
    size: usize,
    over: Over,
    last: LastMessage,
}

/// Goes out when the device is revoked, past the queue, which is not sent any more then.
type LastMessage = Arc<OnceLock<String>>;

struct Queued {
    text: Bytes,
    _room: OwnedSemaphorePermit,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SendError {
    /// The connection is over.
    Closed,
    /// Over [`MAX_DAEMON_FRAME`]. The message was not sent; the connection stays.
    TooLarge,
}

impl fmt::Display for SendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Closed => "the connection is closed",
            Self::TooLarge => "the message is too large for the client",
        })
    }
}

impl std::error::Error for SendError {}

impl Outgoing {
    /// Queue a message, and wait for room if there is none. For a replay, which may be longer than the
    /// queue. It ends in any case: a client that takes nothing gets disconnected.
    pub async fn send(&self, text: String) -> Result<(), SendError> {
        let cost = self.cost(&text)?;
        let room = self.room.clone().acquire_many_owned(cost).await;
        self.push(text, room.map_err(|_| SendError::Closed)?)
    }

    /// Queue a message without waiting. If the queue is full, the connection closes: a client that far
    /// behind has to connect again and catch up.
    pub fn try_send(&self, text: String) -> Result<(), SendError> {
        let cost = self.cost(&text)?;
        match self.room.clone().try_acquire_many_owned(cost) {
            Ok(room) => self.push(text, room),
            Err(TryAcquireError::NoPermits) => {
                end(&self.over, End::QueueFull);
                Err(SendError::Closed)
            }
            Err(TryAcquireError::Closed) => Err(SendError::Closed),
        }
    }

    /// Set the message that a device still gets if it is revoked now. It is not sent if another message
    /// is only half out, or if the connection is over already. Nothing can be queued after this.
    pub(crate) fn set_last(&self, text: String) {
        let _ = self.last.set(text);
    }

    fn cost(&self, text: &str) -> Result<u32, SendError> {
        if text.len() > MAX_DAEMON_FRAME {
            return Err(SendError::TooLarge);
        }
        // Never more than there is, or it would wait for ever.
        Ok(text.len().max(MIN_COST).min(self.size) as u32)
    }

    fn push(&self, text: String, room: OwnedSemaphorePermit) -> Result<(), SendError> {
        if self.last.get().is_some() {
            return Err(SendError::Closed);
        }
        let queued = Queued {
            text: text.into(),
            _room: room,
        };
        self.queue.send(queued).map_err(|_| SendError::Closed)
    }
}

/// What all connections share.
pub(super) struct Server {
    pub tls: TlsAcceptor,
    pub devices: Devices,
    pub audit: Audit,
    pub handler: Handler,
    pub limits: Limits,
    pub log: Log,
    pub live: Live,
    pub slots: Arc<Slots>,
    pub strangers: Strangers,
    pub listening: watch::Receiver<Vec<SocketAddr>>,
    /// How many accepted connections still have something to finish.
    pub running: watch::Sender<usize>,
}

struct Running<'a>(&'a watch::Sender<usize>);

impl<'a> Running<'a> {
    fn new(running: &'a watch::Sender<usize>) -> Self {
        running.send_modify(|n| *n += 1);
        Self(running)
    }
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        self.0.send_modify(|n| *n -= 1);
    }
}

/// Why there is no connection.
pub(super) enum Refused {
    /// Already reported where the key was checked.
    Key,
    /// Whoever it was did not prove to be a paired device.
    Stranger(&'static str),
    Device(Fingerprint, &'static str),
}

impl Door for Server {
    fn slots(&self) -> &Arc<Slots> {
        &self.slots
    }

    fn strangers(&self) -> &Strangers {
        &self.strangers
    }

    fn log(&self) -> &Log {
        &self.log
    }

    async fn client(self: Arc<Self>, tcp: TcpStream, slot: Slot) {
        // Small messages should leave at once. Without it they are only slower.
        let _ = tcp.set_nodelay(true);
        let opened = timeout(self.limits.handshake, self.handshake(tcp)).await;
        drop(slot);
        match opened.unwrap_or(Err(Refused::Stranger("the handshake took too long"))) {
            Ok((ws, device, path)) => self.serve(ws, device, path).await,
            Err(Refused::Key) => {}
            Err(Refused::Stranger(why)) => self.strangers.other(why),
            Err(Refused::Device(device, why)) => {
                (self.log)(&format!("refused {}: {why}", device.short()));
            }
        }
    }
}

impl Server {
    async fn handshake(&self, tcp: TcpStream) -> Result<(Socket, Fingerprint, Path), Refused> {
        handshake(&self.tls, tcp, MAX_CLIENT_FRAME, requested_path).await
    }

    async fn serve(&self, ws: Socket, device: Fingerprint, path: Path) {
        let _running = Running::new(&self.running);
        let Some(entry) = self.live.enter(device, self.limits.per_device) else {
            return self.goodbye(ws, End::Stopping, None).await;
        };
        // Asked again now that the connection is in the list. If the device was removed during its
        // handshake, either this notices, or whoever removed it finds the connection and closes it.
        match self.devices.trust(&device) {
            Trust::Paired => {
                self.devices.seen(&device);
                self.record(&entry.over, device).await;
            }
            Trust::NotPaired => end(&entry.over, End::Revoked),
            Trust::Unknown => {
                self.strangers.cannot_tell();
                end(&entry.over, End::CannotTell);
            }
        }
        let refused = *entry.over.borrow();
        if let Some(why) = refused {
            (self.log)(&format!("refused {}: {why:?}", device.short()));
            return self.goodbye(ws, why, None).await;
        }

        let short = device.short();
        (self.log)(&format!("{short} connected ({path})"));
        let handler = self.talk(ws, device, path, &entry.over).await;
        drop(entry);
        (self.log)(&format!("{short} disconnected"));
        if handler.await.is_err_and(|e| e.is_panic()) {
            (self.log)("a connection handler failed");
        }
    }

    /// A connection without an entry in the audit log must not be used.
    async fn record(&self, over: &Over, device: Fingerprint) {
        let devices = self.devices.list();
        let Some(device) = devices.into_iter().find(|d| d.fingerprint == device) else {
            return end(over, End::Revoked);
        };
        let audit = self.audit.clone();
        let write = move || {
            let recorded = audit.record(Who::device(&device), Action::Connected);
            recorded.map(drop)
        };
        match tokio::task::spawn_blocking(write).await {
            Ok(Ok(())) => {}
            Ok(Err(e)) => {
                (self.log)(&format!("{e:#}"));
                end(over, End::NotRecorded);
            }
            Err(_) => end(over, End::NotRecorded),
        }
    }

    /// Returns when the connection is closed, with the handler, which may still be busy.
    async fn talk(
        &self,
        ws: Socket,
        device: Fingerprint,
        path: Path,
        over: &Over,
    ) -> JoinHandle<()> {
        let (to_handler, incoming) = mpsc::channel(INCOMING);
        let (queue, mut outgoing) = mpsc::unbounded_channel();
        let room = Arc::new(Semaphore::new(self.limits.queue));
        let last = LastMessage::default();
        let sender = Outgoing {
            queue,
            room: room.clone(),
            size: self.limits.queue,
            over: over.clone(),
            last: last.clone(),
        };
        let connection = Connection {
            device,
            path,
            incoming: Incoming {
                queue: incoming,
                over: over.subscribe(),
            },
            outgoing: sender.clone(),
            listening: self.listening.clone(),
            devices: self.devices.clone(),
            live: self.live.clone(),
        };
        // In a task of its own, so that a slow handler does not hold up the pings.
        // It holds on to one sender, so that a handler that only listens can drop its own.
        let handler = (self.handler)(connection);
        let handler = tokio::spawn(async move {
            handler.await;
            drop(sender);
        });

        let blocked = ws.get_ref().get_ref().0.blocked();
        let (mut sink, mut stream) = ws.split();
        let unanswered = AtomicU32::new(0);
        let mid_message = AtomicBool::new(false);
        let mut told = over.subscribe();
        // In a random order each time. A task may only do so much at once, and a client that sends without
        // a pause uses all of that up in `read`. If that always came first, nothing else would get a
        // turn: no ping and no time limit.
        let talking = async {
            tokio::select! {
                why = self.read(&mut stream, to_handler, &unanswered) => why,
                why = self.write(&mut sink, &mut outgoing, &unanswered, &mid_message) => why,
                () = blocked.stalled(self.limits.stall) => End::Stalled,
            }
        };
        let why = tokio::select! {
            biased;
            why = told.wait_for(Option::is_some) => why.ok().and_then(|w| *w).unwrap_or(End::Lost),
            why = talking => why,
        };
        // The handler can notice a removal a moment before the connection is told of it.
        let gone = why == End::Finished && self.devices.trust(&device) == Trust::NotPaired;
        let why = if gone { End::Revoked } else { why };
        // The queue goes first, or a handler that waits for room could still add to it.
        drop(outgoing);
        room.close();

        if let Ok(ws) = sink.reunite(stream) {
            let last = match why {
                // On a session connection this error looks the same.
                End::TooLarge => serde_json::to_string(&ControlLink::Error {
                    code: error_code::TOO_LARGE.into(),
                    message: "the message is over the size limit".into(),
                })
                .ok(),
                End::Revoked => last.get().cloned(),
                _ => None,
            };
            // In the middle of another message only the close frame can be sent.
            let last = last.filter(|_| !mid_message.into_inner());
            self.goodbye(ws, why, last).await;
        }
        handler
    }

    /// Hands the messages on until there are no more.
    async fn read(
        &self,
        stream: &mut SplitStream<Socket>,
        handler: mpsc::Sender<Utf8Bytes>,
        unanswered: &AtomicU32,
    ) -> End {
        loop {
            let message = match stream.next().await {
                Some(Ok(message)) => message,
                Some(Err(WsError::Capacity(_))) => return End::TooLarge,
                Some(Err(WsError::Utf8(_))) => return End::Malformed,
                Some(Err(WsError::Protocol(e))) if !is_broken_off(&e) => return End::Malformed,
                Some(Err(_)) | None => return End::Lost,
            };
            // Whatever it is, the client is there.
            unanswered.store(0, Ordering::Relaxed);
            let text = match message {
                Message::Text(text) => text,
                // No message is binary. The handler gets an empty text, which is not JSON either, and
                // so it answers this like any other bad message.
                Message::Binary(_) => Utf8Bytes::default(),
                Message::Close(_) => return End::Left,
                // The library answers pings by itself.
                _ => continue,
            };
            // Nothing is read while this waits, so the client has to wait too. An error only means that
            // the handler does not want any more messages; it may still be sending.
            if timeout(self.limits.stall, handler.send(text))
                .await
                .is_err()
            {
                return End::QueueFull;
            }
        }
    }

    /// Sends the queue and the pings. Ends when the handler is done and everything is sent.
    async fn write(
        &self,
        sink: &mut SplitSink<Socket, Message>,
        queue: &mut mpsc::UnboundedReceiver<Queued>,
        unanswered: &AtomicU32,
        mid_message: &AtomicBool,
    ) -> End {
        let every = self.limits.ping_every;
        let mut pings = interval_at(Instant::now() + every, every);
        pings.set_missed_tick_behavior(MissedTickBehavior::Delay);
        // The message that is being sent, and how much of it is gone.
        let mut current: Option<(Queued, usize)> = None;
        loop {
            let frame = tokio::select! {
                biased;
                _ = pings.tick() => {
                    if unanswered.fetch_add(1, Ordering::Relaxed) >= 2 {
                        return End::Silent;
                    }
                    Message::Ping(Bytes::new())
                }
                next = queue.recv(), if current.is_none() => {
                    let Some(next) = next else { return End::Finished };
                    current = Some((next, 0));
                    continue;
                }
                () = std::future::ready(()), if current.is_some() => {
                    let Some((message, sent)) = &mut current else { continue };
                    let kind = if *sent == 0 { Data::Text } else { Data::Continue };
                    let to = message.text.len().min(*sent + PIECE);
                    let last = to == message.text.len();
                    let piece = message.text.slice(*sent..to);
                    *sent = to;
                    // Set before the first piece goes out, because this can be cancelled at any time.
                    mid_message.store(true, Ordering::Relaxed);
                    Message::Frame(Frame::message(piece, OpCode::Data(kind), last))
                }
            };
            // Without a time limit here: `talk` watches whether anything leaves at all.
            match sink.send(frame).await {
                Ok(()) => {}
                Err(WsError::WriteBufferFull(_)) => return End::QueueFull,
                Err(_) => return End::Lost,
            }
            if current
                .as_ref()
                .is_some_and(|(message, sent)| *sent == message.text.len())
            {
                current = None;
                mid_message.store(false, Ordering::Relaxed);
            }
        }
    }

    /// Closes the connection so that the client learns why, after one last message.
    async fn goodbye(&self, mut ws: Socket, why: End, last: Option<String>) {
        let (code, reason) = match why {
            // There is nobody to tell.
            End::Lost | End::Stalled | End::Silent => return,
            End::Left | End::Finished => (CloseCode::Normal, ""),
            End::TooLarge => (CloseCode::Size, error_code::TOO_LARGE),
            End::Malformed => (CloseCode::Protocol, ""),
            End::QueueFull => (CloseCode::Again, "too slow"),
            End::Revoked => (CloseCode::Policy, "not paired"),
            End::Replaced => (CloseCode::Policy, "too many connections"),
            // Not the same as revoked: the client may try again.
            End::NotRecorded | End::CannotTell => (CloseCode::Error, ""),
            End::Stopping => (CloseCode::Away, ""),
        };
        let close = async {
            if let Some(last) = last {
                let _ = ws.send(last.into()).await;
            }
            let frame = CloseFrame {
                code,
                reason: reason.into(),
            };
            // The library has the reply to the client's own close frame ready.
            hang_up(&mut ws, (why != End::Left).then_some(frame)).await;
        };
        let linger = match why {
            End::Revoked => self.limits.linger.min(REVOKED_LINGER),
            _ => self.limits.linger,
        };
        let _ = timeout(linger, close).await;
    }
}

/// TLS and the WebSocket upgrade. `choose` picks what the client gets from what it asked for.
pub(super) async fn handshake<P>(
    tls: &TlsAcceptor,
    tcp: TcpStream,
    max_message: usize,
    choose: impl Fn(&Request) -> Result<P, StatusCode> + Unpin,
) -> Result<(Socket, Fingerprint, P), Refused> {
    let tls = tls.accept(Metered::new(tcp)).await.map_err(|e| {
        let e = e.get_ref().and_then(|e| e.downcast_ref());
        if e.is_some_and(is_refused_key) {
            Refused::Key
        } else {
            Refused::Stranger("the TLS handshake failed")
        }
    })?;
    let certs = tls.get_ref().1.peer_certificates();
    let key = certs.and_then(|certs| certs.first());
    let Some(Ok(device)) = key.map(Fingerprint::of_cert) else {
        return Err(Refused::Stranger("it has no key"));
    };

    // The size in a frame's header is checked against this before any of its data is read.
    let limits = WebSocketConfig::default()
        .max_message_size(Some(max_message))
        .max_frame_size(Some(max_message))
        .max_write_buffer_size(WRITE_BUFFER);
    let mut chosen = None;
    #[allow(clippy::result_large_err)] // The library wants it like this.
    let choose = |request: &Request, response: Response| {
        chosen = Some(choose(request).map_err(refusal)?);
        Ok(response)
    };
    let upgraded = accept_hdr_async_with_config(tls, choose, Some(limits)).await;
    match (upgraded, chosen) {
        (Ok(ws), Some(chosen)) => Ok((ws, device, chosen)),
        (Err(WsError::Http(_)), _) => Err(Refused::Device(device, "wrong path, or a browser")),
        _ => Err(Refused::Device(device, "the WebSocket handshake failed")),
    }
}

/// Without a frame, only what the library has ready is sent. The caller sets a time limit.
pub(super) async fn hang_up(ws: &mut Socket, frame: Option<CloseFrame>) {
    let _ = match frame {
        Some(frame) => ws.close(Some(frame)).await,
        None => ws.flush().await,
    };
    // If data from the client is still unread when the socket closes, the system resets the
    // connection, and the client may never see the close frame. So read until the client has closed its
    // side too.
    let tls = ws.get_mut();
    let _ = tls.shutdown().await;
    let mut rest = [0; 4096];
    while matches!(tls.read(&mut rest).await, Ok(n) if n > 0) {}
}

/// The client went away without a goodbye. The library counts that as an error in the protocol.
fn is_broken_off(e: &tokio_tungstenite::tungstenite::error::ProtocolError) -> bool {
    use tokio_tungstenite::tungstenite::error::ProtocolError;
    matches!(e, ProtocolError::ResetWithoutClosingHandshake)
}

/// The whole target, so that a query or a host in it is refused too.
pub(super) fn target(request: &Request) -> Result<String, StatusCode> {
    // Only browsers send it, and a web page has no business here.
    if request.headers().contains_key(header::ORIGIN) {
        return Err(StatusCode::FORBIDDEN);
    }
    Ok(request.uri().to_string())
}

fn requested_path(request: &Request) -> Result<Path, StatusCode> {
    let target = target(request)?;
    if target == path::CONTROL {
        return Ok(Path::Control);
    }
    let id = path::session_id(&target).filter(|id| id.len() <= MAX_SESSION_ID);
    let id = id.ok_or(StatusCode::NOT_FOUND)?;
    Ok(Path::Session(id.into()))
}

fn refusal(status: StatusCode) -> ErrorResponse {
    let mut response = ErrorResponse::new(None);
    *response.status_mut() = status;
    let headers = response.headers_mut();
    headers.insert(
        header::CONTENT_LENGTH,
        header::HeaderValue::from_static("0"),
    );
    headers.insert(
        header::CONNECTION,
        header::HeaderValue::from_static("close"),
    );
    response
}
