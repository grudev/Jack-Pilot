//! The state folder: the daemon's settings, its paired devices, its identity and its audit log.
//!
//! Only the owner may use the folder or anything in it. A file that is damaged, open to others or a
//! symlink stops the start, with its path in the error. The contents never get into an error or a log,
//! and that is also why [`Config`] and [`State`] have no `Debug`.

use std::ffi::{CStr, CString};
use std::fs::{File, OpenOptions, TryLockError};
use std::io::{self, ErrorKind, Read};
use std::net::IpAddr;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::thread::{self, JoinHandle};

use anyhow::{bail, ensure, Context, Result};
use jack_pilot_proto::identity::{check_private, create_private_dir, write_private};
use jack_pilot_proto::Identity;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::audit::Audit;
use crate::devices::{self, Devices};
use crate::events::{self, Events};
use crate::jack::launch;
use crate::model;
use crate::own_log;

/// The state folder, inside the home folder.
pub const STATE_DIR: &str = ".jack-pilot";

const CONFIG: &str = "config.json";
/// When the logs of old sessions were last looked through.
pub(crate) const CLEANING: &str = "cleaning.json";
/// The access token for the ntfy server. It is not in `config.json`, which people open and copy.
const PUSH_TOKEN: &str = "push-token";
const IDENTITY: [&str; 2] = ["identity.key", "identity.crt"];
pub(crate) const TMUTIL: &str = "/usr/bin/tmutil";

/// The extended attribute that `tmutil addexclusion` leaves on a folder.
pub const NO_BACKUP_MARK: &CStr = c"com.apple.metadata:com_apple_backup_excludeItem";

/// Format of the JSON files. Any other version is refused.
pub(crate) const VERSION: u32 = 1;

/// `config.json`. Settings missing from the file keep their defaults.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    version: u32,
    pub listen: Listen,
    /// For paired devices.
    pub port: u16,
    /// For devices that are not paired yet.
    pub pair_port: u16,
    /// Folders in which sessions may run. None by default.
    pub projects: Vec<PathBuf>,
    /// The log of an ended session is deleted this many days after its last message. 0 is refused, because
    /// it could mean "at once" as well as "never". For never, take a large number.
    pub keep_logs_days: u32,
    /// In millions of bytes, for the logs of all sessions together. Above it, those of ended sessions are
    /// deleted earlier, the oldest first. 0 is refused here too.
    pub keep_logs_mb: u64,
    /// Read it with [`Config::push`]. Kept as it is in the file, because a mistake in it only switches push off.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub push: Option<Value>,
}

/// The owner's ntfy server, through which events also go to a phone that isn't connected.
#[derive(Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PushConfig {
    /// Scheme, host and port, such as `https://ntfy.example.internal`.
    pub server: String,
    /// PEM file with the authority that signed the server's certificate. Without it, those that this machine
    /// trusts count.
    #[serde(default)]
    pub ca_file: Option<PathBuf>,
    /// Allows `http` to another machine too. Only a person writes this, by hand: the token and the topics then
    /// cross the network in the clear, unless that network encrypts by itself.
    #[serde(default)]
    pub plain_http: bool,
}

/// Where to listen. The two lists work together, and either may name what is not there yet.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Listen {
    /// Names of network interfaces. The daemon follows their addresses, because a router can hand out
    /// a new one at any time. [`OWN_INTERFACES`] is the only pattern; every other entry is one name.
    pub interfaces: Vec<String>,
    /// Fixed addresses, for example the one of a VPN.
    pub addresses: Vec<IpAddr>,
}

/// The network ports of the Mac itself: `en0`, `en1` and so on. Tunnels, bridges and containers have
/// other names. They have to be named, because behind them can be strangers.
pub const OWN_INTERFACES: &str = "en*";

impl Default for Listen {
    fn default() -> Self {
        Self {
            interfaces: vec![OWN_INTERFACES.into()],
            addresses: Vec::new(),
        }
    }
}

impl Listen {
    fn check(&self) -> Result<()> {
        ensure!(
            !self.interfaces.is_empty() || !self.addresses.is_empty(),
            "both lists of what to listen on are empty"
        );
        let name = |n: &String| {
            n == OWN_INTERFACES || !n.is_empty() && n.bytes().all(|b| b.is_ascii_alphanumeric())
        };
        ensure!(
            self.interfaces.iter().all(name),
            "a listen interface is neither {OWN_INTERFACES} nor the name of one interface"
        );
        ensure!(
            self.addresses.iter().all(may_listen_on),
            "a listen address is public or stands for all interfaces; only loopback, private, \
             link-local and 100.64.0.0/10 addresses are allowed"
        );
        Ok(())
    }
}

impl Default for Config {
    fn default() -> Self {
        Self {
            version: VERSION,
            listen: Listen::default(),
            port: 47600,
            pair_port: 47601,
            projects: Vec::new(),
            keep_logs_days: 30,
            keep_logs_mb: 1000,
            push: None,
        }
    }
}

impl Config {
    /// The push server. `None` if there is none.
    pub fn push(&self) -> Result<Option<PushConfig>> {
        let Some(push) = &self.push else {
            return Ok(None);
        };
        // serde_json's own message can quote the address, or a token that somebody wrote here.
        let push: Option<PushConfig> = PushConfig::deserialize(push).ok();
        let push = push.context(
            "the part `push` of config.json needs a `server`, and may have a `ca_file` and `plain_http`, and \
             nothing else",
        )?;
        ensure!(
            push.ca_file.as_ref().is_none_or(|file| file.is_absolute()),
            "the `ca_file` in the part `push` of config.json is not an absolute path"
        );
        Ok(Some(push))
    }

