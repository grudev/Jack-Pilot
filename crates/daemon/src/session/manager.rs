//! Starts sessions and knows them all, also those from before the daemon was started.
//!
//! What acts on a session takes a [`Recorded`], so that it is in the audit log first. The caller writes
//! that entry.
//!
//! **A prompt never runs twice.** It goes to the session's log together with its id, then to the audit
//! log, then to Jack, and only then the client gets its answer. A crash can come between any two steps:
//! - before the first, nothing has happened, and the client's next try is a new prompt;
//! - after it, the id is known, and the prompt does not go to Jack again. Whether Jack ever got it is not
//!   certain then. So the log says `pilot_turn_lost` after it when the daemon is back.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use anyhow::Context;
use jack_pilot_proto::identity::{create_private_dir, write_private};
use jack_pilot_proto::wire::PilotMessage;
use serde::{Deserialize, Serialize};
use tokio::sync::watch;
use uuid::Uuid;

use super::log::{self, note, Entry, History, Known, Writer};
use super::process::{Process, REPLACED};
use super::{folder, End, Error, ErrorKind, Follower, Position, State, Times};
use crate::audit::{Audit, Recorded};
use crate::awake::Awake;
use crate::devices::{now, Devices};
use crate::jack::launch;
use crate::state;

/// Below the state folder, with one folder for each session.
const FOLDER: &str = "sessions";
const ABOUT: &str = "session.json";
/// Of a prompt's id, in bytes. A client chooses it, and the daemon keeps many of them.
const MAX_PROMPT_ID: usize = 128;

#[derive(Clone, Debug)]
pub struct Settings {
    /// The `jack` program.
    pub jack: PathBuf,
    /// The `jack-pilot` program, which Jack calls to check file changes.
    pub guard: PathBuf,
    pub times: Times,
}

/// A session that does not run yet. It has its id already, because the audit log needs that first.
#[derive(Clone, Debug)]
pub struct NewSession {
    id: Uuid,
    name: String,
    folder: PathBuf,
}

