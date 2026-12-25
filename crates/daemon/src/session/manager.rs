//! Starts sessions and knows them all.
//!
//! What acts on a session takes a [`Recorded`], so that it is in the audit log first. The caller writes
//! that entry.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use tokio::sync::watch;
use uuid::Uuid;

use super::process::{Process, REPLACED};
use super::{folder, End, Error, ErrorKind, Page, State, Times};
use crate::audit::Recorded;
use crate::awake::Awake;
use crate::devices::now;
use crate::jack::launch;

#[derive(Clone, Debug)]
pub struct Settings {
    /// The `jack` program.
    pub jack: PathBuf,
    /// The `jack-pilot` program, which Jack calls to check file changes.
    pub guard: PathBuf,
    pub state_dir: PathBuf,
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

/// A cheap handle to all sessions of this daemon, the ended ones included.
#[derive(Clone)]
pub struct Manager(Arc<Shared>);

struct Shared {
    settings: Settings,
    sessions: Mutex<HashMap<Uuid, Arc<Session>>>,
    awake: Awake,
}

impl Manager {
    pub fn new(settings: Settings) -> Self {
        Self(Arc::new(Shared {
            settings,
            sessions: Mutex::default(),
            awake: Awake::default(),
        }))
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
            state_dir: &settings.state_dir,
            folder: &folder.path,
            name: &name,
            session: launch::Session::New(id),
        };
        let launch =
            launch::prepare(&request, std::env::vars_os()).map_err(|e| failed(format!("{e:#}")))?;
        // Held during the start, so that a cloned `NewSession` cannot start the same session twice.
        let mut sessions = self.sessions();
        if sessions.contains_key(&id) {
            return Err(failed(format!("session {id} exists already")));
        }
        // The launch has only the path, and checking Jack took a while.
        let process = Process::spawn(launch.command(), folder.identity, settings.times);
        let process = process.map_err(|e| match e.raw_os_error() {
            Some(REPLACED) => {
                let detail = format!("{} was replaced", folder.path.display());
                Error::new(ErrorKind::FolderReplaced, detail)
            }
            _ => failed(format!("{}: {e}", launch.program.display())),
        })?;
        tokio::spawn(self.0.awake.clone().follow(process.in_turn()));
        let session = Arc::new(Session {
            id,
            name,
            folder: folder.path,
            started_at: now(),
            jack_version: launch.version,
            warnings: launch.warnings,
            process,
        });
        sessions.insert(id, session.clone());
        Ok(session)
    }

    pub fn get(&self, id: Uuid) -> Result<Arc<Session>, Error> {
        let session = self.sessions().get(&id).cloned();
        session.ok_or_else(|| Error::new(ErrorKind::NoSuchSession, id.to_string()))
    }

    /// The oldest first.
    pub fn list(&self) -> Vec<Arc<Session>> {
        let mut all: Vec<_> = self.sessions().values().cloned().collect();
        all.sort_by_key(|session| (session.started_at, session.id));
        all
    }

    fn sessions(&self) -> MutexGuard<'_, HashMap<Uuid, Arc<Session>>> {
        let lock = self.0.sessions.lock();
        lock.unwrap_or_else(PoisonError::into_inner)
    }
}

/// A session and its Jack. Dropping it stops nothing.
///
/// What Jack writes is kept in memory only, up to a limit, and also after the session's end. It is gone
/// when the daemon ends.
pub struct Session {
    id: Uuid,
    name: String,
    folder: PathBuf,
    started_at: u64,
    jack_version: String,
    warnings: Vec<String>,
    process: Process,
}

impl Session {
    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// The real path.
    pub fn folder(&self) -> &Path {
        &self.folder
    }

    /// Milliseconds since the Unix epoch.
    pub fn started_at(&self) -> u64 {
        self.started_at
    }

    pub fn jack_version(&self) -> &str {
        &self.jack_version
    }

    /// For the log on this Mac only: these lines name the user's MCP servers.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// Jack's process number. After the end it can belong to any other process.
    pub fn pid(&self) -> u32 {
        self.process.pid()
    }

    pub fn state(&self) -> State {
        self.process.state()
    }

    /// Gives Jack a prompt, without waiting for anything. During a turn Jack keeps it, and runs it as a
    /// turn of its own afterwards.
    ///
    /// Success means that the prompt is on its way. If Jack ends before it answers, [`End::in_turn`]
    /// says so.
    pub fn prompt(&self, _: Recorded, text: &str) -> Result<(), Error> {
        self.process.prompt(text)
    }

    /// Closes Jack's input and waits for its end. A turn that takes longer than [`Times::close`] is cut
    /// off by a signal. The end comes even if the caller stops waiting. A second call waits for the same
    /// end; after it, there is nothing to stop.
    pub async fn stop(&self, _: Recorded) -> Result<Arc<End>, Error> {
        if self.state() == State::Stopped {
            return Err(Error::new(ErrorKind::NotRunning, "already ended"));
        }
        self.process.stop();
        self.ended().await
    }

    /// Waits until Jack has ended, for whatever reason.
    pub async fn ended(&self) -> Result<Arc<End>, Error> {
        let mut end = self.process.end();
        let end = end.wait_for(Option::is_some).await;
        let end = end.ok().and_then(|end| end.clone());
        end.ok_or_else(|| Error::new(ErrorKind::NotRunning, "the end was not seen"))
    }

    /// Whether a turn runs: true from a prompt until Jack's `result` for the last prompt it was given.
    /// Work that a turn left in the background does not count.
    pub fn in_turn(&self) -> watch::Receiver<bool> {
        self.process.in_turn()
    }

    /// The lines from the position `from` on, where 0 is the very first one.
    pub fn log(&self, from: u64) -> Page {
        self.process.log(from)
    }

    /// Changes with each new line, to [`Page::next`].
    pub fn logged(&self) -> watch::Receiver<u64> {
        self.process.logged()
    }

    /// The last 64 KiB of what Jack wrote to standard error. It can hold private data, so it is for the
    /// log on this Mac only.
    pub fn stderr(&self) -> String {
        self.process.stderr()
    }
}
