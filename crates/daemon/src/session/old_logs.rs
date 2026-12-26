//! Deletes the logs of ended sessions: some time after their last activity, and earlier, the oldest first,
//! while all logs together are too large. Jack's own record of the conversation is not touched.
//!
//! **What can go** is a folder with the id of a session, made like the daemon makes it. Never that of a
//! session that is open, that somebody follows, or whose last Jack may still be at work. Only files that the
//! daemon writes are deleted, one by one and through the opened folder. Whatever else is there stays, and
//! so does its folder.
//!
//! **A removal** has these steps, and whoever comes in between hears that there is no such session:
//! 1. Nobody can resume, follow or rename the session any more. If somebody was first, it stays.
//! 2. `session.json` becomes `removed.json`. Without the first there is no session, and the second says that
//!    the rest has to go. So after a crash the next start goes on here. If `session.json` is not as the
//!    daemon made it, it could not go with the rest and would still be a session. Then nothing is deleted.
//! 3. The files are deleted, `removed.json` as the last one, and then the folder.
//!
//! **The last activity** is the time in the newest message. The time of a file would change with a copy or a
//! backup. If the newest message cannot be read, it is the last moment at which anything in the folder was
//! changed in any way. The system keeps that time, and no program can set it back. So a damaged log stays for
//! the usual time after the damage, and not for ever.
//!
//! **The clock can be wrong.** If it is suddenly years ahead, every log looks old. So the time of each check
//! is noted, and if more than [`GAP`] has passed since the last one, no log goes because of its age until the
//! clock has gone on for another day. A Mac that was off for so long only deletes a day later. A smaller jump
//! cannot be told from a daemon that did not run, and the first check of all has nothing to compare with.

use std::collections::HashSet;
use std::fs::File;
use std::io::{ErrorKind, Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use jack_pilot_proto::identity::{check_private, write_private};
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::log::{note, open_folder, open_private, split, SUFFIX};
use super::manager::{session_id, Standing, ABOUT};
use super::{at, recover, Manager};
use crate::admin::printable;
use crate::devices::now;
use crate::state::{self, Config};

/// In place of `session.json` while a session is being removed.
const MARK: &str = "removed.json";
/// The reason if an earlier removal did not get to its end.
const CUT_OFF: &str = "this is the rest of a removal that was cut off";
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const DAY_MS: u64 = DAY.as_millis() as u64;
/// Between two checks, in milliseconds. After a longer one, the clock may have jumped.
const GAP: u64 = 7 * DAY_MS;
/// Until a doubtful clock is believed. Less than a day, so that the check on the next day does it.
const PROBATION: u64 = DAY_MS - DAY_MS / 24;
/// Of the end of a log, to find its last message. Most are much shorter.
const TAIL: u64 = 64 << 10;

/// The clocks, which tests replace.
#[derive(Clone)]
struct Clocks {
    /// Milliseconds since the Unix epoch.
    wall: Arc<dyn Fn() -> u64 + Send + Sync>,
    /// The time since some moment in the past. It goes on while the Mac sleeps.
    steady: Arc<dyn Fn() -> Duration + Send + Sync>,
    /// How often to look whether a day is over. The runtime's own clock stands still while the Mac sleeps.
    look_every: Duration,
}

impl Default for Clocks {
    fn default() -> Self {
        Self {
            wall: Arc::new(now),
            steady: Arc::new(since_boot),
            look_every: Duration::from_secs(5 * 60),
        }
    }
}

fn since_boot() -> Duration {
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: the place is valid during the call, which cannot fail for this clock.
    unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut now) };
    Duration::new(now.tv_sec as u64, now.tv_nsec as u32)
}

pub(super) struct Cleaner {
    manager: Manager,
    keep_days: u32,
    keep_mb: u64,
    clocks: Clocks,
    /// What the log on this Mac has already, so that it does not say the same every day.
    told: HashSet<String>,
}

