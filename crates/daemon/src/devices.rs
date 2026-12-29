//! The paired devices. A device is trusted by its key and nothing else, so this list decides who gets
//! through the TLS handshake.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock, RwLockWriteGuard};
use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, ensure, Context, Result};
use jack_pilot_proto::tls::Trust;
use jack_pilot_proto::wire::PushSubscription;
use jack_pilot_proto::Fingerprint;
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, watch};

use crate::audit::{Action, Audit, Recorded, Who};
use crate::net::Live;
use crate::state::{Folder, VERSION};

pub(crate) const FILE: &str = "devices.json";
/// How long after a pairing a device that was away still hears of it, in milliseconds.
const TOLD_FOR: u64 = 30 * 24 * 60 * 60 * 1000;

/// No `Debug`: names of devices and people stay out of logs, and so does where to push.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Device {
    pub fingerprint: Fingerprint,
    pub name: String,
    /// Milliseconds since the Unix epoch, like every time here.
    pub paired_at: u64,
    /// The user of the daemon. It is no proof that a person agreed: any program of that user can say yes.
    pub paired_by: String,
    /// `None` until it connects for the first time.
    pub last_seen: Option<u64>,
    /// Where to push events for it. Secret, so it is in nothing that lists devices. It is here so that one write
    /// forgets it together with the device.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) push: Option<PushSubscription>,
}

impl Device {
    /// A device that is paired now.
    pub fn new(fingerprint: Fingerprint, name: String, paired_by: String) -> Self {
        Self {
            fingerprint,
            name,
            paired_at: now(),
            paired_by,
            last_seen: None,
            push: None,
        }
    }
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    devices: Vec<Device>,
}

type Known = HashMap<Fingerprint, Device>;

/// A cheap handle to the one list of this daemon. A change through any clone counts for all of them
/// at once.
///
/// Adding and removing a device is on disk when the call returns. The time a device was last seen is
/// not: [`Devices::seen`] only notes it in memory, and it reaches the disk with the next change or
/// [`Devices::flush`]. A crash loses the times noted since then, and nothing else.
#[derive(Clone)]
pub struct Devices(Arc<Shared>);

struct Shared {
    folder: Arc<Folder>,
    list: RwLock<List>,
    /// Held during a whole change, disk included. `list` never is, so that a handshake does not wait
    /// for the disk.
    changing: Mutex<()>,
    /// Held during a whole [`Devices::revoke`]. Taken before the other two.
    revoking: Mutex<()>,
    /// The connections that hear of each new pairing, with their own device: see [`Devices::follow`].
    followers: Mutex<Vec<(Fingerprint, mpsc::UnboundedSender<Device>)>>,
    /// Told when a device got a push subscription, or has none any more.
    push_changed: watch::Sender<()>,
}

struct List {
    known: Known,
    /// The file is behind the memory.
    unsaved: bool,
}

impl List {
    /// A copy to write to disk. The mark goes before the write and not after it, so that a change
    /// during the write sets it again.
    fn take_unsaved(&mut self) -> Known {
        self.unsaved = false;
        self.known.clone()
    }
}

/// How [`Devices::revoke`] ended.
pub(crate) enum Revoked {
    /// The device is refused, and its connections are closed. After an error in `saved`, the file still
    /// lists it.
    Done { closed: usize, saved: Result<()> },
    /// There was no such device. An error means that the file is still behind, maybe with this device.
    NotPaired(Result<()>),
    /// The device that asked was revoked itself. Nothing was changed.
    AskerNotPaired,
    /// Nothing was changed.
    NotRecorded(anyhow::Error),
}