    fn check(&self) -> Result<()> {
        self.listen.check()?;
        ensure!(self.port != 0 && self.pair_port != 0, "a port is 0");
        ensure!(
            self.port != self.pair_port,
            "port and pair_port are the same"
        );
        ensure!(
            self.projects.iter().all(|p| p.is_absolute()),
            "a project folder is not an absolute path"
        );
        ensure!(
            self.keep_logs_days != 0 && self.keep_logs_mb != 0,
            "keep_logs_days or keep_logs_mb is 0; to keep all logs, set large numbers"
        );
        Ok(())
    }
}

/// Whether the daemon may listen on this address: loopback, private, link-local, or the shared range
/// 100.64.0.0/10 that some VPNs use. Everything else is refused, so an unusual kind of address is too.
/// Ask this before each bind, also for an address that the daemon found by itself.
pub fn may_listen_on(addr: &IpAddr) -> bool {
    // Canonical, because ::ffff:0.0.0.0 and ::ffff:8.8.8.8 are IPv4 addresses in disguise.
    match addr.to_canonical() {
        IpAddr::V4(a) => {
            let [first, second, ..] = a.octets();
            let shared = first == 100 && (64..128).contains(&second);
            a.is_loopback() || a.is_private() || a.is_link_local() || shared
        }
        IpAddr::V6(a) => a.is_loopback() || a.is_unique_local() || a.is_unicast_link_local(),
    }
}

/// The open state folder. No other daemon can open it while this, or a [`Devices`] or
/// [`Audit`] from it, exists.
pub struct State {
    folder: Arc<Folder>,
    config: Config,
    devices: Devices,
    audit: Audit,
    events: Events,
}

impl State {
    /// `~/.jack-pilot`.
    pub fn default_dir() -> Result<PathBuf> {
        let home = std::env::home_dir().filter(|h| h.is_absolute());
        Ok(home.context("cannot find the home folder")?.join(STATE_DIR))
    }

    /// Open the state in `dir`, creating it on first use.
    pub fn open(dir: &Path) -> Result<Self> {
        Ok(Self::open_with(dir, Path::new(TMUTIL))?.0)
    }

    /// `open` with another program in place of `tmutil`, so that tests leave Time Machine alone. Also
    /// returns the thread that waits for that program, if it was needed.
    fn open_with(dir: &Path, tmutil: &Path) -> Result<(Self, Option<JoinHandle<()>>)> {
        let folder = Arc::new(Folder::open(dir)?);
        folder.remove_leftovers()?;

        let mut has_identity = false;
        for name in IDENTITY {
            has_identity |= folder.open_file(name)?.is_some();
        }
        let config: Config = folder.load(CONFIG)?.unwrap_or_default();
        config
            .check()
            .with_context(|| format!("{} is not valid", folder.path_of(CONFIG).display()))?;
        let devices = Devices::open(folder.clone(), has_identity)?;
        let audit = Audit::open(folder.clone())?;
        let events = Events::open(folder.clone());
        // Last, so that a start that is refused leaves nothing running.
        let excluding = folder.keep_out_of_backups(tmutil);
        let state = Self {
            folder,
            config,
            devices,
            audit,
            events,
        };
        Ok((state, excluding))
    }

    pub fn dir(&self) -> &Path {
        &self.folder.path
    }

    /// The daemon's identity, created on first use. That is only possible here, after the device list
    /// was written, so an identity without a list means that the list got lost.
    pub fn identity(&self) -> Result<Identity> {
        let id = Identity::load_or_create(&self.folder.path)?;
        self.folder.sync()?;
        Ok(id)
    }

    pub fn config(&self) -> &Config {
        &self.config
    }

    pub fn set_config(&mut self, config: Config) -> Result<()> {
        config.check()?;
        self.folder.save(CONFIG, &config)?;
        self.config = config;
        Ok(())
    }

    /// A shared handle: every clone sees each change at once.
    pub fn devices(&self) -> Devices {
        self.devices.clone()
    }

    /// A shared handle, like the one to the devices.
    pub fn audit(&self) -> Audit {
        self.audit.clone()
    }

    pub(crate) fn events(&self) -> Events {
        self.events.clone()
    }

    /// The access token for the ntfy server. An error names the file and nothing that is in it.
    pub(crate) fn push_token(&self) -> Result<String> {
        let file = self.folder.open_to_read(PUSH_TOKEN)?;
        read_push_token(file, &self.folder.path_of(PUSH_TOKEN))
    }
}

/// The folder on disk, locked for this process.
pub(crate) struct Folder {
    path: PathBuf,
    /// Also holds the lock. It is on the folder and not on a file in it, which somebody could take for
    /// a stale one and delete. The system releases it when the process ends, however it ends.
    handle: File,
}

impl Drop for Folder {
    fn drop(&mut self) {
        // Closing the file is not enough: a child process that is just being started has a copy of it
        // for a moment, and that would keep the lock.
        let _ = self.handle.unlock();
    }
}