/// The log of an ended session.
#[derive(Clone, Copy)]
struct Old {
    id: Uuid,
    last: Last,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Last {
    Message(u64),
    /// The newest message cannot be read.
    Change(u64),
}

impl Last {
    fn at(self) -> u64 {
        match self {
            Self::Message(at) | Self::Change(at) => at,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Why {
    Age,
    Size,
}

impl Cleaner {
    pub fn new(manager: Manager, config: &Config) -> Self {
        Self {
            manager,
            keep_days: config.keep_logs_days,
            keep_mb: config.keep_logs_mb,
            clocks: Clocks::default(),
            told: HashSet::new(),
        }
    }

    /// Checks now and then once a day.
    pub async fn run(mut self) {
        loop {
            let begun = (self.clocks.steady)();
            let checked = tokio::task::spawn_blocking(move || {
                self.check();
                self
            });
            self = match checked.await {
                Ok(cleaner) => cleaner,
                Err(e) => return note(&format!("old logs are not cleaned up any more: {e}")),
            };
            loop {
                let left = (begun + DAY).saturating_sub((self.clocks.steady)());
                if left.is_zero() {
                    break;
                }
                tokio::time::sleep(left.min(self.clocks.look_every)).await;
            }
        }
    }

    fn tell(&mut self, line: String) {
        if self.told.insert(line.clone()) {
            note(&line);
        }
    }

    /// Reads and deletes files.
    fn check(&mut self) {
        if let Err(e) = self.look_through() {
            let why = printable(&format!("{e:#}"));
            self.tell(format!("old logs cannot be cleaned up: {why}"));
        }
    }

    fn look_through(&mut self) -> Result<()> {
        let now = (self.clocks.wall)();
        let path = self.manager.sessions_dir();
        let sessions = open_folder(&path)?;
        let (mut total, mut old) = (0, Vec::new());
        for name in at::names(&sessions).context("cannot list the sessions")? {
            let Some(id) = name.to_str().and_then(session_id) else {
                continue;
            };
            // After the list: a folder that is in it belongs to a session that has its place by now.
            let standing = self.manager.standing(id);
            match self.look_at(&sessions, &path, id, standing) {
                Ok((size, found)) => {
                    total += size;
                    old.extend(found);
                }
                // It takes no part in anything, also not in the size.
                Err(e) => self.stays(id, &format!("{e:#}")),
            }
        }
        old.sort_by_key(|old| (old.last.at(), old.id));

        let keep = u64::from(self.keep_days) * DAY_MS;
        let is_old = |old: &Old| old.last.at().saturating_add(keep) <= now;
        if self.believes(now) {
            let rest = old.partition_point(is_old);
            for old in old.drain(..rest) {
                total -= self.remove(&sessions, &path, old, Why::Age).min(total);
            }
        }
        let limit = self.keep_mb.saturating_mul(1_000_000);
        for old in old {
            if total <= limit {
                break;
            }
            total -= self.remove(&sessions, &path, old, Why::Size).min(total);
        }
        if total > limit {
            self.tell(format!(
                "all logs together take more than {} MB, but no other can go now: their sessions run, are \
                 followed or had to stay",
                self.keep_mb
            ));
        }
        Ok(())
    }

    /// The size of a session's files, and the session if it may be removed. Finishes an earlier removal.
    fn look_at(
        &mut self,
        sessions: &File,
        path: &Path,
        id: Uuid,
        standing: Standing,
    ) -> Result<(u64, Option<Old>)> {
        let Some(found) = Found::look(sessions, path, id)? else {
            return Ok((0, None));
        };
        if standing == Standing::Open {
            return Ok((found.size(), None));
        }
        if standing == Standing::Unknown {
            if found.is_marked() {
                found.check_about()?;
                let left = found.size();
                return Ok((left - self.delete(sessions, found, CUT_OFF), None));
            }
            if found.files.is_empty() {
                if found.foreign > 0 {
                    self.tell_foreign(id, found.foreign);
                } else {
                    // The last step of a removal is missing, or the first one of a start.
                    at::remove_folder(sessions, &id.to_string())?;
                }
                return Ok((0, None));
            }
        }
        let last = found.last_activity();
        Ok((found.size(), Some(Old { id, last })))
    }

    /// Returns how many bytes are free now.
    fn remove(&mut self, sessions: &File, path: &Path, old: Old, why: Why) -> u64 {
        match self.try_to_remove(sessions, path, old, why) {
            Ok(freed) => freed,
            Err(e) => {
                self.stays(old.id, &format!("{e:#}"));
                0
            }
        }
    }

    fn try_to_remove(&mut self, sessions: &File, path: &Path, old: Old, why: Why) -> Result<u64> {
        let Old { id, last } = old;
        // Held to the end, so that no Jack starts here.
        let claim = match self.manager.standing(id) {
            Standing::Open => return Ok(0),
            Standing::Unknown => None,
            Standing::Ended => match self.manager.claim(id) {
                Some(claim) => Some(claim),
                None => return Ok(0),
            },
        };
        let gone = recover::is_gone(&path.join(id.to_string()));
        match gone.context("it is not certain that its last Jack is gone")? {
            Some(true) => {}
            Some(false) => bail!("its last Jack still runs"),
            // From an older daemon, or from a start that a crash cut off. No Jack works on for days.
            None if why == Why::Age => {}
            None => bail!(
                "nothing says whether its last Jack is gone, so it goes only because of its age"
            ),
        }
        // Again, because time has passed. Somebody may have used the session in between.
        let Some(found) = Found::look(sessions, path, id)? else {
            return Ok(0);
        };
        if found.last_activity() != last {
            return Ok(0);
        }
        found.check_about()?;
        if claim.as_ref().is_some_and(|claim| !claim.close()) {
            return Ok(0);
        }
        if let Err(e) = found.mark() {
            if let Some(claim) = &claim {
                claim.reopen();
            }
            return Err(e).context("it cannot be marked as removed");
        }
        if let Some(claim) = &claim {
            self.manager.forget(claim);
        }
        let days = self.keep_days;
        let why = match (why, last) {
            (Why::Age, Last::Message(_)) => {
                format!("its last activity was {days} days ago or earlier")
            }
            (Why::Age, Last::Change(_)) => format!(
                "its last activity cannot be read, and nothing has changed in it for {days} days"
            ),
            (Why::Size, _) => format!("all logs together took more than {} MB", self.keep_mb),
        };
        // With the mark, which has replaced or joined the others.
        let Some(found) = Found::look(sessions, path, id)? else {
            return Ok(0);
        };
        Ok(self.delete(sessions, found, &why))
    }

    /// Deletes what is left of a session that nobody can see any more. Returns how many bytes are free now.
    fn delete(&mut self, sessions: &File, found: Found, why: &str) -> u64 {
        let id = found.id;
        let (freed, done) = found.delete(sessions);
        match done {
            Ok(()) => note(&format!("the log of session {id} is removed: {why}")),
            Err(e) => self.tell(format!(
                "a part of the log of session {id} cannot be removed yet: {e}"
            )),
        }
        if found.foreign > 0 {
            self.tell_foreign(id, found.foreign);
        }
        freed
    }

    fn tell_foreign(&mut self, id: Uuid, count: usize) {
        self.tell(format!(
            "in the folder of session {id}, {count} files or folders that are not from this daemon are left alone"
        ));
    }

    fn stays(&mut self, id: Uuid, why: &str) {
        let why = printable(why);
        self.tell(format!("the log of session {id} is not cleaned up: {why}"));
    }

    /// Whether the clock is good enough to say how old a log is. Notes the time of this check.
    fn believes(&mut self, now: u64) -> bool {
        let path = self.manager.state_dir().join(state::CLEANING);
        let last = Checked::load(&path);
        let doubted = last.and_then(|last| last.doubts(now));
        let checked = Checked {
            version: state::VERSION,
            // While in doubt, the last time that was certain.
            at: last
                .filter(|_| doubted.is_some())
                .map_or(now, |last| last.at),
            doubted,
        };
        let saved = state::encode(&checked).and_then(|text| write_private(&path, &text));
        if let Err(e) = saved {
            let why = printable(&format!("{e:#}"));
            self.tell(format!("the time of the cleaning cannot be noted: {why}"));
        }
        if doubted == Some(now) {
            note(
                "the last look at old logs was long ago, or the clock of this Mac has jumped. So no log is \
                 removed because of its age before tomorrow",
            );
        }
        doubted.is_none()
    }
}

/// `cleaning.json`
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Checked {
    version: u32,
    /// The last check with a clock that could be believed.
    at: u64,
    /// The first one since then with a clock that could not.
    doubted: Option<u64>,
}

impl Checked {
    /// `None` if there was no check yet.
    fn load(path: &Path) -> Option<Self> {
        if std::fs::symlink_metadata(path).is_err_and(|e| e.kind() == ErrorKind::NotFound) {
            return None;
        }
        let text = open_private(path, false).and_then(|file| Ok(std::io::read_to_string(file)?));
        let checked = text.ok().and_then(|text| serde_json::from_str(&text).ok());
        let checked = checked.filter(|checked: &Self| checked.version == state::VERSION);
        // Then nothing says when the last one was, so it was too long ago.
        Some(checked.unwrap_or(Self {
            version: state::VERSION,
            at: 0,
            doubted: None,
        }))
    }

    /// Since when the clock is in doubt. A clock that goes back only makes logs younger.
    fn doubts(self, now: u64) -> Option<u64> {
        if now <= self.at.saturating_add(GAP) {
            return None;
        }
        match self.doubted {
            Some(since) if (since..since.saturating_add(PROBATION)).contains(&now) => Some(since),
            Some(since) if now >= since && now <= since.saturating_add(GAP) => None,
            // For the first time, or it has jumped again.
            _ => Some(now),
        }
    }
}

/// Whether nothing in this folder makes a session any more, so that its rest is only for the cleaning.
pub(super) fn is_half_removed(dir: &Path) -> bool {
    let id = dir
        .file_name()
        .and_then(|n| n.to_str())
        .and_then(session_id);
    let (Some(id), Some(sessions)) = (id, dir.parent()) else {
        return false;
    };
    let found = open_folder(sessions).and_then(|open| Found::look(&open, sessions, id));
    matches!(found, Ok(Some(found)) if found.is_marked() || found.files.is_empty())
}

/// What is in the folder of one session.
struct Found {
    id: Uuid,
    dir: File,
    files: Vec<Ours>,
    /// How many things in it are not from this daemon.
    foreign: usize,
    /// One of them is where a log should be.
    foreign_log: bool,
    /// One of them is where `session.json` should be. The daemon may still read it as one.
    foreign_about: bool,
    /// When the folder itself was changed.
    changed: u64,
}

/// A file that this daemon wrote.
struct Ours {
    name: String,
    /// The first number in it, if it is a log.
    log: Option<u64>,
    size: u64,
    /// When anything about it was changed. Unlike the time of the last write, nobody can set it.
    changed: u64,
}

/// The number of the first message, if this is how the daemon names a log.
fn log_number(name: &str) -> Option<u64> {
    let first = name.strip_suffix(SUFFIX)?.parse().ok()?;
    (first > 0 && name == format!("{first:016}{SUFFIX}")).then_some(first)
}

/// Whether the daemon writes files with this name into the folder of a session.
fn is_ours(name: &str) -> bool {
    if [ABOUT, MARK, recover::NOTE].contains(&name) || log_number(name).is_some() {
        return true;
    }
    // What `write_private` leaves after a crash: `session.tmp4242` for `session.json`.
    let Some((stem, pid)) = name.split_once(".tmp") else {
        return false;
    };
    let is_pid = pid.parse::<u32>().is_ok_and(|n| n.to_string() == pid);
    let of_json = [ABOUT, recover::NOTE].map(|file| file.trim_end_matches(".json"));
    is_pid && (of_json.contains(&stem) || log_number(&format!("{stem}{SUFFIX}")).is_some())
}

fn millis(seconds: i64, nanos: i64) -> u64 {
    u64::try_from(seconds).unwrap_or(0) * 1000 + u64::try_from(nanos).unwrap_or(0) / 1_000_000
}

impl Found {
    /// `None` if there is no such folder. An error if it is not one that the daemon made. `path` is that of
    /// `sessions`.
    fn look(sessions: &File, path: &Path, id: Uuid) -> Result<Option<Self>> {
        let name = id.to_string();
        let dir = match at::open(sessions, &name, libc::O_DIRECTORY) {
            Ok(dir) => dir,
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e).context("its folder cannot be opened, or is a link or a file"),
        };
        check_private(&dir, &path.join(&name))?;
        let meta = dir.metadata()?;
        // SAFETY: geteuid takes no arguments, touches no memory and cannot fail.
        let user = unsafe { libc::geteuid() };
        ensure!(
            meta.uid() == user && meta.mode() & 0o7777 == 0o700,
            "its folder has another owner or mode than this daemon gives it"
        );
        let mut found = Self {
            id,
            files: Vec::new(),
            foreign: 0,
            foreign_log: false,
            foreign_about: false,
            changed: millis(meta.ctime(), meta.ctime_nsec()),
            dir,
        };
        for name in at::names(&found.dir).context("its folder cannot be read")? {
            let stat = match at::stat(&found.dir, &name) {
                Ok(stat) => stat,
                // A session that runs drops its oldest messages.
                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                Err(e) => return Err(e).context("a file in its folder cannot be looked at"),
            };
            // Under a second name it would still be there afterwards.
            let made_here = stat.st_mode & libc::S_IFMT == libc::S_IFREG
                && stat.st_mode & 0o7777 == 0o600
                && stat.st_uid == user
                && stat.st_nlink == 1;
            let known = name.to_str().filter(|name| is_ours(name));
            let log = known.and_then(log_number);
            match known {
                Some(name) if made_here => found.files.push(Ours {
                    name: name.into(),
                    log,
                    size: u64::try_from(stat.st_size).unwrap_or(0),
                    changed: millis(stat.st_ctime, stat.st_ctime_nsec),
                }),
                _ => {
                    found.foreign += 1;
                    found.foreign_log |= log.is_some();
                    found.foreign_about |= known == Some(ABOUT);
                }
            }
        }
        Ok(Some(found))
    }

    fn size(&self) -> u64 {
        self.files.iter().map(|file| file.size).sum()
    }

    fn has(&self, name: &str) -> bool {
        self.files.iter().any(|file| file.name == name)
    }

    fn is_marked(&self) -> bool {
        self.has(MARK)
    }

    /// Whether the daemon would find a `session.json` now. For macOS `Session.json` is the same name, but the
    /// list has it as a foreign file.
    fn finds_about(&self) -> bool {
        let found = at::stat(&self.dir, ABOUT.as_ref());
        // If the system does not tell, there may be one.
        !found.is_err_and(|e| e.kind() == ErrorKind::NotFound)
    }

    /// Whether nothing makes a session of the folder once our files are gone.
    fn check_about(&self) -> Result<()> {
        ensure!(
            !self.foreign_about && (self.has(ABOUT) || !self.finds_about()),
            "its {ABOUT} has a second name, or another spelling, mode or owner than this daemon gives it"
        );
        Ok(())
    }

    fn last_activity(&self) -> Last {
        if let Ok(Some(at)) = self.newest_message() {
            return Last::Message(at);
        }
        let files = self.files.iter().map(|file| file.changed);
        Last::Change(files.fold(self.changed, u64::max))
    }

    /// The time of the newest message. `None` if there is no message at all.
    fn newest_message(&self) -> Result<Option<u64>> {
        #[derive(Deserialize)]
        struct Message {
            ts: u64,
        }

        ensure!(!self.foreign_log, "one of the logs is not ours");
        let logs = self.files.iter().filter_map(|file| Some((file.log?, file)));
        let mut logs: Vec<_> = logs.collect();
        logs.sort_by_key(|(first, _)| *first);
        for (_, log) in logs.into_iter().rev() {
            let mut file = at::open(&self.dir, &log.name, libc::O_RDONLY)?;
            ensure!(file.metadata()?.is_file(), "it was replaced");
            // Without a message, a crash came right after the start of a new file.
            if let Some(line) = last_line(&mut file)? {
                let (_, message) = split(&line).context("the last message is damaged")?;
                return Ok(Some(serde_json::from_slice::<Message>(message)?.ts));
            }
        }
        Ok(None)
    }

    /// From here on this is no session any more, also after a crash. After an error it still is one.
    fn mark(&self) -> Result<()> {
        let mut is_new = false;
        if self.has(ABOUT) {
            at::rename(&self.dir, ABOUT, MARK)?;
        } else if !self.is_marked() {
            let new = libc::O_WRONLY | libc::O_CREAT | libc::O_EXCL;
            at::open(&self.dir, MARK, new)?;
            is_new = true;
        }
        // Somebody can have put one there since the look, and with it this is a session.
        if self.finds_about() {
            if is_new {
                at::remove_file(&self.dir, MARK)?;
            }
            bail!("there is another {ABOUT} now");
        }
        Ok(())
    }

    /// Returns how many bytes are free now, also after an error.
    fn delete(&self, sessions: &File) -> (u64, std::io::Result<()>) {
        // The mark comes first, also in a power cut.
        let (mut freed, mut done) = (0, self.dir.sync_all());
        if done.is_err() {
            return (freed, done);
        }
        let (mark, others): (Vec<_>, Vec<_>) = self.files.iter().partition(|f| f.name == MARK);
        for file in others.into_iter().chain(mark) {
            // The mark stays as long as anything else of ours is there.
            if file.name == MARK && done.is_err() {
                break;
            }
            match at::remove_file(&self.dir, &file.name) {
                Ok(()) => freed += file.size,
                Err(e) if e.kind() == ErrorKind::NotFound => {}
                Err(e) => done = Err(e),
            }
        }
        if done.is_ok() && self.foreign == 0 {
            // It is empty now. If something has just come in, this fails, and nothing is lost.
            done = at::remove_folder(sessions, &self.id.to_string());
        }
        (freed, done)
    }
}

/// The last whole line of a log, after its header. `None` if there is only the header.
fn last_line(file: &mut File) -> Result<Option<Vec<u8>>> {
    let size = file.metadata()?.len();
    let mut tail = TAIL;
    loop {
        let from = size.saturating_sub(tail);
        file.seek(SeekFrom::Start(from))?;
        let mut end = Vec::new();
        file.take(tail).read_to_end(&mut end)?;
        // What comes after the last line break was cut off by a crash, and nobody has seen it.
        let mut breaks = end.iter().enumerate().rev().filter(|(_, b)| **b == b'\n');
        let (last, before) = (breaks.next(), breaks.next());
        if let (Some((last, _)), Some((before, _))) = (last, before) {
            return Ok(Some(end[before + 1..last].to_vec()));
        }
        if from == 0 {
            ensure!(last.is_some(), "the header is damaged");
            return Ok(None);
        }
        tail *= 8;
    }
}

#[cfg(test)]
mod tests;