impl Devices {
    /// Read the list. `used` says that this folder has already been in use.
    pub(crate) fn open(folder: Arc<Folder>, used: bool) -> Result<Self> {
        let path = folder.path_of(FILE);
        let mut known = Known::new();
        match folder.load::<Stored>(FILE)? {
            Some(stored) => {
                for device in stored.devices {
                    let new = known.insert(device.fingerprint, device).is_none();
                    ensure!(new, "{} lists one device twice", path.display());
                }
            }
            // Not the same as "no devices": something removed the list.
            None if used => bail!(
                "{} is missing, but this folder has an identity. Restore the file. Or, to start again \
                 without any devices, remove identity.key and identity.crt too",
                path.display()
            ),
            // Written at once, so that from now on a missing file means a lost one.
            None => folder.save(FILE, &stored(&known))?,
        }
        Ok(Self(Arc::new(Shared {
            folder,
            list: RwLock::new(List {
                known,
                unsaved: false,
            }),
            changing: Mutex::new(()),
            revoking: Mutex::new(()),
            followers: Mutex::default(),
            push_changed: watch::Sender::default(),
        })))
    }

    /// Whether this key is paired. Made for the TLS handshake: it never waits for the disk.
    pub fn trust(&self, device: &Fingerprint) -> Trust {
        match self.0.list.read() {
            Ok(list) => list.known.contains_key(device).into(),
            // A poisoned lock means a bug, and then nobody gets in. But it is no removal: an app that
            // hears of one forgets its pairing.
            Err(_) => Trust::Unknown,
        }
    }

    /// [`Self::trust`] for whoever has nothing to tell the device.
    pub fn allows(&self, device: &Fingerprint) -> bool {
        self.trust(device) == Trust::Paired
    }

    /// All devices, the oldest pairing first.
    pub fn list(&self) -> Vec<Device> {
        let list = self.0.list.read().unwrap_or_else(PoisonError::into_inner);
        sorted(&list.known)
    }

    pub(crate) fn get(&self, device: &Fingerprint) -> Option<Device> {
        let list = self.0.list.read().unwrap_or_else(PoisonError::into_inner);
        list.known.get(device).cloned()
    }

    fn has(&self, device: &Fingerprint) -> bool {
        let list = self.0.list.read().unwrap_or_else(PoisonError::into_inner);
        list.known.contains_key(device)
    }

    /// Note that a device is connected. Call it after the handshake and not from [`Self::allows`]:
    /// during the handshake the peer has not proved yet that it holds the key.
    pub fn seen(&self, device: &Fingerprint) {
        let mut list = self.list_mut();
        if let Some(device) = list.known.get_mut(device) {
            device.last_seen = Some(now());
            list.unsaved = true;
        }
    }

    /// Trust a device. It is let in only after it is safely on disk, and not at all after an error.
    pub fn add(&self, device: Device) -> Result<()> {
        let _changing = self.changing();
        let mut known = {
            let mut list = self.list_mut();
            let paired = list.known.contains_key(&device.fingerprint);
            ensure!(!paired, "this device is already paired");
            list.take_unsaved()
        };
        known.insert(device.fingerprint, device.clone());
        if let Err(e) = self.save(&known) {
            // The file may already have the device, if only the last sync failed. Without this, the
            // next start would let it in.
            known.remove(&device.fingerprint);
            if self.save(&known).is_err() {
                self.list_mut().unsaved = true;
                return Err(e.context(
                    "the device was not added, but the file may list it; check it before the next start",
                ));
            }
            return Err(e.context("the device was not added"));
        }
        // Only this one entry: another device may have been seen or removed in the meantime.
        self.list_mut()
            .known
            .insert(device.fingerprint, device.clone());
        // Nobody is waited for. A client that takes nothing keeps its own queue, until it is disconnected.
        self.followers().retain(|(follower, to)| {
            *follower == device.fingerprint || to.send(device.clone()).is_ok()
        });
        Ok(())
    }

    /// For a connection of this device: the pairings that it may have missed, the oldest first, and then each
    /// new one of another device. One can be in both, but none is missing.
    ///
    /// Missed are those in the list that are later than its own and not older than [`TOLD_FOR`].
    pub(crate) fn follow(
        &self,
        device: &Fingerprint,
    ) -> (Vec<Device>, mpsc::UnboundedReceiver<Device>) {
        let (to, new) = mpsc::unbounded_channel();
        {
            let mut followers = self.followers();
            followers.retain(|(_, to)| !to.is_closed());
            followers.push((*device, to));
        }
        // Only now, so that a pairing in between is in one of the two.
        let mut missed = self.list();
        let own = missed.iter().find(|d| d.fingerprint == *device);
        // Without its own entry it was revoked just now, and hears nothing more.
        let own = own.map_or(u64::MAX, |own| own.paired_at);
        let since = now().saturating_sub(TOLD_FOR);
        missed.retain(|d| d.paired_at > own && d.paired_at >= since);
        (missed, new)
    }

