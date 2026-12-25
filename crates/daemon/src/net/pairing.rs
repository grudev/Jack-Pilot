//! The port for devices that are not paired yet.
//!
//! Any key completes the handshake here, so the port is only open while somebody at the Mac waits for a
//! device. It follows the same addresses as the main entrance, and has the same limits for strangers. It
//! reads one small message from each connection and decides nothing by itself.

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::sync::Arc;

use anyhow::{bail, Result};
use futures_util::{SinkExt, StreamExt};
use jack_pilot_proto::tls::server_config;
use jack_pilot_proto::wire::{path, PairReply, PairRequest};
use jack_pilot_proto::{Fingerprint, Identity};
use tokio::net::TcpStream;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{interval_at, timeout, timeout_at, Instant, MissedTickBehavior};
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::handshake::server::Request;
use tokio_tungstenite::tungstenite::http::StatusCode;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};

use super::conn::{handshake, hang_up, target, Refused, Socket};
use super::listen::{Door, Listeners, Source};
use super::live::{Slot, Slots};
use super::strangers::{Clerk, Strangers};
use super::{Limits, Log};
use crate::state::Listen;

/// Far more than a request with the longest name needs.
const MAX_REQUEST: usize = 4 << 10;

pub(crate) struct PortOptions {
    pub listen: Listen,
    pub port: u16,
    pub source: Source,
    /// `handshake` is the time for the whole request here, from the start of the connection.
    pub limits: Limits,
    pub log: Log,
}

/// Whether a request is good enough to ask a person about it. The reason goes to the device, which is
/// still a stranger, and into the logs. So it never repeats anything from the request.
type Judge = Box<dyn Fn(&PairRequest) -> Result<(), &'static str> + Send + Sync>;

/// A device whose request was good. It waits for the answer, and dropping this refuses it.
pub(crate) struct Candidate {
    /// Of the key that it has proved to hold.
    pub device: Fingerprint,
    pub name: String,
    answer: oneshot::Sender<PairReply>,
}

impl Candidate {
    /// False if the device is known to have gone away. Its last message can also get lost unnoticed.
    pub fn answer(self, reply: PairReply) -> bool {
        self.answer.send(reply).is_ok()
    }
}