impl NewSession {
    pub fn new(name: impl Into<String>, folder: impl Into<PathBuf>) -> Self {
        Self {
            id: Uuid::new_v4(),
            name: name.into(),
            folder: folder.into(),
        }
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

/// What somebody wants Jack to do.
#[derive(Clone, Debug)]
pub struct Prompt {
    /// Chosen by the client. A prompt with an id that the session knows does not run again, whatever its
    /// text.
    pub id: String,
    pub text: String,
    /// The name of the device it came from.
    pub author: Option<String>,
}

/// `session.json`: what is needed to show a session, and to start its Jack again.
#[derive(Clone, Debug, Serialize, Deserialize)]
struct About {
    version: u32,
    name: String,
    folder: PathBuf,
    started_at: u64,
    jack_version: String,
}

/// A cheap handle to all sessions of this daemon, the ended ones included.
#[derive(Clone)]
pub struct Manager(Arc<Shared>);

struct Shared {
    settings: Settings,
    state_dir: PathBuf,
    audit: Audit,
    devices: Devices,
    sessions: Mutex<HashMap<Uuid, Arc<Session>>>,
    awake: Awake,
}

impl Manager {
    /// Finds the sessions in the state folder. Their messages are read only when somebody asks for them.
    pub fn open(settings: Settings, state: &state::State) -> anyhow::Result<Self> {
        let folder = state.dir().join(FOLDER);
        // Never through a symlink, also not to set the mode.
        if std::fs::symlink_metadata(&folder).is_err() {
            create_private_dir(&folder)?;
        }
        log::open_folder(&folder)?;
        let mut sessions = HashMap::new();
        let failed = || format!("cannot list {}", folder.display());
        for entry in std::fs::read_dir(&folder).with_context(failed)? {
            let dir = entry.with_context(failed)?.path();
            let name = dir.file_name().and_then(|n| n.to_str());
            let Some(id) = name.and_then(session_id) else {
                continue;
            };
            // One that is damaged must not keep the others away.
            match About::load(&dir) {
                Ok(about) => {
                    let session = Session::new(id, about, Vec::new(), dir, state.audit(), None);
                    sessions.insert(id, Arc::new(session));
                }
                Err(e) => note(&format!("a session is left out: {e:#}")),
            }
        }
        Ok(Self(Arc::new(Shared {
            settings,
            state_dir: state.dir().into(),
            audit: state.audit(),
            devices: state.devices(),
            sessions: Mutex::new(sessions),
            awake: Awake::default(),
        })))
    }

    pub(super) fn audit(&self) -> &Audit {
        &self.0.audit
    }

    pub(super) fn devices(&self) -> &Devices {
        &self.0.devices
    }

    /// `projects` are the folders from the config. Once begun, the start goes on even if the caller
    /// stops waiting for it.
    pub async fn start(
        &self,
        _: Recorded,
        new: NewSession,
        projects: &[PathBuf],
    ) -> Result<Arc<Session>, Error> {
        let (this, projects) = (self.clone(), projects.to_vec());
        let started = tokio::task::spawn_blocking(move || this.start_now(new, &projects)).await;
        started.unwrap_or_else(|e| Err(Error::new(ErrorKind::CannotStart, e.to_string())))
    }

    /// Reads files, and waits for git and Jack.
    fn start_now(&self, new: NewSession, projects: &[PathBuf]) -> Result<Arc<Session>, Error> {
        let NewSession { id, name, folder } = new;
        let failed = |detail: String| Error::new(ErrorKind::CannotStart, detail);
        let home = std::env::home_dir().ok_or_else(|| failed("there is no home folder".into()))?;
        let config = folder::jack_config(&home);
        let folder = folder::check(&folder, projects, &home, &config)?;

        let settings = &self.0.settings;
        let request = launch::Request {
            jack: &settings.jack,
            guard: &settings.guard,
            state_dir: &self.0.state_dir,
            folder: &folder.path,
            name: &name,
            session: launch::Session::New(id),
        };
        let launch =
            launch::prepare(&request, std::env::vars_os()).map_err(|e| failed(format!("{e:#}")))?;
        let about = About {
            version: state::VERSION,
            name,
            folder: folder.path.clone(),
            started_at: now(),
            jack_version: launch.version.clone(),
        };
        // This fails if the folder exists, so a cloned `NewSession` cannot start the same session twice.
        let dir = self.0.state_dir.join(FOLDER).join(id.to_string());
        let mut log =
            Writer::create(&dir, self.0.audit.clone()).map_err(|e| failed(format!("{e:#}")))?;
        let started = Entry::pilot(&PilotMessage::SessionStarted { resumed: false });
        let ready = about.save(&dir).and_then(|()| log.commit([&started]));
        // The launch has only the path, and checking Jack took a while.
        let process = ready
            .map_err(|e| failed(format!("{e:#}")))
            .and_then(|()| {
                let spawned =
                    Process::spawn(launch.command(), folder.identity, settings.times, log);
                spawned.map_err(|e| match e.raw_os_error() {
                    Some(REPLACED) => {
                        let detail = format!("{} was replaced", folder.path.display());
                        Error::new(ErrorKind::FolderReplaced, detail)
                    }
                    _ => failed(format!("{}: {e}", launch.program.display())),
                })
            })
            .inspect_err(|_| {
                // Only this call has used it, and there is no session.
                let _ = std::fs::remove_dir_all(&dir);
            })?;
        tokio::spawn(self.0.awake.clone().follow(process.history().in_turn()));
        let session = Session::new(
            id,
            about,
            launch.warnings,
            dir,
            self.0.audit.clone(),
            Some(process),
        );
        let session = Arc::new(session);
        self.sessions().insert(id, session.clone());
        Ok(session)
    }

    pub fn get(&self, id: Uuid) -> Result<Arc<Session>, Error> {
        let session = self.sessions().get(&id).cloned();
        session.ok_or_else(|| Error::new(ErrorKind::NoSuchSession, id.to_string()))
    }

    /// The oldest first.
    pub fn list(&self) -> Vec<Arc<Session>> {
        let mut all: Vec<_> = self.sessions().values().cloned().collect();
        all.sort_by_key(|session| (session.about.started_at, session.id));
        all
    }

    fn sessions(&self) -> MutexGuard<'_, HashMap<Uuid, Arc<Session>>> {
        let lock = self.0.sessions.lock();
        lock.unwrap_or_else(PoisonError::into_inner)
    }
}

impl About {
    fn save(&self, dir: &Path) -> anyhow::Result<()> {
        write_private(&dir.join(ABOUT), &state::encode(self)?)?;
        Ok(log::open_folder(dir)?.sync_all()?)
    }

