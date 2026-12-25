//! The Jack that an earlier daemon left behind.
//!
//! When the daemon dies, its Jacks still work through the prompts they have, for minutes if need be, and
//! nobody hears of it. A second Jack in the same session would get in the way of the first. So the session's
//! folder has a note that says which process its Jack is, from before Jack can get a prompt. Before the
//! next one starts, the old one is ended:
//! - **Number, start time and program are those in the note:** this is the old Jack. It gets SIGTERM, and
//!   SIGKILL if that does not help.
//! - **No process has the number, or one with another start time:** the old Jack is gone. Whoever has its
//!   number now is somebody else and is left alone.
//! - **Anything else:** it is not certain, so nothing is ended and no Jack starts.
//!
//! A crash between the start of a Jack and its note leaves one that nobody knows. It has no prompt and never
//! gets one, and its input is closed, so it ends by itself and adds nothing to the conversation.

use std::path::{Path, PathBuf};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::sleep;
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use jack_pilot_proto::identity::write_private;
use serde::{Deserialize, Serialize};

use super::children::{self, Family, Leftover};
use super::{folder, log};
use crate::state;

pub(super) const NOTE: &str = "jack.json";
/// How often to look whether the old Jack is gone.
const LOOK: Duration = Duration::from_millis(50);
/// How long a new process may take to become Jack.
const BECOME: Duration = Duration::from_secs(1);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Note {
    version: u32,
    pid: u32,
    /// As the kernel gives it, in seconds and microseconds.
    started: (u64, u64),
    program: String,
    /// Where it has its settings and its conversations.
    jack_config: PathBuf,
    /// Somebody has asked for its end.
    stopping: bool,
}

impl Note {
    /// `None` if there is none.
    fn load(dir: &Path) -> Result<Option<Self>> {
        let path = dir.join(NOTE);
        if let Err(e) = std::fs::symlink_metadata(&path) {
            if e.kind() == std::io::ErrorKind::NotFound {
                return Ok(None);
            }
        }
        let note = std::io::read_to_string(log::open_private(&path, false)?)?;
        let note = serde_json::from_str::<Self>(&note).ok();
        let note = note.filter(|note| note.version == state::VERSION);
        let note = note.with_context(|| format!("{} is damaged", path.display()))?;
        Ok(Some(note))
    }

    fn save(&self, dir: &Path) -> Result<()> {
        write_private(&dir.join(NOTE), &state::encode(self)?)?;
        Ok(log::open_folder(dir)?.sync_all()?)
    }

    /// Whether this Jack still runs. An error means that it is not certain.
    fn runs(&self) -> Result<bool> {
        let pid = self.pid;
        let found = children::find(pid);
        let found = found.with_context(|| format!("cannot look for process {pid}"))?;
        let Some(process) = found.filter(|p| p.started == self.started) else {
            return Ok(false);
        };
        ensure!(
            process.program == self.program,
            "process {pid} is as old as the last Jack of this session, but it is {:?} and not {:?}",
            process.program,
            self.program
        );
        Ok(true)
    }
}

/// Held while a note is changed, so that no change gets lost.
fn changing() -> MutexGuard<'static, ()> {
    static CHANGING: Mutex<()> = Mutex::new(());
    CHANGING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Notes which process the Jack of the session in `dir` is. Nobody may have waited for its end yet, or the
/// number could be another one's.
pub(super) fn write_down(dir: &Path, pid: u32) -> Result<()> {
    // A new process has the name of the one that started it until it runs its own program, and that can be
    // a moment after the start is reported.
    let own = children::find(std::process::id())?.map(|p| p.program);
    let deadline = Instant::now() + BECOME;
    let process = loop {
        let process = children::find(pid)?.context("Jack ended at once")?;
        if own.as_ref() != Some(&process.program) || Instant::now() >= deadline {
            break process;
        }
        sleep(Duration::from_millis(1));
    };
    let _changing = changing();
    let note = Note {
        version: state::VERSION,
        pid,
        started: process.started,
        program: process.program,
        jack_config: folder::own_jack_config().context("there is no home folder")?,
        stopping: false,
    };
    note.save(dir)
}

/// Notes the program again, if the same process is another one by now.
pub(super) fn renew(dir: &Path) -> Result<()> {
    let _changing = changing();
    let mut note = Note::load(dir)?.context("there is none")?;
    match children::find(note.pid)? {
        Some(process) if process.started == note.started && process.program != note.program => {
            note.program = process.program;
            note.save(dir)
        }
        _ => Ok(()),
    }
}

/// Notes that somebody has asked for the end of this Jack.
pub(super) fn stopping(dir: &Path) -> Result<()> {
    let _changing = changing();
    let mut note = Note::load(dir)?.context("there is none")?;
    note.stopping = true;
    note.save(dir)
}

pub(super) fn was_stopping(dir: &Path) -> bool {
    let note = Note::load(dir).ok().flatten();
    note.is_some_and(|note| note.stopping)
}

/// Where the last Jack of the session in `dir` had its settings.
pub(super) fn jack_config(dir: &Path) -> Result<PathBuf> {
    Ok(Note::load(dir)?.context("there is no note")?.jack_config)
}

/// Whether the Jack in the note is gone. `None` if there is no note. An error means that it is not certain.
pub(super) fn is_gone(dir: &Path) -> Result<Option<bool>> {
    let note = Note::load(dir)?;
    note.map(|note| Ok(!note.runs()?)).transpose()
}

/// The last Jack of a session, if it still runs.
pub(super) struct OldJack(Note);

/// `had_prompts` says whether the session ever had one. An error means that it is not certain whether its
/// last Jack still runs.
pub(super) fn old_jack(dir: &Path, had_prompts: bool) -> Result<Option<OldJack>> {
    let Some(note) = Note::load(dir)? else {
        ensure!(
            !had_prompts,
            "{} is missing, so nothing says which process the last Jack of this session was",
            dir.join(NOTE).display()
        );
        return Ok(None);
    };
    Ok(note.runs()?.then_some(OldJack(note)))
}

impl OldJack {
    /// Returns once it is gone, with the commands it started that still run. Like at the end of any
    /// session, nobody stops those. `patience` is for each of the two signals.
    pub fn end(self, patience: Duration) -> Result<Vec<Leftover>> {
        let Self(note) = self;
        let mut family = Family::new(note.pid);
        for signal in [libc::SIGTERM, libc::SIGKILL] {
            family.look();
            // Right before the signal, because nothing keeps the number from being given to another one.
            if note.runs()? {
                // SAFETY: only sends a signal.
                unsafe { libc::kill(-(note.pid as i32), signal) };
            }
            let deadline = Instant::now() + patience;
            loop {
                family.look();
                if !note.runs()? {
                    return Ok(family.left());
                }
                if Instant::now() >= deadline {
                    break;
                }
                sleep(LOOK);
            }
        }
        bail!(
            "process {}, the last Jack of this session, does not end",
            note.pid
        )
    }
}