impl Folder {
    fn open(dir: &Path) -> Result<Self> {
        let (path, handle) =
            open_dir(dir, true)?.with_context(|| format!("{} disappeared", dir.display()))?;

        match handle.try_lock() {
            Ok(()) => Ok(Self { path, handle }),
            Err(TryLockError::WouldBlock) => {
                bail!("another daemon already uses {}", path.display())
            }
            Err(TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("cannot lock {}", path.display()))
            }
        }
    }

    pub(crate) fn path_of(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    /// `None` if there is no such file.
    fn open_file(&self, name: &str) -> Result<Option<File>> {
        let path = self.path_of(name);
        let file = open_checked(&path, OpenOptions::new().read(true), 0)?;
        if let Some(file) = &file {
            let regular = file.metadata()?.is_file();
            ensure!(regular, "{} is not a regular file", path.display());
        }
        Ok(file)
    }

    /// Open a file to read it and to add to its end, creating it on first use.
    pub(crate) fn open_to_append(&self, name: &str) -> Result<File> {
        let path = self.path_of(name);
        let flags = libc::O_RDWR | libc::O_APPEND;
        let file = match checked(self.open_here(name, flags), &path)? {
            Some(file) => file,
            None => {
                let new = self.open_here(name, flags | libc::O_CREAT | libc::O_EXCL);
                let file = checked(new, &path)?
                    .with_context(|| format!("cannot create {}", path.display()))?;
                self.sync()?;
                file
            }
        };
        only_one_file(file, &path)
    }

    /// Open a file only to read it, with the checks of [`Self::open_to_append`]. It is not created.
    pub(crate) fn open_to_read(&self, name: &str) -> Result<File> {
        let path = self.path_of(name);
        let file = checked(self.open_here(name, libc::O_RDONLY), &path)?;
        let file = file.with_context(|| format!("there is no {}", path.display()))?;
        only_one_file(file, &path)
    }

    /// Looks in the folder that is locked, even if another one has taken its path since. The checks
    /// compare with the path, so then they refuse.
    fn open_here(&self, name: &str, flags: i32) -> io::Result<File> {
        let name = CString::new(name)?;
        let flags = flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
        let mode: libc::c_uint = 0o600;
        // SAFETY: the folder is open and the name ends with a zero byte, both until the call returns.
        let fd = unsafe { libc::openat(self.handle.as_raw_fd(), name.as_ptr(), flags, mode) };
        if fd < 0 {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: the descriptor was just opened, and nothing else owns it.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    /// Read a JSON file. `None` if there is no such file.
    pub(crate) fn load<T: DeserializeOwned>(&self, name: &str) -> Result<Option<T>> {
        let Some(mut file) = self.open_file(name)? else {
            return Ok(None);
        };
        let path = self.path_of(name);
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)
            .with_context(|| format!("cannot read {}", path.display()))?;
        parse(&bytes, &path).map(Some)
    }

    /// Replace a JSON file in one step. After an error the new contents may still be in place, if only
    /// the last sync failed.
    pub(crate) fn save(&self, name: &str, value: &impl Serialize) -> Result<()> {
        let path = self.path_of(name);
        write_private(&path, &encode(value)?)
            .with_context(|| format!("cannot save {}", path.display()))?;
        self.sync()
    }

    /// Makes a rename last through a power cut.
    fn sync(&self) -> Result<()> {
        self.handle
            .sync_all()
            .with_context(|| format!("cannot sync {}", self.path.display()))
    }

    /// `tmutil` can take many seconds, so it is only asked if the mark is missing, and nothing waits
    /// for it. Backups are only a matter of hygiene, so the daemon also runs if this fails.
    fn keep_out_of_backups(&self, tmutil: &Path) -> Option<JoinHandle<()>> {
        if is_kept_out_of_backups(&self.handle) {
            return None;
        }
        let (tmutil, dir) = (tmutil.to_path_buf(), self.path.clone());
        let exclude = move || {
            if let Err(e) = exclude_from_backups(&tmutil, &dir) {
                eprintln!("warning: {e:#}");
            }
        };
        let started = thread::Builder::new().spawn(exclude);
        started
            .inspect_err(|e| eprintln!("warning: cannot start a thread for tmutil: {e}"))
            .ok()
    }

    /// Remove what a killed daemon left half-written. The lock is held, so no daemon is writing now.
    fn remove_leftovers(&self) -> Result<()> {
        remove_leftovers(&self.path, |name| {
            is_leftover(name) || model::is_leftover(name) || is_half_a_push_token(name)
        })
    }
}

/// Removes the files whose names are `ours`.
pub(crate) fn remove_leftovers(dir: &Path, ours: impl Fn(&str) -> bool) -> Result<()> {
    let read = || format!("cannot list {}", dir.display());
    for entry in std::fs::read_dir(dir).with_context(read)? {
        let entry = entry.with_context(read)?;
        let ours = entry.file_name().to_str().is_some_and(&ours);
        if ours && entry.file_type()?.is_file() {
            std::fs::remove_file(entry.path())
                .with_context(|| format!("cannot remove {}", entry.path().display()))?;
        }
    }
    Ok(())
}

/// The contents of one of the JSON files.
fn parse<T: DeserializeOwned>(bytes: &[u8], path: &Path) -> Result<T> {
    #[derive(Deserialize)]
    struct Header {
        version: u32,
    }

    // serde_json's own message can quote the file, so only the position goes on.
    let damaged = |e: serde_json::Error| {
        anyhow::anyhow!(
            "{} is damaged (line {}, column {})",
            path.display(),
            e.line(),
            e.column()
        )
    };
    // The version first: another version may well have fields that this one does not know.
    let header: Header = serde_json::from_slice(bytes).map_err(damaged)?;
    ensure!(
        header.version == VERSION,
        "{} has a format version that this daemon does not know",
        path.display()
    );
    serde_json::from_slice(bytes).map_err(damaged)
}

/// Far more than any file of the daemon has.
pub(crate) const MOST_TO_LOOK_AT: u64 = 1 << 20;

/// Reads a JSON file of a state folder for who only looks: the folder is not opened as [`State`] does it,
/// so nothing is created, repaired, locked or kept out of backups. `None` if there is no such file.
pub(crate) fn peek<T: DeserializeOwned>(dir: &Path, name: &str) -> Result<Option<T>> {
    // Without a trailing slash, as in `Folder::open`.
    let dir: PathBuf = std::path::absolute(dir)?.components().collect();
    let mut options = OpenOptions::new();
    options.read(true);
    if open_checked(&dir, &mut options, libc::O_DIRECTORY)?.is_none() {
        return Ok(None);
    }
    let path = dir.join(name);
    let Some(file) = open_checked(&path, &mut options, 0)? else {
        return Ok(None);
    };
    let regular = file.metadata()?.is_file();
    ensure!(regular, "{} is not a regular file", path.display());
    let mut bytes = Vec::new();
    file.take(MOST_TO_LOOK_AT + 1).read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MOST_TO_LOOK_AT,
        "{} is too large",
        path.display()
    );
    parse(&bytes, &path).map(Some)
}