    fn load(dir: &Path) -> anyhow::Result<Self> {
        log::open_folder(dir)?;
        let path = dir.join(ABOUT);
        let about = std::io::read_to_string(log::open_private(&path, false)?)?;
        // serde_json's own message could quote the file.
        let about = serde_json::from_str::<Self>(&about).ok();
        let about = about.filter(|about| about.version == state::VERSION);
        about.with_context(|| format!("{} is damaged", path.display()))
    }
}

/// Only the one way in which this daemon writes an id.
pub(super) fn session_id(text: &str) -> Option<Uuid> {
    let id = Uuid::parse_str(text).ok()?;
    (id.to_string() == text).then_some(id)
}

/// A session and its Jack. Dropping it stops nothing.
pub struct Session {
    id: Uuid,
    about: About,
    warnings: Vec<String>,
    dir: PathBuf,
    audit: Audit,
    /// `None` if the session is from before the daemon was started.
    process: Option<Process>,
    /// Of a session without a process, once somebody has asked for it.
    history: Mutex<Option<Arc<History>>>,
    /// One prompt after the other, so that Jack gets them in the order of the log, and so that a second
    /// one with the same id finds out what became of the first.
    prompting: tokio::sync::Mutex<()>,
}

impl Session {
    fn new(
        id: Uuid,
        about: About,
        warnings: Vec<String>,
        dir: PathBuf,
        audit: Audit,
        process: Option<Process>,
    ) -> Self {
        Self {
            id,
            about,
            warnings,
            dir,
            audit,
            process,
            history: Mutex::default(),
            prompting: tokio::sync::Mutex::default(),
        }
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.about.name
    }

    /// The real path.
    pub fn folder(&self) -> &Path {
        &self.about.folder
    }

    /// Milliseconds since the Unix epoch.
    pub fn started_at(&self) -> u64 {
        self.about.started_at
    }

    pub fn jack_version(&self) -> &str {
        &self.about.jack_version
    }

    /// For the log on this Mac only: these lines name the user's MCP servers.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The number of the last Jack that this daemon started here. After the end it can belong to any
    /// other process.
    pub fn pid(&self) -> Option<u32> {
        self.process.as_ref().map(Process::pid)
    }

    pub fn state(&self) -> State {
        self.process.as_ref().map_or(State::Stopped, Process::state)
    }

    /// Reads files if the session is from before the daemon was started.
    fn history(&self) -> Result<Arc<History>, Error> {
        if let Some(process) = &self.process {
            return Ok(process.history().clone());
        }
        let mut history = self.history.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(history) = &*history {
            return Ok(history.clone());
        }
        let log = Writer::open(&self.dir, self.audit.clone());
        let log = log.map_err(|e| Error::new(ErrorKind::Unreadable, format!("{e:#}")))?;
        Ok(history.insert(log.history()).clone())
    }

    /// The messages after the number `from`, or all with 0: what is there and what comes. Both this and
    /// reading them waits for the disk.
    pub fn follow(&self, from: u64) -> Result<(Position, Follower), Error> {
        Ok(self.history()?.follow(from))
    }