    /// Where to push events for a device from now on. It is on disk when this returns, and after an error the
    /// device keeps what it had. False if the device is not paired.
    pub(crate) fn set_push(&self, device: &Fingerprint, push: PushSubscription) -> Result<bool> {
        let _changing = self.changing();
        let mut known = {
            let mut list = self.list_mut();
            if !list.known.contains_key(device) {
                return Ok(false);
            }
            list.take_unsaved()
        };
        if let Some(entry) = known.get_mut(device) {
            entry.push = Some(push.clone());
        }
        if let Err(e) = self.save(&known) {
            // The file may have it all the same, if only the last sync failed.
            self.list_mut().unsaved = true;
            return Err(e);
        }
        // Only this one field: the device may have been seen or removed in the meantime.
        let mut list = self.list_mut();
        let Some(entry) = list.known.get_mut(device) else {
            return Ok(false);
        };
        entry.push = Some(push);
        drop(list);
        self.0.push_changed.send_replace(());
        Ok(true)
    }

    /// Nothing more is pushed to this device, even if saving fails. With `only`, a newer subscription stays.
    pub(crate) fn forget_push(
        &self,
        device: &Fingerprint,
        only: Option<&PushSubscription>,
    ) -> Result<()> {
        {
            // So that it is clear which came last, this or a `set_push`.
            let _changing = self.changing();
            let mut list = self.list_mut();
            if let Some(entry) = list.known.get_mut(device) {
                let is_it = only.is_none_or(|only| entry.push.as_ref() == Some(only));
                if is_it && entry.push.take().is_some() {
                    list.unsaved = true;
                }
            }
        }
        self.0.push_changed.send_replace(());
        self.flush()
    }

    pub(crate) fn push_changed(&self) -> watch::Receiver<()> {
        self.0.push_changed.subscribe()
    }

    /// Stop trusting a device. It is refused from this moment, even if saving fails; after such an
    /// error, call this again or [`Self::flush`], because the file still lists the device. Closing
    /// its open connections is up to the caller. False if it was not paired.
    pub fn remove(&self, device: &Fingerprint) -> Result<bool> {
        let removed = {
            let mut list = self.list_mut();
            let removed = list.known.remove(device).is_some();
            list.unsaved |= removed;
            removed
        };
        self.0.push_changed.send_replace(());
        self.flush().context(
            "the device is refused now, but it is still in the file and would be let in after a restart",
        )?;
        Ok(removed)
    }

    /// End a pairing, for a phone as well as for `jack-pilot revoke`. First the entry in the audit log,
    /// and without it nothing happens. Then the list, and only then the connections, or the device would
    /// be back at once. `before_closing` runs between those two and gets what [`Revoked::Done`] will have
    /// in `saved`.
    ///
    /// One at a time: if two devices revoke each other, the first one wins, and the other one is not
    /// paired any more when its turn comes. Waits for the disk.
    pub(crate) fn revoke(
        &self,
        device: &Fingerprint,
        by: Who<'_>,
        audit: &Audit,
        live: Option<&Live>,
        before_closing: impl FnOnce(&Result<()>),
    ) -> Revoked {
        // It guards no data, so there is nothing a panic could have left half-done.
        let revoking = self.0.revoking.lock();
        let _revoking = revoking.unwrap_or_else(PoisonError::into_inner);
        if matches!(by, Who::Device(by) if !self.has(&by.fingerprint)) {
            return Revoked::AskerNotPaired;
        }
        let found = self.list().into_iter().find(|d| d.fingerprint == *device);
        let Some(found) = found else {
            // If an earlier try could not save the list, the device is only missing in memory.
            return Revoked::NotPaired(self.flush());
        };
        let action = Action::Revoked {
            device: (&found).into(),
        };
        match audit.record(by, action) {
            Ok(recorded) => self.cut_off(recorded, device, live, before_closing),
            Err(e) => Revoked::NotRecorded(e),
        }
    }

