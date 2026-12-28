//! What the wizard has changed on this Mac: `setup.json` in the state folder.
//!
//! Each change is written down, with the old value, before it is made, and marked after it was made. So
//! whenever the wizard is ended, the record says which single change is in doubt. The file is replaced in one
//! step, so it is always a whole one. One that can't be read is never overwritten: it may be the only thing
//! that knows the old values.
//!
//! The daemon can run meanwhile and hold the lock of the state folder. So the wizard has a lock of its own,
//! which is a file that stays: whoever deletes a lock file can take it from under somebody else.

use std::fs::{File, TryLockError};
use std::path::{Path, PathBuf};

use anyhow::{bail, ensure, Context, Result};
use serde::{Deserialize, Serialize};

use super::place::Place;
use super::stopped;
use crate::admin::printable;
use crate::state;

const FILE: &str = "setup.json";
const LOCK: &str = "setup.lock";

/// What was somewhere, or will be: all that the record can say about it.
///
/// **The rule: no secret goes in.** No key, no token, no pairing code, no password, and no hash of one. The
/// record is a plain file, and its values are shown on the screen. That is why nothing turns into a value by
/// itself: text only gets in through [`Value::without_secret`], whose name is the question to ask, and for
/// everything else there is [`Value::not_kept`].
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Value(Kind);

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Kind {
    Nothing,
    Number(i64),
    Flag(bool),
    Text(String),
    NotKept,
}

impl Value {
    /// There is no such file or setting.
    pub fn nothing() -> Self {
        Self(Kind::Nothing)
    }

    pub fn number(number: i64) -> Self {
        Self(Kind::Number(number))
    }

    pub fn flag(flag: bool) -> Self {
        Self(Kind::Flag(flag))
    }

    /// For text that may be read by anybody who sees this screen or this file.
    pub fn without_secret(text: impl Into<String>) -> Self {
        Self(Kind::Text(text.into()))
    }

    /// There is a value, and it is not kept here. The wizard can't tell it from another one, so it asks
    /// before it touches it again.
    pub fn not_kept() -> Self {
        Self(Kind::NotKept)
    }

    pub fn as_number(&self) -> Option<i64> {
        match self.0 {
            Kind::Number(number) => Some(number),
            _ => None,
        }
    }

    pub fn as_flag(&self) -> Option<bool> {
        match self.0 {
            Kind::Flag(flag) => Some(flag),
            _ => None,
        }
    }

    pub fn as_text(&self) -> Option<&str> {
        match &self.0 {
            Kind::Text(text) => Some(text),
            _ => None,
        }
    }

    pub fn is_nothing(&self) -> bool {
        self.0 == Kind::Nothing
    }

    /// Whether both are certainly the same. Never with a value that is not kept, and therefore there is no
    /// `==` for values.
    pub fn is(&self, other: &Self) -> bool {
        self.0 == other.0 && self.0 != Kind::NotKept
    }

    /// Whether nothing speaks against it that both are the same.
    pub(super) fn can_be(&self, other: &Self) -> bool {
        self.0 == other.0
    }

    /// For a person, on one line.
    pub(super) fn shown(&self) -> String {
        const LONGEST: usize = 60;
        match &self.0 {
            Kind::Nothing => "nothing".into(),
            Kind::Number(number) => number.to_string(),
            Kind::Flag(true) => "yes".into(),
            Kind::Flag(false) => "no".into(),
            Kind::NotKept => "a value that is not shown".into(),
            Kind::Text(text) => {
                let whole = text.chars().count() <= LONGEST;
                let start: String = text.chars().take(LONGEST).collect();
                let start = printable(&start);
                if whole {
                    format!("\"{start}\"")
                } else {
                    format!("\"{start}…\" ({} bytes)", text.len())
                }
            }
        }
    }
}

/// One thing that a step changes. The name, with the path if there is one, says which: it has to stay the
/// same from version to version, or an older record can't be undone.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Thing {
    /// In words that a person understands, because it is shown.
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub path: Option<PathBuf>,
}

impl Thing {
    pub fn named(name: &str) -> Self {
        Self {
            name: name.into(),
            path: None,
        }
    }

    pub fn at(name: &str, path: &Path) -> Self {
        Self {
            name: name.into(),
            path: Some(path.into()),
        }
    }

