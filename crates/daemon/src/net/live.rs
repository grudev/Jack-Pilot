//! Who is connected, and how many strangers may knock at once.

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jack_pilot_proto::Fingerprint;
use tokio::sync::watch;

/// Why a connection is over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum End {
    /// The client closed it.
    Left,
    /// It broke off.
    Lost,
    /// The handler is done.
    Finished,
    /// A message over the size limit.
    TooLarge,
    /// Not valid WebSocket.
    Malformed,
    /// A queue is full: one side is too slow for the other.
    QueueFull,
    /// The client takes no more data.
    Stalled,
    /// Pings stay without a reply.
    Silent,
    /// The device is no longer paired.
    Revoked,
    /// The daemon cannot tell whether the device is paired, because of an error of its own.
    CannotTell,
    /// The device has opened too many newer ones.
    Replaced,
    /// The daemon cannot record the connection.
    NotRecorded,
    /// The daemon stops.
    Stopping,
}

/// Set once, from outside or by the connection itself. From then on nothing more is handled.
pub(super) type Over = Arc<watch::Sender<Option<End>>>;

pub(super) fn end(over: &Over, why: End) {
    over.send_if_modified(|end| {
        let first = end.is_none();
        end.get_or_insert(why);
        first
    });
}

/// The live connections of each device. A cheap handle: every clone is the same list.
#[derive(Clone, Default)]
pub struct Live(Arc<Mutex<List>>);

#[derive(Default)]
struct List {
    stopped: bool,
    next: u64,
    /// By age, the oldest first.
    devices: HashMap<Fingerprint, BTreeMap<u64, Over>>,
}

impl Live {
    /// Close all connections of a device, at once: nothing it has sent is handled after this. Returns
    /// how many there were. Remove it from [`crate::devices::Devices`] first, or it just comes back.
    pub fn close(&self, device: &Fingerprint) -> usize {
        let connections = self.list().devices.remove(device).unwrap_or_default();
        for over in connections.values() {
            end(over, End::Revoked);
        }
        connections.len()
    }

    /// How many connections a device has.
    pub fn count(&self, device: &Fingerprint) -> usize {
        self.list().devices.get(device).map_or(0, BTreeMap::len)
    }

    /// `None` when the daemon is stopping. Over the limit the oldest connection goes, not the new one:
    /// a phone that lost its network leaves dead connections behind, and must not be locked out by them.
    pub(super) fn enter(&self, device: Fingerprint, limit: usize) -> Option<Entry> {
        let over = Over::default();
        let mut list = self.list();
        if list.stopped {
            return None;
        }
        let id = list.next;
        list.next += 1;
        let connections = list.devices.entry(device).or_default();
        connections.insert(id, over.clone());
        while connections.len() > limit.max(1) {
            if let Some((_, oldest)) = connections.pop_first() {
                end(&oldest, End::Replaced);
            }
        }
        Some(Entry {
            live: self.clone(),
            device,
            id,
            over,
        })
    }

    /// Close everything and let nobody in any more.
    pub(super) fn stop(&self) {
        let mut list = self.list();
        list.stopped = true;
        for over in list.devices.values().flat_map(BTreeMap::values) {
            end(over, End::Stopping);
        }
        list.devices.clear();
    }

    fn list(&self) -> MutexGuard<'_, List> {
        // Revoking must work even after a panic elsewhere. No change here can panic halfway.
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One live connection. It leaves the list when this is dropped.
pub(super) struct Entry {
    live: Live,
    device: Fingerprint,
    id: u64,
    pub over: Over,
}

impl Drop for Entry {
    fn drop(&mut self) {
        let mut list = self.live.list();
        if let Some(connections) = list.devices.get_mut(&self.device) {
            connections.remove(&self.id);
            if connections.is_empty() {
                list.devices.remove(&self.device);
            }
        }
    }
}

/// Counts the handshakes that are not finished, in all and for each remote address, so that one
/// stranger cannot take the places of everybody else.
pub(super) struct Slots {
    all: usize,
    per_address: usize,
    taken: Mutex<HashMap<IpAddr, usize>>,
}

impl Slots {
    pub fn new(all: usize, per_address: usize) -> Arc<Self> {
        Arc::new(Self {
            all,
            per_address,
            taken: Mutex::default(),
        })
    }

    pub fn take(self: &Arc<Self>, from: IpAddr) -> Option<Slot> {
        let from = from.to_canonical();
        let mut taken = self.taken();
        // At most `all` entries, so the sum is cheap.
        if taken.values().sum::<usize>() >= self.all {
            return None;
        }
        let here = taken.entry(from).or_default();
        if *here >= self.per_address {
            return None;
        }
        *here += 1;
        Some(Slot {
            slots: self.clone(),
            from,
        })
    }

    fn taken(&self) -> MutexGuard<'_, HashMap<IpAddr, usize>> {
        self.taken.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

pub(super) struct Slot {
    slots: Arc<Slots>,
    from: IpAddr,
}

impl Drop for Slot {
    fn drop(&mut self) {
        let mut taken = self.slots.taken();
        if let Some(here) = taken.get_mut(&self.from) {
            *here -= 1;
            if *here == 0 {
                taken.remove(&self.from);
            }
        }
    }
}