    fn cut_off(
        &self,
        _: Recorded,
        device: &Fingerprint,
        live: Option<&Live>,
        before_closing: impl FnOnce(&Result<()>),
    ) -> Revoked {
        let saved = self.remove(device).map(drop);
        before_closing(&saved);
        // Also after an error: the daemon refuses the device from now on, whatever the file says.
        let closed = live.map_or(0, |live| live.close(device));
        Revoked::Done { closed, saved }
    }

    /// Save what is only in memory. For the daemon to call every few minutes and before it stops. It
    /// writes nothing if nothing changed.
    pub fn flush(&self) -> Result<()> {
        let _changing = self.changing();
        let known = {
            let mut list = self.list_mut();
            if !list.unsaved {
                return Ok(());
            }
            list.take_unsaved()
        };
        let saved = self.save(&known);
        if saved.is_err() {
            self.list_mut().unsaved = true;
        }
        saved
    }

    fn save(&self, known: &Known) -> Result<()> {
        self.0.folder.save(FILE, &stored(known))
    }

    fn changing(&self) -> MutexGuard<'_, ()> {
        // It guards no data, so there is nothing a panic could have left half-done.
        let lock = self.0.changing.lock();
        lock.unwrap_or_else(PoisonError::into_inner)
    }

    fn followers(&self) -> MutexGuard<'_, Vec<(Fingerprint, mpsc::UnboundedSender<Device>)>> {
        // No change here can panic halfway.
        let lock = self.0.followers.lock();
        lock.unwrap_or_else(PoisonError::into_inner)
    }

    fn list_mut(&self) -> RwLockWriteGuard<'_, List> {
        // Removing a device must work even after a panic elsewhere. No change here can panic halfway.
        let lock = self.0.list.write();
        lock.unwrap_or_else(PoisonError::into_inner)
    }
}

#[cfg(test)]
impl Devices {
    /// What a panic in the middle of a change would do.
    pub(crate) fn poison(&self) {
        let this = self.clone();
        let broken = std::thread::spawn(move || {
            let _list = this.0.list.write();
            panic!("on purpose, for a test");
        });
        assert!(broken.join().is_err());
    }
}

fn sorted(known: &Known) -> Vec<Device> {
    let mut devices: Vec<_> = known.values().cloned().collect();
    devices.sort_by_key(|d| (d.paired_at, d.fingerprint.0));
    devices
}

fn stored(known: &Known) -> Stored {
    Stored {
        version: VERSION,
        devices: sorted(known),
    }
}