    pub(super) fn shown(&self) -> String {
        let name = printable(&self.name);
        match &self.path {
            Some(path) => format!("{name} ({})", printable(&path.to_string_lossy())),
            None => name,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Change {
    #[serde(flatten)]
    pub thing: Thing,
    pub before: Value,
    pub after: Value,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum Progress {
    /// It may have been made or not.
    Planned,
    /// It was made and checked.
    Made,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(super) struct Entry {
    /// The id of the step.
    pub step: String,
    pub progress: Progress,
    #[serde(flatten)]
    pub change: Change,
}

#[derive(Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Contents {
    version: u32,
    /// The answer to a question that several steps share. It is no change, so there is nothing to undo.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    remote_access: Option<bool>,
    /// The oldest first.
    changes: Vec<Entry>,
}

/// The record, as it is on the disk. Every change of it is there when the function returns.
pub(super) struct Record {
    path: PathBuf,
    contents: Contents,
    _lock: Lock,
}

impl Record {
    /// Creates the state folder on first use.
    pub fn open(place: &mut Place) -> Result<Self> {
        Self::open_with(place, true)?.context("the state folder disappeared")
    }

    /// `None` if no wizard ever worked with this state folder. Nothing is created.
    pub fn open_if_any(place: &mut Place) -> Result<Option<Self>> {
        Self::open_with(place, false)
    }

    fn open_with(place: &mut Place, create: bool) -> Result<Option<Self>> {
        let Some((folder, _)) = state::open_dir(&place.folders.state, create)? else {
            return Ok(None);
        };
        let path = folder.join(FILE);
        // What a wizard wrote counts also if somebody deleted the lock beside it.
        let wrote = |name| folder.join(name).symlink_metadata().is_ok();
        let create = create || wrote(FILE) || wrote(stopped::FILE);
        let Some(lock) = Lock::take(&folder, create)? else {
            return Ok(None);
        };
        remove_leftovers(place, &folder)?;
        let contents = state::peek(&folder, FILE).with_context(|| {
            format!(
                "nothing was changed, because the record of the setup can't be used. It holds the old values \
                 of what the setup changed. Repair {0}, or use the version of jack-pilot that wrote it. If \
                 neither is possible, move the file away: then the setup starts anew, but can't undo what \
                 it did before",
                path.display()
            )
        })?;
        Ok(Some(Self {
            path,
            contents: contents.unwrap_or_default(),
            _lock: lock,
        }))
    }

    pub fn entries(&self) -> &[Entry] {
        &self.contents.changes
    }

    pub fn remote_access(&self) -> Option<bool> {
        self.contents.remote_access
    }

    pub fn set_remote_access(&mut self, place: &mut Place, answer: Option<bool>) -> Result<()> {
        if self.contents.remote_access == answer {
            return Ok(());
        }
        self.contents.remote_access = answer;
        self.save(place)
    }

    /// Before the change is made.
    pub fn plan(&mut self, place: &mut Place, step: &str, change: Change) -> Result<()> {
        self.contents.changes.push(Entry {
            step: step.into(),
            progress: Progress::Planned,
            change,
        });
        self.save(place)
    }

    pub fn mark_made(&mut self, place: &mut Place, at: usize) -> Result<()> {
        self.contents.changes[at].progress = Progress::Made;
        self.save(place)
    }

    /// For a change that was undone, or never made.
    pub fn remove(&mut self, place: &mut Place, at: usize) -> Result<()> {
        self.contents.changes.remove(at);
        self.save(place)
    }

    /// A record that says nothing is deleted.
    fn save(&mut self, place: &mut Place) -> Result<()> {
        if self.contents.changes.is_empty() && self.contents.remote_access.is_none() {
            return place.remove_file(&self.path);
        }
        self.contents.version = state::VERSION;
        let bytes = state::encode(&self.contents)?;
        // Or the next run could not read it any more.
        ensure!(
            bytes.len() as u64 <= state::MOST_TO_LOOK_AT,
            "{} would get too large",
            self.path.display()
        );
        place.write_private(&self.path, &bytes)
    }
}

/// Removes what a wizard left half-written that was ended while it saved. The lock is held, so nobody is
/// writing now. The daemon must not do this for us: it doesn't know whether a wizard runs.
fn remove_leftovers(place: &mut Place, folder: &Path) -> Result<()> {
    let read = || format!("cannot list {}", folder.display());
    for entry in std::fs::read_dir(folder).with_context(read)? {
        let entry = entry.with_context(read)?;
        // As `write_private` names them.
        let ours = entry.file_name().to_str().is_some_and(|name| {
            let (stem, pid) = name.split_once(".tmp").unzip();
            let ours = stem.is_some_and(|stem| {
                let mut files = [FILE, stopped::FILE].into_iter();
                files.any(|file| file.strip_suffix(".json") == Some(stem))
            });
            ours && pid
                .is_some_and(|pid| !pid.is_empty() && pid.bytes().all(|b| b.is_ascii_digit()))
        });
        if ours && entry.file_type()?.is_file() {
            place.remove_file(&entry.path())?;
        }
    }
    Ok(())
}

/// Held while a wizard works. The system releases it when the process ends, however it ends.
struct Lock(File);

impl Lock {
    fn take(folder: &Path, create: bool) -> Result<Option<Self>> {
        let path = folder.join(LOCK);
        let Some(file) = state::open_lock(&path, create)? else {
            return Ok(None);
        };
        match file.try_lock() {
            Ok(()) => Ok(Some(Self(file))),
            Err(TryLockError::WouldBlock) => bail!(
                "another setup is already running for {}. Finish it there, or end it with Ctrl-C, and then \
                 run this again",
                folder.display()
            ),
            Err(TryLockError::Error(e)) => {
                Err(e).with_context(|| format!("cannot lock {}", path.display()))
            }
        }
    }
}

impl Drop for Lock {
    fn drop(&mut self) {
        // Closing the file is not enough: a child process that is just being started has a copy of it for a
        // moment, and that would keep the lock.
        let _ = self.0.unlock();
    }
}