/// The open port. Dropping it closes it too, but only [`PairPort::close`] waits for that.
pub(crate) struct PairPort {
    /// Where it listened when it was opened.
    pub listening: Vec<SocketAddr>,
    candidates: mpsc::Receiver<Candidate>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl PairPort {
    pub async fn open(
        identity: &Identity,
        audit: crate::audit::Audit,
        options: PortOptions,
        judge: impl Fn(&PairRequest) -> Result<(), &'static str> + Send + Sync + 'static,
    ) -> Result<Self> {
        let limits = options.limits;
        // Whose key it is only matters later. That there is one, and that the device holds it, is
        // checked for every key.
        let tls = server_config(identity, |_| true)?;
        let (strangers, clerk) = Strangers::new(limits.refusals, audit, options.log.clone());
        let (found, candidates) = mpsc::channel(1);
        let waiter = Arc::new(Waiter {
            tls: tls.into(),
            judge: Box::new(judge),
            found,
            slots: Slots::new(limits.unfinished, limits.unfinished_per_address),
            strangers,
            limits,
            log: options.log,
        });
        let mut listeners = Listeners {
            listen: options.listen,
            port: options.port,
            source: options.source,
            server: waiter,
            listening: watch::Sender::default(),
            open: BTreeMap::new(),
            failing: BTreeMap::new(),
        };
        listeners.follow().await;
        let listening = listeners.listening.borrow().clone();
        if listening.is_empty() {
            let why: Vec<_> = listeners.failing.into_values().collect();
            if why.is_empty() {
                bail!("this Mac has none of the addresses to listen on now. Is it connected?");
            }
            bail!("the port for pairing cannot be opened: {}", why.join("; "));
        }

        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(run(listeners, clerk, stopped));
        Ok(Self {
            listening,
            candidates,
            stop,
            task,
        })
    }

    /// The next device with a good request. `None` if the port has failed.
    pub async fn next(&mut self) -> Option<Candidate> {
        self.candidates.recv().await
    }

    /// Returns when nothing listens any more. A device that waits for its answer still gets it.
    pub async fn close(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn run(mut listeners: Listeners<Waiter>, clerk: Clerk, mut stopped: oneshot::Receiver<()>) {
    let limits = listeners.server.limits.clone();
    let clerk = tokio::spawn(clerk.run(limits.refusals_window));
    let mut check = interval_at(Instant::now() + limits.check_every, limits.check_every);
    check.set_missed_tick_behavior(MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            // Also when the `PairPort` is dropped.
            _ = &mut stopped => break,
            _ = check.tick() => listeners.follow().await,
        }
    }
    listeners.close_all().await;
    listeners.server.strangers.stop();
    let _ = timeout(limits.stop, clerk).await;
}

/// What the connections share.
struct Waiter {
    tls: TlsAcceptor,
    judge: Judge,
    found: mpsc::Sender<Candidate>,
    limits: Limits,
    log: Log,
    slots: Arc<Slots>,
    strangers: Strangers,
}

impl Door for Waiter {
    fn slots(&self) -> &Arc<Slots> {
        &self.slots
    }

    fn strangers(&self) -> &Strangers {
        &self.strangers
    }

    fn log(&self) -> &Log {
        &self.log
    }

    /// The slot stays taken to the end. Everybody here is a stranger, also while they are told why they
    /// are refused.
    async fn client(self: Arc<Self>, tcp: TcpStream, _slot: Slot) {
        let _ = tcp.set_nodelay(true);
        let deadline = Instant::now() + self.limits.handshake;
        let opening = handshake(&self.tls, tcp, MAX_REQUEST, is_pairing);
        let (mut ws, device) = match timeout_at(deadline, opening).await {
            Ok(Ok((ws, device, ()))) => (ws, device),
            Ok(Err(Refused::Device(device, why))) => {
                return self.strangers.refused_pairing(device, why);
            }
            Ok(Err(Refused::Stranger(why))) => return self.strangers.other(why),
            Ok(Err(Refused::Key)) => return self.strangers.other("its key was refused"),
            Err(_) => return self.strangers.other("the handshake took too long"),
        };
        let request = match timeout_at(deadline, first_message(&mut ws)).await {
            Ok(Ok(request)) => (self.judge)(&request).map(|()| request),
            Ok(Err(why)) => Err(why),
            Err(_) => Err("the request took too long"),
        };
        let name = match request {
            Ok(request) => request.device_name,
            Err(reason) => {
                self.strangers.refused_pairing(device, reason);
                return self.finish(ws, refused(reason)).await;
            }
        };

        let _ = timeout(self.limits.linger, send(&mut ws, &PairReply::Confirming)).await;
        let (answer, answered) = oneshot::channel();
        let candidate = Candidate {
            device,
            name,
            answer,
        };
        // If nobody takes it any more, the candidate is dropped, and so refused.
        let _ = self.found.send(candidate).await;
        let reply = tokio::select! {
            reply = answered => reply.unwrap_or_else(|_| refused("the pairing was stopped")),
            () = gone(&mut ws) => return,
        };
        self.finish(ws, reply).await;
    }
}

impl Waiter {
    async fn finish(&self, mut ws: Socket, reply: PairReply) {
        let last = async {
            send(&mut ws, &reply).await;
            let frame = CloseFrame {
                code: CloseCode::Normal,
                reason: "".into(),
            };
            hang_up(&mut ws, Some(frame)).await;
        };
        let _ = timeout(self.limits.linger, last).await;
    }
}

pub(crate) fn refused(reason: &str) -> PairReply {
    PairReply::Refused {
        reason: reason.into(),
    }
}

fn is_pairing(request: &Request) -> Result<(), StatusCode> {
    match target(request)?.as_str() {
        path::PAIR => Ok(()),
        _ => Err(StatusCode::NOT_FOUND),
    }
}

async fn first_message(ws: &mut Socket) -> Result<PairRequest, &'static str> {
    loop {
        match ws.next().await {
            Some(Ok(Message::Text(text))) => {
                // Without the error, which can quote the secret.
                return serde_json::from_str(&text).map_err(|_| "the request is not valid");
            }
            Some(Ok(Message::Ping(_) | Message::Pong(_))) => {}
            Some(Err(WsError::Capacity(_))) => return Err("the request is too large"),
            Some(Ok(Message::Close(_))) | None => return Err("it left without a request"),
            Some(Ok(_) | Err(_)) => return Err("the request is not valid"),
        }
    }
}

/// Returns when the device has gone away. One that sends more than its one request counts as gone too.
async fn gone(ws: &mut Socket) {
    while let Some(Ok(Message::Ping(_) | Message::Pong(_))) = ws.next().await {}
}

async fn send(ws: &mut Socket, reply: &PairReply) {
    if let Ok(text) = serde_json::to_string(reply) {
        let _ = ws.send(text.into()).await;
    }
}