pub(crate) fn now() -> u64 {
    let since = SystemTime::now().duration_since(UNIX_EPOCH);
    since.map_or(0, |d| d.as_millis() as u64)
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use jack_pilot_proto::identity::write_private;
    use jack_pilot_proto::tls::server_config;
    use jack_pilot_proto::Identity;

    use super::*;
    use crate::state::encode;
    use crate::state::tests::{child_dir, chmod, open, private_tempdir, refusal, Process};

    fn device(n: u32) -> Device {
        let mut key = [0; 32];
        key[..4].copy_from_slice(&n.to_be_bytes());
        Device {
            fingerprint: Fingerprint(key),
            name: format!("Phone {n}"),
            paired_at: 1_700_000_000_000 + u64::from(n),
            paired_by: "alex".into(),
            last_seen: None,
            push: None,
        }
    }

    fn file(devices: &[Device]) -> Vec<u8> {
        let stored = Stored {
            version: VERSION,
            devices: devices.to_vec(),
        };
        encode(&stored).unwrap()
    }

    #[test]
    fn round_trip() {
        let tmp = private_tempdir();
        let devices = open(tmp.path()).unwrap().devices();
        assert!(devices.list().is_empty());
        for n in [2, 1, 3] {
            devices.add(device(n)).unwrap();
        }
        assert!(devices.remove(&device(3).fingerprint).unwrap());
        assert!(!devices.remove(&device(3).fingerprint).unwrap());
        assert!(devices.add(device(1)).is_err(), "it is already paired");
        drop(devices);

        let devices = open(tmp.path()).unwrap().devices();
        assert!(devices.list() == [device(1), device(2)]);
        assert!(devices.allows(&device(1).fingerprint));
        assert!(!devices.allows(&device(3).fingerprint));
    }

    #[test]
    fn a_damaged_list_is_refused_and_kept() {
        let tmp = private_tempdir();
        let path = tmp.path().join(FILE);
        let good = String::from_utf8(file(&[device(1)])).unwrap();
        for (list, reason) in [
            (String::new(), "damaged"),
            (good[..good.len() / 2].into(), "damaged"),
            (good.replace("Phone 1", "SECRET\n"), "damaged"),
            (good.replace("AAAA", "SECRET"), "damaged"),
            (good.replace("paired_by", "SECRET"), "damaged"),
            (
                good.replace("\"version\": 1", "\"version\": 2"),
                "format version",
            ),
            (
                String::from_utf8(file(&[device(1), device(2), device(1)])).unwrap(),
                "one device twice",
            ),
        ] {
            write_private(&path, list.as_bytes()).unwrap();
            let error = refusal(open(tmp.path()));
            assert!(error.contains(path.to_str().unwrap()), "{error}");
            assert!(error.contains(reason), "{error}");
            assert!(
                !error.contains("SECRET") && !error.contains("Phone"),
                "{error}"
            );
            assert_eq!(std::fs::read(&path).unwrap(), list.as_bytes());
        }
    }

    #[test]
    fn a_list_open_to_others_is_refused() {
        let tmp = private_tempdir();
        open(tmp.path()).unwrap();
        let path = tmp.path().join(FILE);
        chmod(&path, 0o644);
        let error = refusal(open(tmp.path()));
        assert!(error.contains(path.to_str().unwrap()), "{error}");
        assert!(error.contains("mode 644"), "{error}");
    }

    #[test]
    fn a_lost_list_is_not_an_empty_one() {
        let tmp = private_tempdir();
        let state = open(tmp.path()).unwrap();
        let path = tmp.path().join(FILE);
        assert!(path.exists(), "even an empty list is written");
        state.identity().unwrap();
        drop(state);

        std::fs::remove_file(&path).unwrap();
        let error = refusal(open(tmp.path()));
        assert!(
            error.contains(&format!("{} is missing", path.display())),
            "{error}"
        );
        assert!(!path.exists());
    }

    #[test]
    fn every_handle_sees_a_change_at_once() {
        let tmp = private_tempdir();
        let state = open(tmp.path()).unwrap();
        let phone = device(1).fingerprint;
        let handle = state.devices();
        // The handle fits where the TLS code asks who may connect.
        let for_tls = handle.clone();
        server_config(&Identity::generate().unwrap(), move |f| for_tls.allows(f)).unwrap();

        let ask = || std::thread::scope(|s| s.spawn(|| handle.allows(&phone)).join().unwrap());
        assert!(!ask());
        state.devices().add(device(1)).unwrap();
        assert!(ask());
        state.devices().remove(&phone).unwrap();
        assert!(!ask());
    }

    #[test]
    fn last_seen_is_written_only_on_request() {
        let tmp = private_tempdir();
        let devices = open(tmp.path()).unwrap().devices();
        devices.add(device(1)).unwrap();
        let path = tmp.path().join(FILE);
        let before = std::fs::read(&path).unwrap();

        devices.seen(&device(1).fingerprint);
        devices.seen(&device(2).fingerprint);
        let list = devices.list();
        assert_eq!(list.len(), 1, "a stranger is not added");
        assert!(list[0].last_seen.is_some());
        assert_eq!(std::fs::read(&path).unwrap(), before);

        devices.flush().unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), file(&list));
        // With nothing new it does not write: it would fail in a read-only folder.
        chmod(tmp.path(), 0o500);
        let idle = devices.flush();
        chmod(tmp.path(), 0o700);
        idle.unwrap();
    }

    #[test]
    fn a_follower_hears_of_each_other_device_and_holds_up_nobody() {
        let tmp = private_tempdir();
        let devices = open(tmp.path()).unwrap().devices();
        let own = device(1).fingerprint;
        // It can be there before its own pairing is told.
        let (_, mut new) = devices.follow(&own);
        let (_, gone) = devices.follow(&own);
        drop(gone);
        // This one never reads.
        let _slow = devices.follow(&device(9).fingerprint);
        for n in 1..=5 {
            devices.add(device(n)).unwrap();
        }
        // Also one that is revoked before anybody reads.
        devices.remove(&device(3).fingerprint).unwrap();
        let heard = std::iter::from_fn(|| new.try_recv().ok());
        let heard: Vec<_> = heard.map(|d| d.name).collect();
        assert_eq!(heard, [2, 3, 4, 5].map(|n| device(n).name));
        assert_eq!(devices.followers().len(), 2, "the one that is gone is out");
    }

    #[test]
    fn a_failed_write_never_leaves_a_device_trusted() {
        let tmp = private_tempdir();
        let devices = open(tmp.path()).unwrap().devices();
        devices.add(device(1)).unwrap();
        let path = tmp.path().join(FILE);
        let (_, mut paired) = devices.follow(&device(1).fingerprint);

        chmod(tmp.path(), 0o500);
        let added = devices.add(device(2));
        let removed = devices.remove(&device(1).fingerprint);
        chmod(tmp.path(), 0o700);

        assert!(refusal(added).contains(path.to_str().unwrap()));
        assert!(!devices.allows(&device(2).fingerprint));
        assert!(paired.try_recv().is_err(), "it was not paired");
        assert!(refusal(removed).contains("still in the file"));
        assert!(!devices.allows(&device(1).fingerprint));
        assert_eq!(std::fs::read(&path).unwrap(), file(&[device(1)]));

        // Trying again also repairs the file, although the device is already gone from memory.
        assert!(!devices.remove(&device(1).fingerprint).unwrap());
        assert_eq!(std::fs::read(&path).unwrap(), file(&[]));
    }

    /// Enough devices that writing takes a moment.
    fn many() -> Vec<Device> {
        (0..2000).map(device).collect()
    }

    #[test]
    fn a_kill_between_write_and_rename_keeps_the_old_list() {
        let old = many();
        let mut new = old.clone();
        new.push(device(2000));
        let (old_file, new_file) = (file(&old), file(&new));

        // The child syncs the finished temporary file before it renames it, and the kill has to land
        // there. What is on disk afterwards shows whether it did; if not, try again.
        let deadline = Instant::now() + Duration::from_secs(60);
        while Instant::now() < deadline {
            let tmp = private_tempdir();
            let path = tmp.path().join(FILE);
            write_private(&path, &old_file).unwrap();
            let mut child = Process::start("devices::tests::child_adds_a_device", tmp.path());
            let unfinished = tmp.path().join(format!("devices.tmp{}", child.id()));
            let written = || std::fs::metadata(&unfinished).is_ok_and(|m| m.len() > 0);
            while !written() && !child.has_ended() && Instant::now() < deadline {}
            while std::fs::metadata(&unfinished).is_ok_and(|m| m.len() < new_file.len() as u64)
                && Instant::now() < deadline
            {}
            child.kill();

            let found = std::fs::read(&path).unwrap();
            if !unfinished.exists() {
                assert!(found == old_file || found == new_file, "a torn file");
                continue;
            }
            assert!(
                std::fs::read(&unfinished).unwrap() == new_file,
                "all was written"
            );
            assert!(found == old_file, "the old file changed");

            let devices = open(tmp.path()).unwrap().devices();
            assert!(devices.list() == old);
            assert!(!unfinished.exists(), "the leftover is cleaned up");
            return;
        }
        panic!("no kill landed between the write and the rename");
    }

    #[test]
    #[ignore = "runs in a second process, started by the test above"]
    fn child_adds_a_device() {
        let Some(dir) = child_dir() else { return };
        let devices = open(&dir).unwrap().devices();
        devices.add(device(2000)).unwrap();
    }
}