    /// Gives Jack a prompt, or does nothing if it already got one with this id. During a turn Jack keeps
    /// it, and runs it as a turn of its own afterwards. `record` writes the entry in the audit log.
    ///
    /// Success means that the prompt is on its way, now or since earlier. If Jack ends before it answers,
    /// [`End::in_turn`] says so. After an error the same prompt can be sent again. Once begun, this goes
    /// on even if the caller stops waiting.
    pub async fn prompt<F>(self: &Arc<Self>, prompt: Prompt, record: F) -> Result<(), Error>
    where
        F: FnOnce() -> anyhow::Result<Recorded> + Send + 'static,
    {
        let this = self.clone();
        let done = tokio::spawn(async move { this.prompt_now(prompt, record).await }).await;
        done.unwrap_or_else(|e| Err(Error::new(ErrorKind::NotRecorded, e.to_string())))
    }

    async fn prompt_now<F>(self: Arc<Self>, prompt: Prompt, record: F) -> Result<(), Error>
    where
        F: FnOnce() -> anyhow::Result<Recorded> + Send + 'static,
    {
        let Prompt { id, text, .. } = &prompt;
        if id.is_empty() || id.len() > MAX_PROMPT_ID || id.contains(char::is_control) {
            return Err(Error::new(ErrorKind::BadPromptId, "not usable as an id"));
        }
        let _prompting = self.prompting.lock().await;
        let this = self.clone();
        let history = blocking(move || this.history()).await?;
        let known = history.known(id);
        if known == Some(Known::Sent) {
            return Ok(());
        }
        if text.trim().is_empty() {
            return Err(Error::new(ErrorKind::EmptyPrompt, "no text"));
        }
        let ended = || Error::new(ErrorKind::NotRunning, "Jack does not run");
        let process = self.process.as_ref().ok_or_else(ended)?;
        let slot = process.reserve()?;
        match known {
            // It is in the log, and only the audit entry failed.
            Some(unsent) if unsent.is_unsent(text) => {}
            Some(_) => {
                let detail = "an unsent prompt with another text has it";
                return Err(Error::new(ErrorKind::BadPromptId, detail));
            }
            None => process.recorder().prompt(&prompt).await?,
        }
        let recorded = blocking(move || {
            record().map_err(|e| Error::new(ErrorKind::NotRecorded, format!("{e:#}")))
        });
        let _: Recorded = recorded.await?;
        history.hand_over(id, || slot.send(text))
    }

    /// Closes Jack's input and waits for its end. A turn that takes longer than [`Times::close`] is cut
    /// off by a signal. The end comes even if the caller stops waiting. A second call waits for the same
    /// end; after it, there is nothing to stop.
    pub async fn stop(&self, _: Recorded) -> Result<Arc<End>, Error> {
        if self.state() == State::Stopped {
            return Err(Error::new(ErrorKind::NotRunning, "already ended"));
        }
        if let Some(process) = &self.process {
            process.stop();
        }
        self.ended().await
    }

    /// Waits until Jack has ended, for whatever reason.
    pub async fn ended(&self) -> Result<Arc<End>, Error> {
        let unseen = || Error::new(ErrorKind::NotRunning, "the end was not seen");
        let mut end = self.process.as_ref().ok_or_else(unseen)?.end();
        let end = end.wait_for(Option::is_some).await;
        end.ok().and_then(|end| end.clone()).ok_or_else(unseen)
    }

    /// Whether a turn runs: true from a prompt until Jack's `result` for the last prompt it was given.
    /// Work that a turn left in the background does not count.
    pub fn in_turn(&self) -> watch::Receiver<bool> {
        match &self.process {
            Some(process) => process.history().in_turn(),
            None => watch::Sender::new(false).subscribe(),
        }
    }

    /// The last 64 KiB of what Jack wrote to standard error. It can hold private data, so it is for the
    /// log on this Mac only.
    pub fn stderr(&self) -> String {
        let process = self.process.as_ref();
        process.map(Process::stderr).unwrap_or_default()
    }
}

/// For what waits for the disk.
pub(super) async fn blocking<T: Send + 'static>(
    what: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    let done = tokio::task::spawn_blocking(what).await;
    done.unwrap_or_else(|e| Err(Error::new(ErrorKind::NotRecorded, e.to_string())))
}
