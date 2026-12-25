//! What strangers do is worth a line in the log, but they can do it as often as they like. So only a
//! few lines in a time are written, and then one that says how many were left out.
//!
//! That the daemon cannot tell who is a stranger goes the same way, because anybody can make it say so.
//! It has a count of its own and no entry in the audit log: it says nothing about who knocked.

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
    pairings: Quota,
    others: Quota,
    errors: Quota,
}

enum Event {
    Key(Fingerprint),
    Pairing(Fingerprint, &'static str),
    Other(&'static str),
    CannotTell,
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

    /// The reason is one of ours, and never what the stranger sent.
    pub fn refused_pairing(&self, key: Fingerprint, reason: &'static str) {
        if lock(&self.quotas).pairings.take(self.limit) {
            let _ = self.events.send(Event::Pairing(key, reason));
        }
    }

    pub fn other(&self, what: &'static str) {
        if lock(&self.quotas).others.take(self.limit) {
            let _ = self.events.send(Event::Other(what));
        }
    }

    /// An error of the daemon, and not of whoever knocked.
    pub fn cannot_tell(&self) {
        if lock(&self.quotas).errors.take(self.limit) {
            let _ = self.events.send(Event::CannotTell);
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
                    let device = Device {
                        name: None,
                        fingerprint: key,
                    };
                    self.record(Who::Device(device), Action::RefusedKey).await;
                }
                Some(Event::Pairing(key, reason)) => {
                    (self.log)(&format!("refused to pair {}: {reason}", key.short()));
                    let device = Device {
                        name: None,
                        fingerprint: key,
                    };
                    let action = Action::PairingRefused { reason };
                    self.record(Who::Device(device), action).await;
                }
                Some(Event::Other(what)) => (self.log)(&format!("refused a connection: {what}")),
                Some(Event::CannotTell) => (self.log)(
                    "error: the list of devices cannot be used after an earlier error, so nobody gets in. \
                     No device was removed. Start the daemon again",
                ),
                Some(Event::Stop) | None => return self.renew().await,
            }
        }
    }

    async fn renew(&self) {
        let (keys, last_key, pairings, others, errors) = {
            let mut quotas = lock(&self.quotas);
            let last_key = quotas.last_key.take();
            let (keys, pairings) = (quotas.keys.renew(), quotas.pairings.renew());
            let (others, errors) = (quotas.others.renew(), quotas.errors.renew());
            (keys, last_key, pairings, others, errors)
        };
        if errors > 0 {
            (self.log)(&format!(
                "error: {errors} more connections failed without a usable list of devices"
            ));
        }
        if others > 0 {
            (self.log)(&format!("refused {others} more connections"));
        }
        if let Some(key) = last_key {
            (self.log)(&format!("refused {keys} more unknown keys"));
            let left_out = Action::RefusedKeysLeftOut {
                count: keys,
                last: key,
            };
            self.record(Who::ThisMachine, left_out).await;
        }
        if pairings > 0 {
            (self.log)(&format!("refused {pairings} more requests to pair"));
            let audit = self.audit.clone();
            self.write(move || {
                let reason = format!("{pairings} more requests, each not worth an entry");
                let action = Action::PairingRefused { reason: &reason };
                audit.record(Who::ThisMachine, action).map(drop)
            })
            .await;
        }
    }

    async fn record(&self, who: Who<'static>, action: Action<'static>) {
        let audit = self.audit.clone();
        self.write(move || audit.record(who, action).map(drop))
            .await;
    }

    async fn write(&self, write: impl FnOnce() -> anyhow::Result<()> + Send + 'static) {
        // The key is refused either way.
        if let Ok(Err(e)) = tokio::task::spawn_blocking(write).await {
            (self.log)(&format!("{e:#}"));
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{json, Value};

    use super::*;
    use crate::state::tests::{open, private_tempdir};

    #[tokio::test]
    async fn audit_left_out_refusals_have_their_own_action() {
        let tmp = private_tempdir();
        let audit = open(tmp.path()).unwrap().audit();
        let (strangers, clerk) = Strangers::new(1, audit, Arc::new(|_| {}));
        for key in 1..=4 {
            strangers.refused_key(Fingerprint([key; 32]));
        }
        strangers.stop();
        clerk.run(Duration::from_secs(3600)).await;

        let log = std::fs::read_to_string(tmp.path().join("audit.log")).unwrap();
        let entries: Vec<Value> = log
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        let actions: Vec<_> = entries.iter().map(|e| &e["action"]).collect();
        let expected = ["log_created", "refused_key", "refused_keys_left_out"];
        assert_eq!(actions, expected);
        let expected = json!({
            "ts": entries[2]["ts"],
            "who": "this machine",
            "action": "refused_keys_left_out",
            "count": 3,
            "last": "0404-0404-0404-0404",
        });
        assert_eq!(entries[2], expected);
    }
}
