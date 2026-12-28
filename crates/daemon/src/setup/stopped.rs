//! A daemon that the setup has stopped for a moment, and what becomes of it if the setup is ended before it has
//! started it again.
//!
//! A note lies beside the record from before the stop until the start. The next run starts the daemon again, in
//! the step of the daemon or at its end, or says how the person can. An undo does so only if it leaves an agent:
//! usually the agent is the setup's own, and then the undo removes it and starts nothing. The note is no part of
//! the record: that one is deleted when it says nothing, and who changes `config.json` doesn't have it.
//!
//! The note can be old. A login starts the daemon too, and somebody can turn it off on purpose after that. So the
//! note says in which run of the system the daemon was stopped, and what it had left on the disk then: each start
//! makes a new socket and writes to the log. If any of that is different now, the daemon ran again. Then nothing
//! is started, and neither if nobody can tell.

use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};

use super::place::{shown, state_option};
use super::{service, tell, LastLook, Place};
use crate::service::launchd::{process_behind, Agent, Status, LOG};
use crate::state;

/// Beside the record. Nothing in it is a secret.
pub(super) const FILE: &str = "setup-stopped.json";

/// For a program that only answers a question.
const LIMIT: Duration = Duration::from_secs(5);
/// So many looks, with [`PAUSE`] between them, for a daemon that was told to end.
const LOOKS_FOR_END: usize = 40;
const PAUSE: Duration = Duration::from_millis(250);

/// How it is called among the things that are left.
const DAEMON: &str = "the daemon, which is off";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Note {
    version: u32,
    /// Another one after each start of the Mac. `None` if the Mac doesn't say it.
    boot: Option<String>,
    /// Whether the daemon had ended. Before that, nobody can tell later who ended it.
    ended: bool,
    /// The state folder of an agent whose plist names none.
    unnamed: Option<PathBuf>,
    traces: Vec<Trace>,
}

/// What a daemon leaves in its state folder.
#[derive(PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Trace {
    state: PathBuf,
    /// Stays only if the daemon was killed.
    socket: Option<Seen>,
    log: Option<Seen>,
}

#[derive(PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Seen {
    inode: u64,
    bytes: u64,
    changed: (i64, i64),
}

impl Trace {
    fn of(state: &Path) -> Result<Self> {
        let seen = |name: &str| {
            let path = state.join(name);
            match path.symlink_metadata() {
                Ok(meta) => Ok(Some(Seen {
                    inode: meta.ino(),
                    bytes: meta.len(),
                    changed: (meta.mtime(), meta.mtime_nsec()),
                })),
                Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
                Err(e) => Err(e).with_context(|| format!("cannot look at {}", path.display())),
            }
        };
        Ok(Self {
            state: state.into(),
            socket: seen("admin.sock")?,
            log: seen(LOG)?,
        })
    }
}

/// From before the stop of a daemon until it was told to start again.
pub(super) struct Stopped(Option<Note>);

impl Stopped {
    /// For the installed agent, if launchd has it. After an error nothing may be stopped.
    pub fn if_loaded(place: &mut Place) -> Result<Self> {
        let named = service::named(place);
        let status = named.status();
        if matches!(status, Ok(Status::NotLoaded | Status::NotInstalled)) {
            return Ok(Self(None));
        }
        let ours = || {
            let behind = process_behind(&place.folders.state);
            matches!(status, Ok(Status::Running { pid }) if behind == Some(pid))
        };
        let state = state_of(&named).or_else(|| ours().then(|| place.folders.state.clone()));
        Self::note(place, state.as_deref())
    }

    /// For the agent whose daemon works with `state`, before it is stopped. After an error nothing may be stopped.
    pub fn note(place: &mut Place, state: Option<&Path>) -> Result<Self> {
        let named = state_of(&service::named(place));
        let mut folders = vec![place.folders.state.clone()];
        folders.extend(state.map(Into::into));
        let note = Note {
            version: state::VERSION,
            boot: boot(place),
            ended: false,
            unnamed: state.filter(|_| named.is_none()).map(Into::into),
            traces: traces(folders),
        };
        save(place, &note)?;
        Ok(Self(Some(note)))
    }

