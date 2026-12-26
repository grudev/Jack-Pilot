//! The folder of this client: its key, the daemon it is paired with, and what it knows of each session.
//!
//! Everything in it is only for its owner. A file that others can use, or a symlink, is refused. A write
//! replaces the whole file, so after a crash there is the old one or the new one. The secret of a
//! pairing code never gets here.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions, TryLockError};
use std::io::{ErrorKind, Read};
use std::net::IpAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use jack_pilot_proto::identity::{check_private, create_private_dir, write_private};
use jack_pilot_proto::{Fingerprint, Identity};
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

/// Format of the JSON files. Any other version is refused.
const VERSION: u32 = 1;
/// More than any machine has. The list comes from the daemon.
const MAX_ADDRESSES: usize = 32;

/// The daemon that this device is paired with.
#[derive(Clone, Serialize, Deserialize)]
pub(crate) struct Daemon {
    /// As it came, so not safe to print.
    pub name: String,
    pub fingerprint: Fingerprint,
    pub port: u16,
    /// From the pairing code.
    pub first_addrs: Vec<IpAddr>,
    /// The last list that the daemon sent.
    pub addrs: Vec<IpAddr>,
}

impl Daemon {
    /// Where it can be, the newest knowledge first.
    pub fn addresses(&self) -> Vec<IpAddr> {
        let mut all = Vec::new();
        for addr in self.addrs.iter().chain(&self.first_addrs) {
            if is_private(addr) && !all.contains(addr) {
                all.push(*addr);
            }
        }
        all
    }
}

/// Loopback, private, link-local, or the shared range 100.64.0.0/10 that some VPNs use: where a daemon
/// may listen. Nothing is ever sent to any other address.
pub(crate) fn is_private(addr: &IpAddr) -> bool {
    // Canonical, because ::ffff:8.8.8.8 is an IPv4 address in disguise.
    match addr.to_canonical() {
        IpAddr::V4(a) => {
            let [first, second, ..] = a.octets();
            let shared = first == 100 && (64..128).contains(&second);
            a.is_loopback() || a.is_private() || a.is_link_local() || shared
        }
        IpAddr::V6(a) => a.is_loopback() || a.is_unique_local() || a.is_unicast_link_local(),
    }
}

/// A prompt that the daemon has not confirmed yet.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Prompt {
    pub id: String,
    pub text: String,
    /// It was shown in the session, so it does not come again after `seen`.
    #[serde(default)]
    pub shown: bool,
}

/// What this client knows of one session.
#[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct Notes {
    /// The number of the last message that was shown, or 0.
    pub seen: u64,
    /// Somebody asked for the last end of the session.
    pub stopped: bool,
    /// Oldest first.
    pub prompts: VecDeque<Prompt>,
    /// Prompts in the session that have no `result` yet, as of `seen`.
    #[serde(default)]
    pub turns: usize,
}

/// The notes of one session, for one `chat` at a time: two would send each other's prompts.
pub(crate) struct Kept {
    path: PathBuf,
    pub notes: Notes,
    _lock: File,
}

impl Kept {
    pub fn save(&self) -> Result<()> {
        write(&self.path, &self.notes)
    }
}

#[derive(Serialize, Deserialize)]
struct Versioned<T> {
    version: u32,
    #[serde(flatten)]
    content: T,
}

#[derive(Clone)]
pub(crate) struct Folder {
    dir: PathBuf,
}

impl Folder {
    /// `~/.jack-pilot-client`.
    pub fn default_dir() -> Result<PathBuf> {
        let home = std::env::home_dir().filter(|h| h.is_absolute());
        let home = home.context("cannot find the home folder")?;
        Ok(home.join(".jack-pilot-client"))
    }

    /// `None` if there is no such folder.
    pub fn open(dir: &Path) -> Result<Option<Self>> {
        // Without a trailing slash: with one, the system follows a symlink before we can see it.
        let dir: PathBuf = dir.components().collect();
        let Some(file) = open_private(&dir)? else {
            return Ok(None);
        };
        ensure!(file.metadata()?.is_dir(), "{} is a file", dir.display());
        Ok(Some(Self { dir }))
    }

    /// One that is there already is not made private, because it may be there for something else.
    pub fn open_or_create(dir: &Path) -> Result<Self> {
        if let Some(folder) = Self::open(dir)? {
            return Ok(folder);
        }
        create_private_dir(dir)?;
        Self::open(dir)?.context("the new folder is gone again")
    }

    pub fn identity(&self) -> Result<Identity> {
        Identity::load_or_create(&self.dir)
    }

    fn daemon_file(&self) -> PathBuf {
        self.dir.join("daemon.json")
    }

    /// `None` before the first pairing.
    pub fn daemon(&self) -> Result<Option<Daemon>> {
        read(&self.daemon_file())
    }

    pub fn set_daemon(&self, daemon: &Daemon) -> Result<()> {
        let _lock = self.lock()?;
        write(&self.daemon_file(), daemon)
    }

