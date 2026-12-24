//! What strangers do is worth a line in the log, but they can do it as often as they like. So only a
//! few lines in a time are written, and then one that says how many were left out.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jack_pilot_proto::Fingerprint;
use tokio::sync::mpsc;
use tokio::time::{interval, MissedTickBehavior};

use super::Log;
use crate::audit::{Action, Audit, Device, Who};

#[derive(Default)]
struct Quota {
    used: u32,
    left_out: u64,
}

impl Quota {
    fn take(&mut self, limit: u32) -> bool {
        let free = self.used < limit;
        if free {
            self.used += 1;
        } else {
            self.left_out += 1;
        }
        free
    }

    /// Starts over, and returns how many were left out.
    fn renew(&mut self) -> u64 {
        std::mem::take(self).left_out
    }
}

#[derive(Default)]
struct Quotas {
    keys: Quota,
    /// Of the last key that was left out.
    last_key: Option<Fingerprint>,
    others: Quota,
}

enum Event {
    Key(Fingerprint),
    Other(&'static str),
    Stop,
}

/// Takes the reports. It never waits, so the TLS handshake can use it.
#[derive(Clone)]
pub(super) struct Strangers {
    limit: u32,
    quotas: Arc<Mutex<Quotas>>,
    /// Without a bound of its own, because the quotas are one: only [`Clerk::run`] renews them, and
    /// it does so after it has caught up.
    events: mpsc::UnboundedSender<Event>,
}

impl Strangers {
    pub fn new(limit: u32, audit: Audit, log: Log) -> (Self, Clerk) {
        let (events, inbox) = mpsc::unbounded_channel();
        let quotas = Arc::<Mutex<Quotas>>::default();
        let clerk = Clerk {
            inbox,
            quotas: quotas.clone(),
            audit,
            log,
        };
        let strangers = Self {
            limit,
            quotas,
            events,
        };
        (strangers, clerk)
    }

    pub fn refused_key(&self, key: Fingerprint) {
        let mut quotas = lock(&self.quotas);
        if quotas.keys.take(self.limit) {
            let _ = self.events.send(Event::Key(key));
        } else {
            quotas.last_key = Some(key);
        }
    }

    pub fn other(&self, what: &'static str) {
        if lock(&self.quotas).others.take(self.limit) {
            let _ = self.events.send(Event::Other(what));
        }
    }

    /// Makes the clerk write down what is left and end.
    pub fn stop(&self) {
        let _ = self.events.send(Event::Stop);
    }
}

fn lock(quotas: &Mutex<Quotas>) -> MutexGuard<'_, Quotas> {
    quotas.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Writes the reports down, apart from the connections, because the audit log waits for the disk.
pub(super) struct Clerk {
    inbox: mpsc::UnboundedReceiver<Event>,
    quotas: Arc<Mutex<Quotas>>,
    audit: Audit,
    log: Log,
}

impl Clerk {
    pub async fn run(mut self, window: Duration) {
        let mut renewal = interval(window);
        renewal.set_missed_tick_behavior(MissedTickBehavior::Delay);
        loop {
            let event = tokio::select! {
                biased;
                event = self.inbox.recv() => event,
                _ = renewal.tick() => {
                    self.renew().await;
                    continue;
                }
            };
            match event {
                Some(Event::Key(key)) => {
                    (self.log)(&format!("refused an unknown key: {}", key.short()));
                    self.record(None, key).await;
                }
                Some(Event::Other(what)) => (self.log)(&format!("refused a connection: {what}")),
                Some(Event::Stop) | None => return self.renew().await,
            }
        }
    }

    async fn renew(&self) {
        let (keys, last_key, others) = {
            let mut quotas = lock(&self.quotas);
            let last_key = quotas.last_key.take();
            (quotas.keys.renew(), last_key, quotas.others.renew())
        };
        if others > 0 {
            (self.log)(&format!("refused {others} more connections"));
        }
        if let Some(key) = last_key {
            (self.log)(&format!("refused {keys} more unknown keys"));
            // The log has no field for a number. A refused key never comes with a name, so nobody can
            // take this for one.
            let note = format!("({keys} more refused keys, this one was the last)");
            self.record(Some(note), key).await;
        }
    }

    async fn record(&self, name: Option<String>, fingerprint: Fingerprint) {
        let audit = self.audit.clone();
        let write = move || {
            let name = name.as_deref();
            let who = Who::Device(Device { name, fingerprint });
            audit.record(who, Action::RefusedKey).map(drop)
        };
        // The key is refused either way.
        if let Ok(Err(e)) = tokio::task::spawn_blocking(write).await {
            (self.log)(&format!("{e:#}"));
        }
    }
}