/// `config.json` read with [`peek`], with the defaults if there is none.
pub(crate) fn peek_config(dir: &Path) -> Result<Config> {
    let config: Config = peek(dir, CONFIG)?.unwrap_or_default();
    config.check()?;
    Ok(config)
}

/// Where the access token for the ntfy server is, in this state folder.
pub(crate) fn push_token_path(dir: &Path) -> PathBuf {
    dir.join(PUSH_TOKEN)
}

/// [`State::push_token`] for who only looks, as with [`peek`]. `None` if there is no such file.
pub(crate) fn peek_push_token(dir: &Path) -> Result<Option<String>> {
    let Some((dir, _)) = open_dir(dir, false)? else {
        return Ok(None);
    };
    let path = push_token_path(&dir);
    let Some(file) = open_checked(&path, OpenOptions::new().read(true), 0)? else {
        return Ok(None);
    };
    read_push_token(only_one_file(file, &path)?, &path).map(Some)
}

fn read_push_token(mut file: File, path: &Path) -> Result<String> {
    let mut token = String::new();
    file.read_to_string(&mut token)
        .with_context(|| format!("cannot read {}", path.display()))?;
    // An editor adds a line break.
    Ok(token.trim_end().into())
}

/// Whether the setup left this file half-written: `push-token.tmp4242`. Not if its process still runs, because the
/// setup can write it while a daemon starts.
pub(crate) fn is_half_a_push_token(name: &str) -> bool {
    let Some((PUSH_TOKEN, pid)) = name.split_once(".tmp") else {
        return false;
    };
    if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let runs = |pid: i32| {
        // SAFETY: signal 0 is never sent, the call only looks for the process.
        pid > 0 && pid as u32 != std::process::id() && unsafe { libc::kill(pid, 0) } == 0
    };
    !pid.parse().is_ok_and(runs)
}

pub(crate) fn only_one_file(file: File, path: &Path) -> Result<File> {
    let meta = file.metadata()?;
    ensure!(meta.is_file(), "{} is not a regular file", path.display());
    // Under a second name it could be read or changed where nobody looks for it.
    ensure!(
        meta.nlink() == 1,
        "{} has {} hard links, and only one is allowed",
        path.display(),
        meta.nlink()
    );
    Ok(file)
}

pub(crate) fn encode(value: &impl Serialize) -> Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec_pretty(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// The names `write_private` uses for its temporary files: `devices.tmp4242` for `devices.json`. And the one
/// of `own_log.rs`: `daemon.log.1.tmp4242`.
fn is_leftover(name: &str) -> bool {
    let Some((stem, pid)) = name.split_once(".tmp") else {
        return false;
    };
    let ours = stem == own_log::OLD
        || [CONFIG, CLEANING, devices::FILE, events::FILE, IDENTITY[0]]
            .iter()
            .any(|file| file.split_once('.').is_some_and(|(s, _)| s == stem));
    ours && !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit())
}

/// Opens a state folder without locking it, and returns its full path too. `None` if it does not exist and
/// is not to be created either.
pub(crate) fn open_dir(dir: &Path, create: bool) -> Result<Option<(PathBuf, File)>> {
    // Without a trailing slash: with one, the system would follow a symlink.
    let path: PathBuf = std::path::absolute(dir)?.components().collect();
    let mut options = OpenOptions::new();
    options.read(true);
    let mut handle = open_checked(&path, &mut options, libc::O_DIRECTORY)?;
    if handle.is_none() && create {
        create_private_dir(&path)?;
        handle = open_checked(&path, &mut options, libc::O_DIRECTORY)?;
    }
    Ok(handle.map(|handle| (path, handle)))
}

/// Opens a file that exists only to be locked. `None` if it does not exist and is not to be created either.
pub(crate) fn open_lock(path: &Path, create: bool) -> Result<Option<File>> {
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(create).mode(0o600);
    let file = open_checked(path, &mut options, 0)?;
    file.map(|file| only_one_file(file, path)).transpose()
}

/// Open a file or folder of ours, without following a symlink. `None` if it does not exist.
pub(crate) fn open_checked(
    path: &Path,
    options: &mut OpenOptions,
    flags: i32,
) -> Result<Option<File>> {
    // Non-blocking, because opening a named pipe would wait for its other end.
    options.custom_flags(flags | libc::O_NOFOLLOW | libc::O_NONBLOCK);
    checked(options.open(path), path)
}

/// Refuse what was opened if anyone but this user can use it. `None` if it does not exist. The checks
/// look at the open file, so it cannot be swapped between the check and its use.
fn checked(opened: io::Result<File>, path: &Path) -> Result<Option<File>> {
    let file = match opened {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(e) => {
            // The system's error for this differs between files and folders.
            if std::fs::symlink_metadata(path).is_ok_and(|m| m.is_symlink()) {
                bail!("{} is a symlink, which is not allowed here", path.display());
            }
            return Err(e).with_context(|| format!("cannot open {}", path.display()));
        }
    };
    // SAFETY: geteuid takes no arguments, touches no memory and cannot fail.
    check_owner(&file, path, unsafe { libc::geteuid() })?;
    check_private(&file, path)?;
    Ok(Some(file))
}

fn check_owner(file: &File, path: &Path, user: u32) -> Result<()> {
    let owner = file.metadata()?.uid();
    ensure!(
        owner == user,
        "{} belongs to another user (id {owner})",
        path.display()
    );
    Ok(())
}

/// Whether the folder has the mark, with any value.
fn is_kept_out_of_backups(folder: &File) -> bool {
    let fd = folder.as_raw_fd();
    // SAFETY: the folder is open and the name ends with a zero byte, both until the call returns.
    // Without a buffer it only returns the size.
    let size =
        unsafe { libc::fgetxattr(fd, NO_BACKUP_MARK.as_ptr(), std::ptr::null_mut(), 0, 0, 0) };
    // After any error `tmutil` is asked, which does no harm if it was not needed.
    size >= 0
}