    /// Keeps the list that this daemon sent. Not if this device was paired with another one meanwhile.
    pub fn set_addresses(&self, of: &Fingerprint, addrs: &[IpAddr]) -> Result<()> {
        let mut addrs: Vec<_> = addrs.iter().filter(|a| is_private(a)).copied().collect();
        addrs.truncate(MAX_ADDRESSES);
        let _lock = self.lock()?;
        match self.daemon()? {
            // An empty list says nothing about where to look.
            Some(mut daemon) if daemon.fingerprint == *of && !addrs.is_empty() => {
                if daemon.addrs == addrs {
                    return Ok(());
                }
                daemon.addrs = addrs;
                write(&self.daemon_file(), &daemon)
            }
            _ => Ok(()),
        }
    }

    /// Held for a moment while `daemon.json` changes.
    fn lock(&self) -> Result<File> {
        let file = lock_file(&self.dir.join("daemon.lock"))?;
        file.lock().context("cannot lock the folder")?;
        Ok(file)
    }

    /// The caller has checked that the id is one: it becomes the name of a file.
    pub fn session(&self, id: &str) -> Result<Kept> {
        let dir = self.dir.join("sessions");
        if open_private(&dir)?.is_none() {
            create_private_dir(&dir)?;
        }
        let lock = lock_file(&dir.join(format!("{id}.lock")))?;
        match lock.try_lock() {
            Ok(()) => {}
            Err(TryLockError::WouldBlock) => {
                bail!("another `chat` already follows this session with the same folder")
            }
            Err(TryLockError::Error(e)) => return Err(e).context("cannot lock the session"),
        }
        let path = dir.join(format!("{id}.json"));
        Ok(Kept {
            notes: read(&path)?.unwrap_or_default(),
            path,
            _lock: lock,
        })
    }
}

fn lock_file(path: &Path) -> Result<File> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    options.mode(0o600).custom_flags(libc::O_NOFOLLOW);
    let file = options.open(path);
    let file = file.with_context(|| format!("cannot open {}", path.display()))?;
    check_private(&file, path)?;
    Ok(file)
}

/// `None` if there is nothing. A symlink is an error, also one that leads nowhere.
fn open_private(path: &Path) -> Result<Option<File>> {
    let mut options = OpenOptions::new();
    // Non-blocking, because opening a named pipe would wait for its other end.
    options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = match options.read(true).open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            bail!("{} is a symlink, which is not allowed here", path.display())
        }
        Err(e) => return Err(e).with_context(|| format!("cannot open {}", path.display())),
    };
    check_private(&file, path)?;
    Ok(Some(file))
}

fn read<T: DeserializeOwned>(path: &Path) -> Result<Option<T>> {
    let Some(mut file) = open_private(path)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .with_context(|| format!("cannot read {}", path.display()))?;
    let damaged = || format!("{} is damaged", path.display());
    let value: serde_json::Value = serde_json::from_slice(&bytes).with_context(damaged)?;
    ensure!(
        value["version"] == VERSION,
        "{} was written by another version of this program",
        path.display()
    );
    let read: Versioned<T> = serde_json::from_value(value).with_context(damaged)?;
    Ok(Some(read.content))
}