    /// Whenever the daemon has ended, or the plist has changed since. If this can't be written, a later run says
    /// that it can't tell who turned the daemon off. That is no reason to leave it off now.
    pub fn has_ended(&mut self, place: &mut Place) {
        let Some(note) = &mut self.0 else { return };
        let mut folders: Vec<_> = note.traces.drain(..).map(|trace| trace.state).collect();
        folders.extend(state_of(&service::named(place)));
        note.traces = traces(folders);
        note.ended = true;
        let _ = save(place, note);
    }

    /// After the start, also if it failed: then the person is told. A note that can't be removed does no harm,
    /// because the daemon has a new socket.
    pub fn over(self, place: &mut Place) {
        // Without a note of our own, there can be one of an earlier run, and that one still counts if the daemon
        // is off.
        let status = || service::named(place).status();
        if self.0.is_some() || !matches!(status(), Ok(Status::NotLoaded) | Err(_)) {
            let _ = forget(place);
        }
    }
}

/// Whether the daemon ran again since the note was written.
enum Since {
    No,
    /// And how that shows.
    Yes(&'static str),
    /// And why.
    Unknown(String),
}

/// At the end of each run and undo: starts a daemon that an earlier one left off, or says how, if its agent is
/// still installed. An undo says it too if the daemon is off without a note.
pub(super) fn last_look(place: &mut Place, undoing: bool) -> Result<LastLook> {
    let agent = service::named(place);
    let note = match state::peek::<Note>(&place.folders.state, FILE) {
        Ok(None) if undoing => return without_a_note(place),
        Ok(None) => return Ok(LastLook::default()),
        Ok(Some(note)) => Ok(note),
        Err(e) => Err(e),
    };
    let left = || LastLook {
        told: true,
        left: vec![DAEMON.into()],
    };
    let unnamed = note.as_ref().ok().and_then(|note| note.unnamed.clone());
    let state = state_of(&agent).or(unnamed);
    let status = match status(place, &agent, note.as_ref().ok(), state.as_deref()) {
        Ok(status) => status,
        Err(e) => {
            tell(
                place,
                &format!(
                    "\nAn earlier run of the setup was stopped while it had the daemon off, and whether it runs now \
                     can't be told: {e:#}. `jack-pilot doctor` says more."
                ),
            )?;
            return Ok(LastLook {
                told: true,
                left: vec!["the daemon, which may be off".into()],
            });
        }
    };
    let by_hand = || {
        state
            .as_deref()
            .is_some_and(|s| process_behind(s).is_some())
    };
    if status != Status::NotLoaded || by_hand() {
        forget(place)?;
        return Ok(LastLook::default());
    }

    let since = match &note {
        Ok(note) => since(place, note, &agent, state.as_deref()),
        Err(e) => Since::Unknown(format!("the note about it can't be used: {e:#}")),
    };
    match since {
        Since::No => {
            tell(
                place,
                "\nAn earlier run of the setup was stopped while it had the daemon off.",
            )?;
            if let Err(e) = place.start_agent(&agent) {
                tell(place, &format!("It could not be started again: {e:#}."))?;
                tell_how(place, &agent)?;
                return Ok(left());
            }
            let _ = forget(place);
            tell(place, "The daemon was started again.")?;
            Ok(LastLook {
                told: true,
                left: Vec::new(),
            })
        }
        Since::Yes(how) => {
            tell(
                place,
                &format!(
                    "\nThe daemon is off. An earlier run of the setup stopped it, but {how} after that. So \
                     somebody can have turned it off on purpose, and the setup does not start it."
                ),
            )?;
            tell_how(place, &agent)?;
            forget(place)?;
            Ok(LastLook {
                told: true,
                left: Vec::new(),
            })
        }
        Since::Unknown(why) => {
            tell(
                place,
                &format!(
                    "\nThe daemon is off. An earlier run of the setup may have left it like this, but that is not \
                     sure: {why}. So somebody can have turned it off on purpose, and the setup does not start it."
                ),
            )?;
            tell_how(place, &agent)?;
            Ok(left())
        }
    }
}

/// An earlier version of the setup wrote no note, so it can be the reason all the same.
fn without_a_note(place: &mut Place) -> Result<LastLook> {
    match place.agent() {
        Ok(Some((agent, Status::NotLoaded))) if process_behind(&place.folders.state).is_none() => {
            tell(
                place,
                "\nThe daemon is off, and the setup does not know why. Somebody can have turned it off on purpose, \
                 so the setup does not start it.",
            )?;
            tell_how(place, &agent)?;
        }
        Ok(_) => {}
        Err(e) => tell(
            place,
            &format!("\nWhether the daemon is off can't be told: {e:#}."),
        )?,
    }
    Ok(LastLook::default())
}

fn tell_how(place: &mut Place, agent: &Agent) -> Result<()> {
    match agent.command_to_start() {
        Ok(command) => {
            tell(place, "To start it, log in again or run this:")?;
            place.say(&format!("  {}", shown(&command)))
        }
        Err(_) => {
            let options = state_option(&place.folders);
            tell(
                place,
                &format!(
                    "To start it, log in again, or start one by hand with `jack-pilot run{options}`."
                ),
            )
        }
    }
}

/// What launchd says. A daemon that the setup told to end can still need a moment for it.
fn status(
    place: &mut Place,
    agent: &Agent,
    note: Option<&Note>,
    state: Option<&Path>,
) -> Result<Status> {
    let mut looks = 0;
    loop {
        let status = agent.status()?;
        let answers = || {
            let behind = state.and_then(process_behind);
            matches!(status, Status::Running { pid } if behind == Some(pid))
        };
        let may_end = note.is_some_and(|note| !note.ended)
            && !matches!(status, Status::NotLoaded | Status::NotInstalled)
            && !answers();
        if !may_end || looks == LOOKS_FOR_END {
            return Ok(status);
        }
        looks += 1;
        place.wait(PAUSE);
    }
}

fn since(place: &mut Place, note: &Note, agent: &Agent, state: Option<&Path>) -> Since {
    if !note.ended {
        return Since::Unknown("it was stopped before the daemon had ended".into());
    }
    match (&note.boot, boot(place)) {
        (Some(then), Some(now)) if *then == now => {}
        (Some(_), Some(_)) => return Since::Yes("this Mac was started again"),
        _ => return Since::Unknown("this Mac does not say whether it was started again".into()),
    }
    let then = state.and_then(|state| note.traces.iter().find(|trace| trace.state == state));
    let Some(then) = then else {
        return Since::Unknown("the state folder of this daemon is not known".into());
    };
    let now = match Trace::of(&then.state) {
        Ok(now) => now,
        Err(e) => return Since::Unknown(format!("{e:#}")),
    };
    if now != *then {
        return Since::Yes("the daemon ran again");
    }
    // One that ran and ended well has taken its socket away. Then only the log tells of it.
    let tells = now.socket.is_some()
        || now.log.is_some() && agent.logs_in(&now.state).is_ok_and(|logs| logs);
    if tells {
        Since::No
    } else {
        Since::Unknown("this daemon has no log that shows whether it ran again".into())
    }
}

/// The state folder that the plist names.
fn state_of(named: &Agent) -> Option<PathBuf> {
    let (launchctl, plutil) = (named.launchctl.clone(), named.plutil.clone());
    let installed = Agent::installed(&named.label, named.folder.clone(), launchctl, plutil).ok()?;
    Some(installed.state).filter(|state| !state.as_os_str().is_empty())
}

/// One that can't be looked at is left out, and then nobody can tell later.
fn traces(mut folders: Vec<PathBuf>) -> Vec<Trace> {
    folders.sort();
    folders.dedup();
    let traces = folders.iter().map(|folder| Trace::of(folder));
    traces.filter_map(Result::ok).collect()
}

fn boot(place: &mut Place) -> Option<String> {
    let mut command = Command::new(&place.programs.sysctl);
    command.args(["-n", "kern.bootsessionuuid"]);
    let out = place.run(command, LIMIT).ok()?;
    let said = String::from_utf8(out.stdout).ok()?;
    let said = said.trim();
    (out.status.success() && !said.is_empty()).then(|| said.into())
}

fn save(place: &mut Place, note: &Note) -> Result<()> {
    let bytes = state::encode(note)?;
    place.write_private(&place.folders.state.join(FILE), &bytes)
}

fn forget(place: &mut Place) -> Result<()> {
    place.remove_file(&place.folders.state.join(FILE))
}