/// For who is about to write a secret into an open folder: waits for `tmutil` if the mark is missing, and
/// fails if it is still missing then.
pub(crate) fn keep_out_of_backups_now(dir: &Path, folder: &File, tmutil: &Path) -> Result<()> {
    if is_kept_out_of_backups(folder) {
        return Ok(());
    }
    exclude_from_backups(tmutil, dir)?;
    ensure!(
        is_kept_out_of_backups(folder),
        "{} may end up in Time Machine backups: {} left no mark on it",
        dir.display(),
        tmutil.display()
    );
    Ok(())
}

/// Copies in backups would outlive a revoked device, and a restored old list would trust it again.
fn exclude_from_backups(tmutil: &Path, dir: &Path) -> Result<()> {
    let failed = || {
        format!(
            "{} may end up in Time Machine backups: {} failed",
            dir.display(),
            tmutil.display()
        )
    };
    let mut command = Command::new(tmutil);
    command.arg("addexclusion").arg(dir).stdin(Stdio::null());
    launch::keep_files_away(&mut command);
    let out = command.output().with_context(failed)?;
    if !out.status.success() {
        bail!("{} ({})", failed(), out.status);
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs::Permissions;
    use std::io::{BufRead, BufReader};
    use std::os::fd::OwnedFd;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::process::Child;

    use super::*;
    use crate::audit;

    /// Opens a state folder without touching Time Machine.
    pub(crate) fn open(dir: &Path) -> Result<State> {
        open_and_wait(dir, Path::new("/usr/bin/true"))
    }

    /// Also waits for the stand-in for `tmutil`, so that it does not outlive the test.
    fn open_and_wait(dir: &Path, tmutil: &Path) -> Result<State> {
        let (state, excluding) = State::open_with(dir, tmutil)?;
        if let Some(thread) = excluding {
            thread.join().unwrap();
        }
        Ok(state)
    }

    /// The usual temporary folder is open to others, and so refused as a state folder.
    pub(crate) fn private_tempdir() -> tempfile::TempDir {
        let private = Permissions::from_mode(0o700);
        let mut builder = tempfile::Builder::new();
        builder.permissions(private).tempdir().unwrap()
    }

    /// Two ends of a line as another thread has them that did not mark them close-on-exec yet. Their numbers are
    /// higher than any that a short program has by itself.
    pub(crate) fn unmarked_ends() -> [OwnedFd; 2] {
        let ends = std::os::unix::net::UnixStream::pair().unwrap();
        [ends.0, ends.1].map(|end| {
            // SAFETY: gives a new descriptor, which nobody else has, or an error.
            let copy = unsafe { libc::fcntl(end.as_raw_fd(), libc::F_DUPFD, 200) };
            assert!(copy >= 200);
            // SAFETY: as above.
            unsafe { OwnedFd::from_raw_fd(copy) }
        })
    }

    /// `open` is what `ls /dev/fd` said in a short program. `ls` opens a few files itself.
    pub(crate) fn assert_only_its_own(open: &str) {
        let numbers: Vec<u32> = open
            .split_whitespace()
            .map(|n| n.parse().unwrap())
            .collect();
        assert!(numbers.starts_with(&[0, 1, 2]), "{open}");
        assert!(numbers.iter().all(|number| *number < 10), "{open}");
    }

    pub(crate) fn refusal<T>(result: Result<T>) -> String {
        match result {
            Ok(_) => panic!("this must be refused"),
            Err(e) => format!("{e:#}"),
        }
    }

    pub(crate) fn chmod(path: &Path, mode: u32) {
        std::fs::set_permissions(path, Permissions::from_mode(mode)).unwrap();
    }

    fn mode(path: &Path) -> u32 {
        std::fs::symlink_metadata(path)
            .unwrap()
            .permissions()
            .mode()
            & 0o777
    }

    const CHILD_DIR: &str = "JACK_PILOT_TEST_DIR";

    /// A second copy of this test program that runs only `test`, on the state folder `dir`.
    pub(crate) struct Process(Child);

    impl Process {
        pub(crate) fn start(test: &str, dir: &Path) -> Self {
            let child = Command::new(std::env::current_exe().unwrap())
                .args(["--exact", test, "--ignored", "--nocapture"])
                .env(CHILD_DIR, dir)
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            Self(child)
        }

        pub(crate) fn id(&self) -> u32 {
            self.0.id()
        }

        /// Fails the test if the child ended with an error.
        pub(crate) fn has_ended(&mut self) -> bool {
            let status = self.0.try_wait().unwrap();
            assert!(status.is_none_or(|s| s.success()), "the child failed");
            status.is_some()
        }

        /// Waits until the child prints `word`, and returns what follows it on that line.
        fn wait_for(&mut self, word: &str) -> String {
            let out = BufReader::new(self.0.stdout.as_mut().unwrap());
            out.lines()
                .find_map(|line| Some(line.unwrap().split_once(word)?.1.trim().to_string()))
                .expect("the child ended early")
        }

        /// SIGKILL, which gives the child no chance to clean up.
        pub(crate) fn kill(&mut self) {
            // `wait` would close it, and wake a child that reads it before the signal has landed.
            let _stdin = self.0.stdin.take();
            self.0.kill().unwrap();
            self.0.wait().unwrap();
        }
    }

    impl Drop for Process {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    /// The folder a child has to work on. `None` when the test was not started by [`Process`].
    pub(crate) fn child_dir() -> Option<PathBuf> {
        std::env::var_os(CHILD_DIR).map(PathBuf::from)
    }

    #[test]
    fn config_round_trip_and_modes() {
        let tmp = private_tempdir();
        let dir = tmp.path().join("pilot");
        let mut state = open(&dir).unwrap();
        assert!(*state.config() == Config::default());
        assert!(state.config().projects.is_empty());
        assert_eq!(
            (state.config().port, state.config().pair_port),
            (47600, 47601)
        );

        let mut config = state.config().clone();
        config.listen = Listen {
            interfaces: vec!["en0".into()],
            addresses: vec!["10.0.0.10".parse().unwrap(), "fd00::1".parse().unwrap()],
        };
        config.port = 50000;
        config.projects = vec!["/work/shop-api".into()];
        state.set_config(config.clone()).unwrap();
        let id = state.identity().unwrap().fingerprint;
        assert!(*state.config() == config);
        drop(state);

        let state = open(&dir).unwrap();
        assert!(*state.config() == config);
        assert_eq!(state.identity().unwrap().fingerprint, id);

        assert_eq!(mode(&dir), 0o700);
        let mut names = Vec::new();
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            assert_eq!(mode(&entry.path()), 0o600, "{:?}", entry.path());
            names.push(entry.file_name().into_string().unwrap());
        }
        names.sort();
        assert_eq!(
            names,
            [
                "audit.log",
                "config.json",
                "devices.json",
                "identity.crt",
                "identity.key"
            ]
        );
    }

    #[test]
    fn a_short_config_keeps_the_other_defaults() {
        let tmp = private_tempdir();
        let config = r#"{"version": 1, "listen": {"addresses": ["10.0.0.10"]},
            "projects": ["/work/shop-api"]}"#;
        write_private(&tmp.path().join(CONFIG), config.as_bytes()).unwrap();
        let state = open(tmp.path()).unwrap();
        assert_eq!(state.config().port, 47600);
        assert_eq!(state.config().listen.interfaces, [OWN_INTERFACES]);
        assert_eq!(state.config().projects, [Path::new("/work/shop-api")]);
    }

    #[test]
    fn bad_config_is_refused_without_quoting_it() {
        let tmp = private_tempdir();
        let path = tmp.path().join(CONFIG);
        for (config, reason) in [
            ("", "damaged"),
            ("{", "damaged"),
            ("{}", "damaged"),
            (r#"{"version": 1} SECRET"#, "damaged (line 1, column 16)"),
            (r#"{"version": 1, "port": "SECRET"}"#, "damaged"),
            (r#"{"version": 1, "SECRET": 1}"#, "damaged"),
            (
                r#"{"version": 1, "listen": {"addresses": ["SECRET"]}}"#,
                "damaged",
            ),
            (r#"{"version": 2, "SECRET": 1}"#, "format version"),
            (r#"{"version": 1, "listen": "SECRET"}"#, "damaged"),
            (r#"{"version": 1, "listen": {"SECRET": []}}"#, "damaged"),
            (
                r#"{"version": 1, "listen": {"interfaces": [], "addresses": []}}"#,
                "empty",
            ),
            (
                r#"{"version": 1, "listen": {"interfaces": ["*"]}}"#,
                "the name of one interface",
            ),
            (
                r#"{"version": 1, "listen": {"interfaces": ["en0", "SECRET*"]}}"#,
                "the name of one interface",
            ),
            (
                r#"{"version": 1, "listen": {"interfaces": [""]}}"#,
                "the name of one interface",
            ),
            (
                r#"{"version": 1, "listen": {"addresses": ["0.0.0.0"]}}"#,
                "all interfaces",
            ),
            (
                r#"{"version": 1, "listen": {"addresses": ["10.0.0.10", "::"]}}"#,
                "all interfaces",
            ),
            (
                r#"{"version": 1, "listen": {"addresses": ["203.0.113.9"]}}"#,
                "is public",
            ),
            (
                r#"{"version": 1, "listen": {"addresses": ["10.0.0.10", "::ffff:8.8.8.8"]}}"#,
                "is public",
            ),
            (
                r#"{"version": 1, "listen": {"addresses": ["::ffff:0.0.0.0"]}}"#,
                "all interfaces",
            ),
            (r#"{"version": 1, "port": 0}"#, "port is 0"),
            (r#"{"version": 1, "pair_port": 0}"#, "port is 0"),
            (r#"{"version": 1, "port": 47601}"#, "the same"),
            (r#"{"version": 1, "keep_logs_days": 0}"#, "large numbers"),
            (r#"{"version": 1, "keep_logs_mb": 0}"#, "large numbers"),
            (r#"{"version": 1, "keep_logs_days": -1}"#, "damaged"),
            (r#"{"version": 1, "keep_logs_mb": "SECRET"}"#, "damaged"),
            (
                r#"{"version": 1, "projects": ["SECRET/shop-api"]}"#,
                "absolute",
            ),
        ] {
            write_private(&path, config.as_bytes()).unwrap();
            let error = refusal(open(tmp.path()));
            assert!(error.contains(path.to_str().unwrap()), "{error}");
            assert!(error.contains(reason), "{config}: {error}");
            assert!(!error.contains("SECRET"), "{error}");
        }
    }

    #[test]
    fn a_bad_new_config_is_not_saved() {
        let tmp = private_tempdir();
        let mut state = open(tmp.path()).unwrap();
        let mut config = state.config().clone();
        config.pair_port = config.port;
        assert!(state.set_config(config).is_err());
        for addr in ["203.0.113.9", "::ffff:8.8.8.8", "::"] {
            let mut config = state.config().clone();
            config.listen.addresses = vec![addr.parse().unwrap()];
            assert!(state.set_config(config).is_err(), "{addr}");
        }
        assert!(*state.config() == Config::default());
        assert!(!tmp.path().join(CONFIG).exists());
    }

    #[test]
    fn only_private_addresses_may_be_listened_on() {
        for addr in [
            "127.0.0.1",
            "10.0.0.10",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.0.10",
            "169.254.0.10",
            "100.64.0.1",
            "100.127.255.254",
            "::ffff:10.0.0.10",
            "::1",
            "fd00::1",
            "fe80::1",
        ] {
            assert!(may_listen_on(&addr.parse().unwrap()), "{addr}");
        }
        for addr in [
            "0.0.0.0",
            "8.8.8.8",
            "100.63.255.255",
            "100.128.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.0.2.10",
            "203.0.113.9",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::ffff:0.0.0.0",
            "::ffff:8.8.8.8",
            "::ffff:203.0.113.9",
            "::10.0.0.10",
            "64:ff9b::a00:a",
            "2001:db8::1",
            "2606:4700::1",
            "ff02::1",
        ] {
            assert!(!may_listen_on(&addr.parse().unwrap()), "{addr}");
        }
    }

    #[cfg(target_os = "macos")]
    fn chmod_list(change: &[&str], path: &Path) {
        let done = Command::new("/bin/chmod").args(change).arg(path).status();
        assert!(done.unwrap().success());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn access_lists_that_allow_anything_are_refused() {
        let tmp = private_tempdir();
        let dir = tmp.path().join("pilot");
        let mut state = open(&dir).unwrap();
        state.set_config(Config::default()).unwrap();
        state.identity().unwrap();
        drop(state);

        let files = [CONFIG, devices::FILE, audit::FILE, IDENTITY[0], IDENTITY[1]];
        let mut paths = vec![dir.clone()];
        paths.extend(files.map(|name| dir.join(name)));
        for path in paths {
            let private = mode(&path);
            chmod_list(&["+a", "everyone deny writeextattr"], &path);
            open(&dir).unwrap();
            // The entry that denies stays in front, so the check has to look past it.
            for entry in ["everyone allow read", "nobody allow write"] {
                chmod_list(&["+a", entry], &path);
                assert_eq!(mode(&path), private, "the mode does not show it");
                let error = refusal(open(&dir));
                let fix = format!("run: chmod -N {}", path.display());
                assert!(error.contains(&fix), "{error}");
                chmod_list(&["-a", entry], &path);
                open(&dir).unwrap();
            }
            chmod_list(&["-N"], &path);
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn a_new_folder_that_inherits_an_access_list_stays_empty() {
        let tmp = private_tempdir();
        let inherited = "everyone allow read,file_inherit,directory_inherit";
        chmod_list(&["+a", inherited], tmp.path());
        let dir = tmp.path().join("pilot");
        // The second time the folder is no longer new.
        for _ in 0..2 {
            let error = refusal(open(&dir));
            let fix = format!("run: chmod -N {}", dir.display());
            assert!(error.contains(&fix), "{error}");
            assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 0);
        }
        // The command in the message is enough, also for the files that come later.
        chmod_list(&["-N"], &dir);
        open(&dir).unwrap().identity().unwrap();
        open(&dir).unwrap();
    }

    #[test]
    fn anything_open_to_others_is_refused() {
        let tmp = private_tempdir();
        let dir = tmp.path();
        let mut state = open(dir).unwrap();
        state.set_config(Config::default()).unwrap();
        state.identity().unwrap();
        drop(state);
        for name in [
            "",
            CONFIG,
            devices::FILE,
            audit::FILE,
            IDENTITY[0],
            IDENTITY[1],
        ] {
            // `join("")` would add a slash.
            let path = if name.is_empty() {
                dir.into()
            } else {
                dir.join(name)
            };
            let private = mode(&path);
            for bits in [0o044, 0o040, 0o020, 0o001] {
                chmod(&path, private | bits);
                let error = refusal(open(dir));
                assert!(
                    error.contains(&format!("{} is open to others", path.display())),
                    "{error}"
                );
                assert_eq!(
                    mode(&path),
                    private | bits,
                    "a refusal must not repair the mode"
                );
            }
            chmod(&path, private);
        }
        open(dir).unwrap();
    }

    #[test]
    fn symlinks_are_refused() {
        let tmp = private_tempdir();
        let dir = tmp.path().join("pilot");
        let mut state = open(&dir).unwrap();
        state.set_config(Config::default()).unwrap();
        state.identity().unwrap();
        drop(state);

        let link = tmp.path().join("link");
        symlink(&dir, &link).unwrap();
        for path in [link.clone(), link.join(""), link.join(".")] {
            let error = refusal(open(&path));
            assert!(
                error.contains(&format!("{} is a symlink", link.display())),
                "{error}"
            );
        }

        for name in [CONFIG, devices::FILE, audit::FILE, IDENTITY[0], IDENTITY[1]] {
            let (path, moved) = (dir.join(name), tmp.path().join(name));
            std::fs::rename(&path, &moved).unwrap();
            for target in [moved.as_path(), Path::new("nowhere")] {
                symlink(target, &path).unwrap();
                let error = refusal(open(&dir));
                assert!(
                    error.contains(&format!("{} is a symlink", path.display())),
                    "{error}"
                );
                std::fs::remove_file(&path).unwrap();
            }
            std::fs::rename(&moved, &path).unwrap();
        }
        open(&dir).unwrap();
    }

    #[test]
    fn another_users_file_is_refused() {
        let tmp = tempfile::NamedTempFile::new().unwrap();
        let owner = tmp.as_file().metadata().unwrap().uid();
        check_owner(tmp.as_file(), tmp.path(), owner).unwrap();
        let error = refusal(check_owner(tmp.as_file(), tmp.path(), owner + 1));
        assert!(error.contains(tmp.path().to_str().unwrap()), "{error}");
    }

    #[test]
    fn a_named_pipe_is_refused_and_does_not_hang() {
        let tmp = private_tempdir();
        let path = tmp.path().join(CONFIG);
        let made = Command::new("mkfifo")
            .args(["-m", "600"])
            .arg(&path)
            .status();
        assert!(made.unwrap().success());
        let error = refusal(open(tmp.path()));
        assert!(error.contains("not a regular file"), "{error}");
    }

    #[test]
    fn only_our_own_leftovers_are_removed() {
        let tmp = private_tempdir();
        let ours = [
            "config.tmp1",
            "cleaning.tmp12",
            "devices.tmp4242",
            "events.tmp7",
            "identity.tmp77",
            // No process has this number.
            "push-token.tmp99999999",
        ];
        let others = [
            "notes.tmp1",
            "devices.tmp",
            "devices.tmp1x",
            "devices.json.tmp1",
            "push-token.tmp",
            "push-token.tmp1x",
            "push-token",
            "x",
        ];
        for name in ours.iter().chain(&others) {
            std::fs::write(tmp.path().join(name), "").unwrap();
        }
        std::fs::create_dir(tmp.path().join("devices.tmp5")).unwrap();
        open(tmp.path()).unwrap();
        for name in ours {
            assert!(!tmp.path().join(name).exists(), "{name}");
        }
        for name in others.iter().chain(&["devices.tmp5"]) {
            assert!(tmp.path().join(name).exists(), "{name}");
        }
    }

    #[test]
    fn a_second_daemon_is_refused_until_the_first_one_dies() {
        let tmp = private_tempdir();
        let mut first = Process::start("state::tests::child_holds_the_folder", tmp.path());
        let session = first.wait_for("holding, with session");
        let signal = |signal: &str| {
            let done = Command::new("/bin/kill").args([signal, &session]).status();
            done.unwrap().success()
        };
        let error = refusal(open(tmp.path()));
        assert!(error.contains("another daemon"), "{error}");
        assert!(error.contains(tmp.path().to_str().unwrap()), "{error}");
        // The first one is still there, so it was the lock that refused.
        assert!(!first.has_ended());

        // A session it started lives on, and must not keep the lock.
        first.kill();
        let reopened = open(tmp.path());
        assert!(
            signal("-KILL"),
            "the session ended too early to prove anything"
        );
        reopened.unwrap();
    }

    #[test]
    #[ignore = "runs in a second process, started by the test above"]
    fn child_holds_the_folder() {
        let Some(dir) = child_dir() else { return };
        let _state = open(&dir).unwrap();
        let mut session = Command::new("/bin/sleep")
            .arg("60")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        println!("holding, with session {}", session.id());
        // Ends when the parent does, even if the parent crashes.
        let _ = std::io::stdin().read(&mut [0]);
        let _ = session.kill();
        let _ = session.wait();
    }

    #[test]
    fn the_lock_lasts_as_long_as_any_handle() {
        let tmp = private_tempdir();
        let devices = open(tmp.path()).unwrap().devices();
        assert!(open(tmp.path()).is_err());
        drop(devices);
        open(tmp.path()).unwrap();
    }

    /// A stand-in for `tmutil`: a shell script in `dir`.
    fn stand_in(dir: &Path, script: &str) -> PathBuf {
        let tool = dir.join("tmutil");
        std::fs::write(&tool, format!("#!/bin/sh\n{script}\n")).unwrap();
        chmod(&tool, 0o700);
        tool
    }

    #[test]
    fn state_start_does_not_wait_for_tmutil() {
        let tmp = private_tempdir();
        // It ends when the test says so, or after a while if the test cannot.
        let script = r#"for _ in $(seq 200); do [ -e "$0.go" ] && break; sleep 0.05; done
            : > "$0.done""#;
        let tool = stand_in(tmp.path(), script);
        let (go, done) = (tmp.path().join("tmutil.go"), tmp.path().join("tmutil.done"));
        let (_state, excluding) = State::open_with(&tmp.path().join("pilot"), &tool).unwrap();
        assert!(!done.exists(), "the start waited for it");
        std::fs::write(go, "").unwrap();
        excluding.expect("tmutil was not asked").join().unwrap();
        assert!(done.exists());
    }

    #[test]
    fn state_asks_tmutil_only_if_the_mark_is_missing() {
        assert_eq!(TMUTIL, "/usr/bin/tmutil");
        let mark = "com.apple.metadata:com_apple_backup_excludeItem";
        assert_eq!(NO_BACKUP_MARK.to_str(), Ok(mark));

        let tmp = private_tempdir();
        let tool = stand_in(tmp.path(), r#"printf '%s\n' "$@" >> "$0.args""#);
        let (args, dir) = (tmp.path().join("tmutil.args"), tmp.path().join("pilot"));
        let asked = || {
            open_and_wait(&dir, &tool).unwrap();
            let asked = std::fs::read_to_string(&args).unwrap_or_default();
            let _ = std::fs::remove_file(&args);
            asked
        };
        let xattr = |change: &[&str]| {
            let done = Command::new("/usr/bin/xattr")
                .args(change)
                .arg(&dir)
                .status();
            assert!(done.unwrap().success());
        };
        let once = format!("addexclusion\n{}\n", dir.display());
        assert_eq!(asked(), once);
        // The stand-in leaves no mark, so the next start tries again.
        assert_eq!(asked(), once);
        for value in ["anything", ""] {
            xattr(&["-w", mark, value]);
            assert_eq!(asked(), "", "with the value {value:?}");
        }
        xattr(&["-d", mark]);
        assert_eq!(asked(), once);
    }

    #[test]
    fn tmutil_gets_no_open_files_of_the_daemon() {
        let tmp = private_tempdir();
        let _ends = unmarked_ends();
        let tool = stand_in(tmp.path(), r#"echo $(/bin/ls /dev/fd) > "$0.open""#);
        open_and_wait(&tmp.path().join("pilot"), &tool).unwrap();
        let open = std::fs::read_to_string(tmp.path().join("tmutil.open"));
        assert_only_its_own(&open.unwrap());
    }

    #[test]
    fn a_failed_backup_exclusion_is_only_a_warning() {
        let tmp = private_tempdir();
        for tool in ["/usr/bin/false", "/nonexistent/tmutil"] {
            let tool = Path::new(tool);
            let error = refusal(exclude_from_backups(tool, tmp.path()));
            assert!(error.contains(tmp.path().to_str().unwrap()), "{error}");
            open_and_wait(tmp.path(), tool).unwrap();
        }
    }
}