fn write<T: Serialize>(path: &Path, content: &T) -> Result<()> {
    let version = VERSION;
    let text = serde_json::to_vec_pretty(&Versioned { version, content })?;
    // It checks nothing about the old file, which was checked when it was read.
    if fs::symlink_metadata(path).is_ok_and(|m| m.is_dir()) {
        bail!("{} is a folder", path.display());
    }
    write_private(path, &text)
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{symlink, PermissionsExt};

    use super::*;

    const ID: &str = "00000000-0000-4000-8000-000000000001";

    fn daemon() -> Daemon {
        Daemon {
            name: "Example Mac".into(),
            fingerprint: Fingerprint([7; 32]),
            port: 47600,
            first_addrs: vec!["10.0.0.10".parse().unwrap()],
            addrs: Vec::new(),
        }
    }

    fn mode(path: &Path) -> u32 {
        fs::symlink_metadata(path).unwrap().permissions().mode() & 0o777
    }

    fn set_mode(path: &Path, mode: u32) {
        fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    }

    #[test]
    fn client_folder_is_private_and_refused_otherwise() {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("client");
        assert!(Folder::open(&dir).unwrap().is_none());
        let folder = Folder::open_or_create(&dir).unwrap();
        folder.identity().unwrap();
        folder.set_daemon(&daemon()).unwrap();
        let mut kept = folder.session(ID).unwrap();
        kept.notes.seen = 5;
        kept.save().unwrap();
        drop(kept);

        let files = [
            "identity.key".into(),
            "identity.crt".into(),
            "daemon.json".into(),
            "daemon.lock".into(),
            format!("sessions/{ID}.json"),
            format!("sessions/{ID}.lock"),
        ];
        for file in &files {
            assert_eq!(mode(&dir.join(file)), 0o600, "{file}");
        }
        for folder in [&dir, &dir.join("sessions")] {
            assert_eq!(mode(folder), 0o700);
        }

        let use_all = || -> Result<()> {
            let folder = Folder::open(&dir)?.context("no folder")?;
            folder.identity()?;
            folder.set_daemon(&folder.daemon()?.context("no daemon")?)?;
            folder.session(ID).map(drop)
        };
        use_all().unwrap();
        let refused = |why: &str, what: &Path| {
            let error = format!("{:#}", use_all().unwrap_err());
            assert!(error.contains(why), "{}: {error}", what.display());
        };
        for file in files.iter().map(|f| dir.join(f)) {
            set_mode(&file, 0o640);
            refused("open to others", &file);
            set_mode(&file, 0o600);
            let moved = tmp.path().join("moved");
            fs::rename(&file, &moved).unwrap();
            symlink(&moved, &file).unwrap();
            assert!(use_all().is_err(), "{} is a symlink", file.display());
            fs::rename(&moved, &file).unwrap();
        }
        for folder in [dir.join("sessions"), dir.clone()] {
            set_mode(&folder, 0o755);
            refused("open to others", &folder);
            // It was not repaired without a word either.
            assert_eq!(mode(&folder), 0o755);
            set_mode(&folder, 0o700);
        }
        use_all().unwrap();
        for name in ["link", "link/"] {
            let _ = symlink(&dir, tmp.path().join("link"));
            let error = Folder::open_or_create(&tmp.path().join(name))
                .err()
                .unwrap();
            assert!(error.to_string().contains("symlink"), "{error}");
        }
    }

    #[test]
    fn client_notes_of_a_session_are_kept_and_have_one_user() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = Folder::open_or_create(&tmp.path().join("client")).unwrap();
        let mut kept = folder.session(ID).unwrap();
        assert_eq!(kept.notes, Notes::default());
        kept.notes.seen = 41;
        kept.notes.prompts.push_back(Prompt {
            id: "p-1".into(),
            text: "Say hello".into(),
            shown: true,
        });
        kept.notes.turns = 1;
        kept.save().unwrap();
        let error = folder.session(ID).err().unwrap();
        assert!(error.to_string().contains("another `chat`"), "{error}");
        folder.session("another-one").unwrap();
        let notes = std::mem::take(&mut kept.notes);
        drop(kept);
        assert_eq!(folder.session(ID).unwrap().notes, notes);

        // From before there were these two.
        let file = folder.dir.join(format!("sessions/{ID}.json"));
        let old = r#"{"version":1,"seen":1,"stopped":false,"prompts":[{"id":"p-1","text":"Hi"}]}"#;
        write_private(&file, old.as_bytes()).unwrap();
        let old = folder.session(ID).unwrap().notes;
        assert_eq!((old.prompts[0].shown, old.turns), (false, 0));

        let newer = fs::read_to_string(&file).unwrap();
        let newer = newer.replace("\"version\":1", "\"version\":2");
        write_private(&file, newer.as_bytes()).unwrap();
        let error = folder.session(ID).err().unwrap();
        assert!(error.to_string().contains("another version"), "{error}");
    }

    #[test]
    fn client_uses_only_private_addresses() {
        let tmp = tempfile::tempdir().unwrap();
        let folder = Folder::open_or_create(&tmp.path().join("client")).unwrap();
        folder.set_daemon(&daemon()).unwrap();
        let list =
            |addrs: &[&str]| -> Vec<IpAddr> { addrs.iter().map(|a| a.parse().unwrap()).collect() };
        let sent = list(&[
            "8.8.8.8",
            "::ffff:8.8.8.8",
            "0.0.0.0",
            "192.0.2.10",
            "100.128.0.1",
            "2001:db8::1",
            "100.64.0.1",
            "10.0.0.10",
            "fd00::1",
            "127.0.0.1",
        ]);
        let ours = Fingerprint([7; 32]);
        folder.set_addresses(&ours, &sent).unwrap();
        let mut good = list(&["100.64.0.1", "10.0.0.10", "fd00::1", "127.0.0.1"]);
        assert_eq!(folder.daemon().unwrap().unwrap().addrs, good);

        // The one from the code stays, also when the daemon does not name it any more.
        folder.set_addresses(&ours, &list(&["10.0.0.11"])).unwrap();
        good = list(&["10.0.0.11", "10.0.0.10"]);
        assert_eq!(folder.daemon().unwrap().unwrap().addresses(), good);
        // These change nothing: an empty list, and the one of a daemon from before.
        folder.set_addresses(&ours, &sent[..1]).unwrap();
        let other = Fingerprint([8; 32]);
        folder.set_addresses(&other, &list(&["10.0.0.12"])).unwrap();
        assert_eq!(folder.daemon().unwrap().unwrap().addresses(), good);

        // Also not from a code.
        let mut daemon = daemon();
        daemon.first_addrs = list(&["8.8.8.8", "10.0.0.10"]);
        assert_eq!(daemon.addresses(), list(&["10.0.0.10"]));
    }
}
