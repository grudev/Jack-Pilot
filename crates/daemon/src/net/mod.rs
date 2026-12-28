//! The main entrance: TLS with the keys of both sides, then WebSocket.
//!
//! It listens on single private addresses and never on all interfaces. Only a paired key completes the
//! TLS handshake, and only then does anything read what the client says.

mod conn;
mod greeting;
mod listen;
mod live;
mod pairing;
mod progress;
mod strangers;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::future::Future;
use std::io::Write;
use std::net::SocketAddr;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{ensure, Result};
use jack_pilot_proto::tls::{server_config, Trust};
use tokio::sync::{oneshot, watch};
use tokio::task::JoinHandle;
use tokio::time::{interval_at, timeout, Instant, MissedTickBehavior};

pub use conn::{Connection, Handler, Incoming, Outgoing, Path, SendError};
pub(crate) use greeting::{check_hello, last_event, Refusal, NO_HELLO};
pub use listen::{this_machine, Present, Source};
pub use live::Live;
pub(crate) use pairing::{refused, Candidate, PairPort, PortOptions};

use crate::devices::Devices;
use crate::state::{may_listen_on, Config, Listen, State};
use conn::Server;
use listen::Listeners;
use live::Slots;
use strangers::Strangers;

/// Takes one line. It can hold paths with a person's name, so it never goes to a client.
pub type Log = Arc<dyn Fn(&str) + Send + Sync>;

pub struct Options {
    pub listen: Listen,
    /// 0 lets the system pick a free one for each address, for tests.
    pub port: u16,
    pub source: Source,
    pub handler: Handler,
    pub limits: Limits,
    pub log: Log,
}

impl Options {
    pub fn new<F, Fut>(config: &Config, handler: F) -> Self
    where
        F: Fn(Connection) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = ()> + Send + 'static,
    {
        Self {
            listen: config.listen.clone(),
            port: config.port,
            source: this_machine(),
            handler: Arc::new(move |connection| Box::pin(handler(connection))),
            limits: Limits::default(),
            log: to_stderr(),
        }
    }
}

pub(crate) fn to_stderr() -> Log {
    // Not `eprintln`, which panics when nobody reads it any more.
    Arc::new(|line| drop(writeln!(std::io::stderr(), "{line}")))
}

#[derive(Clone)]
pub struct Limits {
    /// How often to look for addresses that came or went.
    pub check_every: Duration,
    /// For the TLS handshake and the WebSocket upgrade together.
    pub handshake: Duration,
    /// Unfinished handshakes, in all and from one address.
    pub unfinished: usize,
    pub unfinished_per_address: usize,
    /// Live connections of one device: one for control and one for each session it follows.
    pub per_device: usize,
    /// After two pings without a reply, the connection closes when the next one is due.
    pub ping_every: Duration,
    /// How long a client may take nothing of what waits for it, whatever it sends in the meantime, and
    /// how long a handler may take nothing from a full queue.
    pub stall: Duration,
    /// Bytes that may wait for one client.
    pub queue: usize,
    /// How long a client may take to say goodbye.
    pub linger: Duration,
    /// How long all of them together may take when the daemon stops.
    pub stop: Duration,
    /// Log lines about strangers, of each kind, in one `refusals_window`.
    pub refusals: u32,
    pub refusals_window: Duration,
    /// How often to save when the devices were last seen.
    pub flush_every: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            check_every: Duration::from_secs(5),
            handshake: Duration::from_secs(10),
            unfinished: 64,
            unfinished_per_address: 8,
            per_device: 32,
            ping_every: Duration::from_secs(45),
            stall: Duration::from_secs(30),
            // Room for two messages of the largest size.
            queue: 2 * jack_pilot_proto::MAX_DAEMON_FRAME,
            linger: Duration::from_secs(5),
            stop: Duration::from_secs(3),
            refusals: 5,
            refusals_window: Duration::from_secs(60),
            flush_every: Duration::from_secs(300),
        }
    }
}

/// The open entrance. Dropping it closes it too, but only [`Entrance::close`] waits for that.
pub struct Entrance {
    live: Live,
    listening: watch::Receiver<Vec<SocketAddr>>,
    stop: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl Entrance {
    /// Listens on every wanted address that exists now. The others are added when they appear, so it is
    /// not an error if there is none yet.
    pub async fn open(state: &State, options: Options) -> Result<Self> {
        ensure!(
            options.listen.addresses.iter().all(may_listen_on),
            "a listen address is public or stands for all interfaces"
        );
        let limits = options.limits;
        let devices = state.devices();
        let (strangers, clerk) =
            Strangers::new(limits.refusals, state.audit(), options.log.clone());
        let (known, refused) = (devices.clone(), strangers.clone());
        let tls = server_config(&state.identity()?, move |key| {
            let trust = known.trust(key);
            match trust {
                Trust::Paired => {}
                Trust::NotPaired => refused.refused_key(*key),
                Trust::Unknown => refused.cannot_tell(),
            }
            trust
        })?;

        let (publish, listening) = watch::channel(Vec::new());
        let live = Live::default();
        let server = Arc::new(Server {
            tls: tls.into(),
            devices,
            audit: state.audit(),
            handler: options.handler,
            live: live.clone(),
            slots: Slots::new(limits.unfinished, limits.unfinished_per_address),
            strangers,
            listening: listening.clone(),
            running: watch::Sender::new(0),
            log: options.log,
            limits,
        });
        let mut listeners = Listeners {
            listen: options.listen,
            port: options.port,
            source: options.source,
            server: server.clone(),
            listening: publish,
            open: BTreeMap::new(),
            failing: BTreeMap::new(),
        };
        listeners.follow().await;

        let clerk = tokio::spawn(clerk.run(server.limits.refusals_window));
        let (stop, stopped) = oneshot::channel();
        let task = tokio::spawn(run(server, listeners, clerk, stopped));
        Ok(Self {
            live,
            listening,
            stop,
            task,
        })
    }

    /// The connections of each device.
    pub fn live(&self) -> Live {
        self.live.clone()
    }

    pub fn listening(&self) -> watch::Receiver<Vec<SocketAddr>> {
        self.listening.clone()
    }

    /// Closes everything and saves what is not on disk yet.
    pub async fn close(self) {
        let _ = self.stop.send(());
        let _ = self.task.await;
    }
}

async fn run(
    server: Arc<Server>,
    mut listeners: Listeners<Server>,
    clerk: JoinHandle<()>,
    mut stopped: oneshot::Receiver<()>,
) {
    let every = |period| {
        let mut ticks = interval_at(Instant::now() + period, period);
        ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
        ticks
    };
    let mut check = every(server.limits.check_every);
    let mut flush = every(server.limits.flush_every);
    loop {
        tokio::select! {
            // Also when the `Entrance` is dropped.
            _ = &mut stopped => break,
            _ = check.tick() => listeners.follow().await,
            // Not awaited: a slow disk must not hold up the addresses.
            _ = flush.tick() => drop(save(&server.devices, &server.log)),
        }
    }

    listeners.close_all().await;
    server.live.stop();
    let mut running = server.running.subscribe();
    let _ = timeout(server.limits.stop, running.wait_for(|n| *n == 0)).await;
    server.strangers.stop();
    let _ = timeout(server.limits.stop, clerk).await;
    let _ = save(&server.devices, &server.log).await;
}

fn save(devices: &Devices, log: &Log) -> JoinHandle<()> {
    let (devices, log) = (devices.clone(), log.clone());
    tokio::task::spawn_blocking(move || {
        if let Err(e) = devices.flush() {
            log(&format!("{e:#}"));
        }
    })
}
