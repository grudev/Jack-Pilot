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
//!
//! That is also true when the session is resumed: the next Jack knows the conversation, if there is one
//! already, and gets only new prompts.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError, Weak};

use anyhow::Context;
use futures_util::{stream, StreamExt};
use jack_pilot_proto::identity::{create_private_dir, write_private};
use jack_pilot_proto::Fingerprint;
use serde::{Deserialize, Serialize};
use tokio::sync::{watch, OwnedMutexGuard};
use uuid::Uuid;

use super::approvals::{By, Reply};
use super::interrupt::{self, Asking, Outcome};
use super::log::{self, note, History, Known, Writer};
use super::process::{Failed, Process, Start, REPLACED};
use super::project::{self, Project};
use super::{
    conversation, folder, name, old_logs, recover, End, Error, ErrorKind, Follower, Position,
    State, Times,
};
use crate::admin::printable;
use crate::audit::{self, Action, Audit, Recorded, Who};
use crate::awake::Awake;
use crate::devices::{now, Device, Devices};
use crate::events::{Events, Teller};
use crate::jack::bridge::Author;
use crate::jack::launch::{self, Launch};
use crate::jack::version::{NEWEST_TESTED, OLDEST_TESTED};
use crate::model::ForJack;
use crate::state;

/// Below the state folder, with one folder for each session.
const FOLDER: &str = "sessions";
pub(super) const ABOUT: &str = "session.json";
/// Of a prompt's id, in bytes. A client chooses it, and the daemon keeps many of them.
const MAX_PROMPT_ID: usize = 128;
/// Each is a Jack with its own MCP servers, which together easily take some hundred MB, and this is as much
/// as a Mac can bear. It is also half of the connections that one device may have. So a phone can follow
/// all of them and still connect again before the daemon has noticed that the old connections are lost.
pub(super) const MAX_OPEN: usize = 16;
/// Why a turn goes on, for the person who wants to stop it.
const NO_LINE: &str =
    "this Jack cannot be interrupted; stop the session, or wait for the end of the turn. \
     A command that still runs may go on after that";
const LINE_ENDED: &str = "Jack cannot be interrupted any more until the session is resumed";
/// How many sessions come back at a time when the daemon starts. Each runs Jack a few times to check it.
const RECOVER_AT_ONCE: usize = 4;

#[derive(Clone, Debug)]
pub struct Settings {
    /// The `jack` program.
    pub jack: PathBuf,
    /// The `jack-pilot` program, which Jack calls to check file changes.
    pub guard: PathBuf,
    pub times: Times,
}

/// A session that does not run yet. It has its id already, because the audit log needs that first. Until it
/// is started or dropped, nobody else gets its name or its place among the open sessions.
pub struct NewSession {
    id: Uuid,
    name: String,
    folder: PathBuf,
    reservation: Reservation,
}

impl NewSession {
    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn name(&self) -> &str {
        &self.name
    }
}

/// A new name for a session. Until it is saved or dropped, nobody else gets it.
pub struct NewName {
    session: Arc<Session>,
    name: String,
    _reservation: Reservation,
}

impl NewName {
    /// Still with the old name.
    pub fn session(&self) -> &Session {
        &self.session
    }

    pub fn name(&self) -> &str {
        &self.name
    }

    /// Changes the daemon's own copy, and not what a running Jack calls itself. After an error the session
    /// has its old name. Waits for the disk.
    pub fn save(self, _: Recorded) -> Result<Arc<Session>, Error> {
        self.session.rename(&self.name)?;
        Ok(self.session.clone())
    }
}

/// An ended session that is about to go on. Until this is dropped, it has its name and its place among the
/// open sessions again.
struct Resuming {
    session: Arc<Session>,
    reservation: Reservation,
    /// Everyone else who wants to resume this session waits for it.
    _alone: OwnedMutexGuard<()>,
}

/// An ended session whose files are about to be deleted. Until this is dropped, nobody can resume it.
pub(super) struct Claim {
    session: Arc<Session>,
    _alone: OwnedMutexGuard<()>,
}

/// What a folder with the id of a session belongs to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Standing {
    /// One that runs, starts or resumes, or whose end is not on disk yet.
    Open,
    Ended,
    /// No session that anybody can see.
    Unknown,
}

/// Ends when it is dropped.
struct Reservation {
    key: Uuid,
    manager: Manager,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        self.manager.sessions().reserved.remove(&self.key);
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
    /// What is different for each Jack in the daemon's environment. Not in the settings, which can be printed.
    model: ForJack,
    projects: Vec<Project>,
    state_dir: PathBuf,
    audit: Audit,
    devices: Devices,
    events: Events,
    sessions: Mutex<Sessions>,
    awake: Awake,
    #[cfg(test)]
    gap: OnceLock<Arc<Gap>>,
}

/// Lets a test stop a resume between the message that Jack runs again and the moment at which the new Jack
/// has its place.
#[cfg(test)]
#[derive(Default)]
pub(super) struct Gap {
    /// Somebody waits for the end of the gap.
    pub reached: tokio::sync::Notify,
    pub open: tokio::sync::Notify,
}

#[derive(Default)]
struct Sessions {
    all: HashMap<Uuid, Arc<Session>>,
    reserved: HashMap<Uuid, Reserved>,
}

/// A name that no open session has yet.
struct Reserved {
    name: String,
    /// For a session that is starting or resuming, and not for one that gets another name.
    starts: bool,
}

impl Sessions {
    fn open(&self) -> impl Iterator<Item = &Arc<Session>> {
        let all = self.all.values();
        all.filter(|session| session.state() != State::Stopped)
    }

    /// Whether a session other than `except` has this name or is getting it.
    fn is_taken(&self, name: &str, except: Option<Uuid>) -> bool {
        let mut others = self.open().filter(|session| Some(session.id) != except);
        let mut reserved = self
            .reserved
            .iter()
            .filter(|(key, _)| Some(**key) != except);
        // One that is resuming can have got another name since then.
        let renamed = |key| self.all.get(key).is_some_and(|s| s.name() == name);
        reserved.any(|(key, r)| r.name == name || renamed(key)) || others.any(|s| s.name() == name)
    }

    fn count(&self) -> usize {
        let starting = self.reserved.values().filter(|r| r.starts);
        self.open().count() + starting.count()
    }

    /// Forgets what only a running session needs: the ids of its prompts alone can be some MB. Whoever
    /// follows an ended session still has it.
    fn let_go(&mut self) {
        for session in self.all.values_mut() {
            // Before the end is written, a second writer would get in the way of the first.
            let process = session.process.as_ref();
            let closed = process.is_some_and(|p| p.history().is_closed());
            if closed && session.state() == State::Stopped {
                *session = Arc::new(session.with(None, Vec::new()));
            }
        }
    }
}

impl Manager {
    /// Finds the sessions in the state folder. Their messages are read only when somebody asks for them.
    /// The projects are those in the config now, and stay the same: see `project.rs`.
    pub fn open(settings: Settings, state: &state::State) -> anyhow::Result<Self> {
        Self::open_with(settings, ForJack::default(), state)
    }

    /// [`Manager::open`] with what is different for each Jack in the environment of this process.
    pub fn open_with(
        settings: Settings,
        model: ForJack,
        state: &state::State,
    ) -> anyhow::Result<Self> {
        let folder = state.dir().join(FOLDER);
        // Never through a symlink, also not to set the mode.
        if std::fs::symlink_metadata(&folder).is_err() {
            create_private_dir(&folder)?;
        }
        log::open_folder(&folder)?;
        let mut all = HashMap::new();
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
                    let (name, teller) = Name::of(&about, id, state.events());
                    let (audit, none) = (state.audit(), Vec::new());
                    let session = Session::new(about, name, teller, none, dir, audit, None);
                    all.insert(id, Arc::new(session));
                }
                // The cleaning finishes these.
                Err(_) if old_logs::is_half_removed(&dir) => {}
                Err(e) => note(&format!("a session is left out: {e:#}")),
            }
        }
        let home = std::env::home_dir();
        let sessions = Sessions {
            all,
            ..Sessions::default()
        };
        Ok(Self(Arc::new(Shared {
            settings,
            model,
            projects: project::resolve(&state.config().projects, home.as_deref()),
            state_dir: state.dir().into(),
            audit: state.audit(),
            devices: state.devices(),
            events: state.events(),
            sessions: Mutex::new(sessions),
            awake: Awake::default(),
            #[cfg(test)]
            gap: OnceLock::new(),
        })))
    }

    pub(crate) fn audit(&self) -> &Audit {
        &self.0.audit
    }

    pub(crate) fn events(&self) -> &Events {
        &self.0.events
    }

    /// The device with this key, with the name it has now. `None` if it is not trusted any more.
    pub(crate) fn device(&self, key: &Fingerprint) -> Option<Device> {
        let mut devices = self.0.devices.list().into_iter();
        devices.find(|device| device.fingerprint == *key)
    }

    /// The names of the projects in which a session can start now. Reads files.
    pub fn projects(&self) -> Vec<String> {
        let projects = self.0.projects.iter();
        let usable = projects.filter(|project| self.check(&project.path).is_ok());
        usable.map(|project| project.name.clone()).collect()
    }

    /// The folder of the project with this name, if a session can start there now. The name is only ever
    /// compared and never part of a path. Reads files.
    pub fn project(&self, name: &str) -> Result<PathBuf, Error> {
        let project = self.0.projects.iter().find(|p| p.name == name);
        let unknown = || Error::new(ErrorKind::NoSuchProject, "not the name of a project");
        let path = &project.ok_or_else(unknown)?.path;
        self.check(path)?;
        Ok(path.clone())
    }

    /// What to call the project of a session, also if it is none any more.
    pub fn project_of(&self, session: &Session) -> String {
        let folder = session.folder();
        match self.0.projects.iter().find(|p| p.path == folder) {
            Some(project) => project.name.clone(),
            None => printable(&folder.file_name().unwrap_or_default().to_string_lossy()),
        }
    }

    fn check(&self, folder: &Path) -> Result<folder::Folder, Error> {
        let no_home = || Error::new(ErrorKind::CannotStart, "there is no home folder");
        let home = std::env::home_dir().ok_or_else(no_home)?;
        let projects: Vec<_> = self.0.projects.iter().map(|p| p.path.clone()).collect();
        folder::check(folder, &projects, &home, &folder::jack_config(&home))
    }

    /// Without a name, the session gets one that says nothing about the work. Jack's own title for it would:
    /// that is the first prompt.
    pub fn new_session(
        &self,
        name: Option<&str>,
        folder: impl Into<PathBuf>,
    ) -> Result<NewSession, Error> {
        let name = name.map(name::check).transpose()?;
        let mut sessions = self.sessions();
        sessions.let_go();
        if sessions.count() >= MAX_OPEN {
            return Err(Error::new(ErrorKind::TooMany, "the limit is reached"));
        }
        let name = match name {
            Some(name) if sessions.is_taken(name, None) => {
                return Err(Error::new(ErrorKind::NameTaken, "the name is taken"));
            }
            Some(name) => name.into(),
            None => loop {
                let name = name::random();
                if !sessions.is_taken(&name, None) {
                    break name;
                }
            },
        };
        let id = Uuid::new_v4();
        Ok(NewSession {
            id,
            folder: folder.into(),
            reservation: self.reserve(&mut sessions, id, &name, true),
            name,
        })
    }

    /// Checks a new name for a session, which may have ended.
    pub fn new_name(&self, id: Uuid, name: &str) -> Result<NewName, Error> {
        let session = self.get(id)?;
        let name = name::check(name)?;
        let mut sessions = self.sessions();
        if sessions.is_taken(name, Some(id)) {
            return Err(Error::new(ErrorKind::NameTaken, "the name is taken"));
        }
        Ok(NewName {
            session,
            name: name.into(),
            _reservation: self.reserve(&mut sessions, Uuid::new_v4(), name, false),
        })
    }

    fn reserve(&self, in_: &mut Sessions, key: Uuid, name: &str, starts: bool) -> Reservation {
        let name = name.into();
        in_.reserved.insert(key, Reserved { name, starts });
        let manager = self.clone();
        Reservation { key, manager }
    }

    /// Once begun, the start goes on even if the caller stops waiting for it.
    pub async fn start(&self, _: Recorded, new: NewSession) -> Result<Arc<Session>, Error> {
        let this = self.clone();
        let started = tokio::task::spawn_blocking(move || this.start_now(new)).await;
        started.unwrap_or_else(|e| Err(Error::new(ErrorKind::CannotStart, e.to_string())))
    }

    /// Reads files, and waits for git and Jack.
    fn start_now(&self, new: NewSession) -> Result<Arc<Session>, Error> {
        let NewSession {
            id,
            name,
            folder,
            reservation,
        } = new;
        self.check_model()?;
        let folder = self.check(&folder)?;
        let launch = self.prepare(&folder, &name, launch::Session::New(id))?;
        let about = About {
            version: state::VERSION,
            name,
            folder: folder.path.clone(),
            started_at: now(),
            jack_version: launch.version.clone(),
        };
        // This fails if the folder exists, so it never writes over another session.
        let dir = self.0.state_dir.join(FOLDER).join(id.to_string());
        let log = Writer::create(&dir, self.0.audit.clone()).map_err(cannot_start)?;
        let (name, teller) = Name::of(&about, id, self.0.events.clone());
        let log = log.telling(teller.clone());
        let process = about
            .save(&dir)
            .map_err(cannot_start)
            .and_then(|()| self.spawn(&launch, &folder, log, false, &dir, id))
            .inspect_err(|_| {
                // Only this call has used it, and there is no session.
                let _ = std::fs::remove_dir_all(&dir);
            })?;
        let audit = self.0.audit.clone();
        let (warnings, process) = (launch.warnings, Some(process));
        let session = Session::new(about, name, teller, warnings, dir, audit, process);
        Ok(self.add(session, reservation))
    }

    /// Whether a Jack could reach its model, as far as `model.json` decides it.
    fn check_model(&self) -> Result<(), Error> {
        if self.0.model.needs_file {
            let detail = "model.json can't be used, see the start of this log";
            return Err(Error::new(ErrorKind::ModelSettings, detail));
        }
        Ok(())
    }

    /// Checks Jack and the guard, which takes a while.
    fn prepare(
        &self,
        folder: &folder::Folder,
        name: &str,
        session: launch::Session,
    ) -> Result<Launch, Error> {
        let settings = &self.0.settings;
        let request = launch::Request {
            jack: &settings.jack,
            guard: &settings.guard,
            state_dir: &self.0.state_dir,
            folder: &folder.path,
            name,
            session,
        };
        let launch = launch::prepare_with(&request, std::env::vars_os(), &self.0.model);
        launch.map_err(|e| {
            if !e.is::<launch::GitTooSlow>() {
                return cannot_start(e);
            }
            let e = Error::new(ErrorKind::GitTooSlow, format!("{e:#}"));
            note(&format!(
                "a session was not started: {}",
                printable(e.detail())
            ));
            e
        })
    }

    /// Starts Jack and waits for its first message.
    fn spawn(
        &self,
        launch: &Launch,
        folder: &folder::Folder,
        log: Writer,
        resumed: bool,
        dir: &Path,
        id: Uuid,
    ) -> Result<Process, Error> {
        let times = self.0.settings.times;
        // The launch has only the path, and checking Jack took a while.
        let command = || {
            let mut command = launch.command();
            self.0.model.apply(&mut command);
            command
        };
        let start = Start {
            command: &command,
            bridge: launch.bridge,
        };
        let spawned = Process::spawn(&start, folder.identity, times, log, resumed, dir, id);
        spawned.map_err(|failed| match failed {
            Failed::Start(e) if e.raw_os_error() == Some(REPLACED) => {
                let detail = format!("{} was replaced", folder.path.display());
                Error::new(ErrorKind::FolderReplaced, detail)
            }
            Failed::Start(e) => {
                let detail = format!("{}: {e}", launch.program.display());
                Error::new(ErrorKind::CannotStart, detail)
            }
            Failed::NotSupported { version, why } => {
                let version = version.as_ref().unwrap_or(&launch.version);
                let e = Error::jack_not_supported(version, why);
                note(&format!(
                    "the Jack of session {id} was stopped. {e}. Tested are {OLDEST_TESTED} to \
                     {NEWEST_TESTED}. The reason: {}",
                    e.detail()
                ));
                e
            }
            Failed::Silent { why } => {
                note(&format!("the Jack of session {id} was stopped: {why}"));
                Error::new(ErrorKind::JackSilent, why)
            }
        })
    }

    /// Lets everyone find a session whose Jack was just started.
    fn add(&self, session: Session, reservation: Reservation) -> Arc<Session> {
        if let Some(process) = &session.process {
            let (awake, in_turn) = (self.0.awake.clone(), process.history().in_turn());
            let mut end = process.end();
            tokio::spawn(async move {
                // The history can outlive this Jack, and the next one gets a task of its own.
                tokio::select! {
                    () = awake.follow(in_turn) => {}
                    _ = end.wait_for(Option::is_some) => {}
                }
            });
        }
        let session = Arc::new(session);
        {
            // In one step, so that the session never counts twice.
            let mut sessions = self.sessions();
            sessions.reserved.remove(&session.id);
            sessions.all.insert(session.id, session.clone());
        }
        drop(reservation);
        session
    }

    /// Starts Jack again in a session that has ended, in the same folder and with the same conversation.
    /// Whoever follows the session goes on with the next number. After an error the session is as it was.
    ///
    /// `record` writes the entry in the audit log. It is not called if Jack runs already: then there is
    /// nothing to do. Once begun, this goes on even if the caller stops waiting.
    pub async fn resume<F>(&self, id: Uuid, record: F) -> Result<Arc<Session>, Error>
    where
        F: FnOnce(&Session) -> Result<Recorded, Error> + Send + 'static,
    {
        let this = self.clone();
        let done = tokio::spawn(async move {
            // The second of two waits here, and then finds that Jack runs.
            let alone = this.get(id)?.alone.clone().lock_owned().await;
            let session = this.get(id)?;
            match session.state() {
                State::Running => return Ok(session),
                // Its last message can be out already, and somebody has seen it and asks for more.
                State::Stopping => drop(session.ended().await?),
                State::Stopped => {}
            }
            let resuming = this.reserve_again(id, alone)?;
            this.resume_reserved(resuming, record).await
        });
        done.await
            .unwrap_or_else(|e| Err(Error::new(ErrorKind::CannotStart, e.to_string())))
    }

    async fn resume_reserved<F>(&self, resuming: Resuming, record: F) -> Result<Arc<Session>, Error>
    where
        F: FnOnce(&Session) -> Result<Recorded, Error> + Send + 'static,
    {
        let this = self.clone();
        let done = tokio::task::spawn_blocking(move || this.resume_now(resuming, record)).await;
        done.unwrap_or_else(|e| Err(Error::new(ErrorKind::CannotStart, e.to_string())))
    }

    /// The same rules as for a new session.
    fn reserve_again(&self, id: Uuid, alone: OwnedMutexGuard<()>) -> Result<Resuming, Error> {
        let mut sessions = self.sessions();
        sessions.let_go();
        let session = sessions.all.get(&id).cloned();
        let session = session.ok_or_else(|| no_such_session(id))?;
        if sessions.count() >= MAX_OPEN {
            return Err(Error::new(ErrorKind::TooMany, "the limit is reached"));
        }
        let name = session.name();
        if sessions.is_taken(&name, Some(id)) {
            return Err(Error::new(ErrorKind::NameTaken, "the name is taken"));
        }
        Ok(Resuming {
            session,
            reservation: self.reserve(&mut sessions, id, &name, true),
            _alone: alone,
        })
    }

    /// Reads files, and waits for the old Jack, for git and for the new Jack.
    fn resume_now(
        &self,
        resuming: Resuming,
        record: impl FnOnce(&Session) -> Result<Recorded, Error>,
    ) -> Result<Arc<Session>, Error> {
        let Resuming {
            session,
            reservation,
            _alone,
        } = resuming;
        // Before anything is recorded or ended.
        self.check_model()?;
        let folder = self.check(session.folder())?;
        if folder.path != session.folder() {
            let detail = format!("{} leads elsewhere now", session.folder().display());
            return Err(Error::new(ErrorKind::FolderReplaced, detail));
        }
        let history = session.history()?;
        let log = Writer::again(history.clone(), self.0.audit.clone());
        let log = log.map_err(|e| Error::new(ErrorKind::NotRecorded, format!("{e:#}")))?;
        let log = log.telling(session.teller.clone());
        let unclear = |e: anyhow::Error| Error::new(ErrorKind::OldJackRuns, format!("{e:#}"));
        let old = recover::old_jack(&session.dir, history.has_prompts()).map_err(unclear)?;

        let _: Recorded = record(&session)?;
        if let Some(old) = old {
            let left = old.end(self.0.settings.times.term).map_err(unclear)?;
            if !left.is_empty() {
                let left: Vec<_> = left
                    .iter()
                    .map(|p| format!("{} ({})", printable(&p.program), p.pid))
                    .collect();
                note(&format!(
                    "the last Jack of session {} left these running: {}",
                    session.id,
                    left.join(", ")
                ));
            }
        }
        let which = conversation::next(session.id, &session.dir, &history);
        let which = which.map_err(|e| Error::new(ErrorKind::CannotStart, format!("{e:#}")))?;
        if let launch::Session::New(id) = which {
            note(&format!(
                "Jack has no conversation for session {id} yet and begins it now"
            ));
        }
        let launch = self.prepare(&folder, &session.name(), which)?;
        let process = self.spawn(&launch, &folder, log, true, &session.dir, session.id)?;
        #[cfg(test)]
        if let Some(gap) = self.0.gap.get() {
            tokio::runtime::Handle::current().block_on(gap.open.notified());
        }
        Ok(self.add(session.with(Some(process), launch.warnings), reservation))
    }

    /// Resumes the sessions that were in a turn when the last daemon ended, without a prompt. Call it once,
    /// before anyone can ask for a session. It goes on in the background, but the names are taken when it
    /// returns.
    ///
    /// Each of them gets one try. Its log says that the turn is lost before the try begins, so that the next
    /// daemon does not find it in a turn, whatever happens here.
    pub fn recover(&self) {
        let mut cut_off = Vec::new();
        for session in self.list() {
            let id = session.id;
            let resuming = match session.was_cut_off() {
                Ok(false) => continue,
                Ok(true) => session.alone.clone().try_lock_owned().map_err(|_| {
                    // Somebody has asked for it already.
                    Error::new(ErrorKind::Busy, "it is being resumed")
                }),
                Err(e) => Err(e),
            };
            match resuming.and_then(|alone| self.reserve_again(id, alone)) {
                Ok(resuming) => cut_off.push(resuming),
                Err(e) => not_resumed(id, &e),
            }
        }
        let this = self.clone();
        tokio::spawn(async move {
            let all = stream::iter(cut_off);
            all.for_each_concurrent(RECOVER_AT_ONCE, |resuming| async {
                let (id, audit) = (resuming.session.id, this.0.audit.clone());
                let record = move |session: &Session| {
                    let (id, name) = (session.id.to_string(), session.name());
                    let session = audit::Session {
                        id: &id,
                        name: &name,
                    };
                    let recorded = audit.record(Who::ThisMachine, Action::Resumed { session });
                    recorded.map_err(|e| Error::new(ErrorKind::NotRecorded, format!("{e:#}")))
                };
                match this.resume_reserved(resuming, record).await {
                    Ok(session) => {
                        for warning in session.warnings() {
                            note(&printable(warning));
                        }
                    }
                    Err(e) => not_resumed(id, &e),
                }
            })
            .await;
        });
    }

    /// Cleans up the logs of ended sessions, now and once a day. Call it after [`Manager::recover`], which
    /// has only one try for each session. It goes on in the background.
    pub fn clean_logs(&self, config: &state::Config) {
        tokio::spawn(old_logs::Cleaner::new(self.clone(), config).run());
    }

    pub(super) fn state_dir(&self) -> &Path {
        &self.0.state_dir
    }

    pub(super) fn sessions_dir(&self) -> PathBuf {
        self.0.state_dir.join(FOLDER)
    }

    pub(super) fn standing(&self, id: Uuid) -> Standing {
        let mut sessions = self.sessions();
        sessions.let_go();
        if sessions.reserved.contains_key(&id) {
            return Standing::Open;
        }
        match sessions.all.get(&id) {
            Some(session) if session.process.is_some() => Standing::Open,
            Some(_) => Standing::Ended,
            None => Standing::Unknown,
        }
    }

    /// Keeps an ended session from being resumed. `None` if it is not ended, or somebody is resuming it.
    pub(super) fn claim(&self, id: Uuid) -> Option<Claim> {
        let alone = self.get(id).ok()?.alone.clone().try_lock_owned().ok()?;
        // Only now, because it can have been resumed before that.
        if self.standing(id) != Standing::Ended {
            return None;
        }
        Some(Claim {
            session: self.get(id).ok()?,
            _alone: alone,
        })
    }

    /// Nobody finds the session any more.
    pub(super) fn forget(&self, claim: &Claim) {
        self.sessions().all.remove(&claim.session.id);
    }

    pub fn get(&self, id: Uuid) -> Result<Arc<Session>, Error> {
        let session = self.sessions().all.get(&id).cloned();
        session.ok_or_else(|| no_such_session(id))
    }

    /// The session as it is for the next message of a client that follows it.
    ///
    /// When it is resumed, the client reads that Jack runs again a moment before the new Jack has its place
    /// here. A message in between waits for that moment. The resume holds `alone` until then, or until it
    /// has failed, and it waits for no client. Whoever waits here holds nothing, so neither can block the
    /// other for good.
    pub(super) async fn current(&self, followed: &Arc<Session>) -> Arc<Session> {
        let session = self.get(followed.id).unwrap_or(followed.clone());
        if !session.has_next_jack() {
            return session;
        }
        #[cfg(test)]
        if let Some(gap) = self.0.gap.get() {
            gap.reached.notify_one();
        }
        drop(session.alone.lock().await);
        self.get(session.id).unwrap_or(session)
    }

    #[cfg(test)]
    pub(super) fn hold_gap(&self) -> Arc<Gap> {
        self.0.gap.get_or_init(Arc::default).clone()
    }

    /// The oldest first.
    pub fn list(&self) -> Vec<Arc<Session>> {
        let mut all: Vec<_> = self.sessions().all.values().cloned().collect();
        all.sort_by_key(|session| (session.about.started_at, session.id));
        all
    }

    fn sessions(&self) -> MutexGuard<'_, Sessions> {
        let lock = self.0.sessions.lock();
        lock.unwrap_or_else(PoisonError::into_inner)
    }
}

fn no_such_session(id: Uuid) -> Error {
    Error::new(ErrorKind::NoSuchSession, id.to_string())
}

fn cannot_start(e: anyhow::Error) -> Error {
    Error::new(ErrorKind::CannotStart, format!("{e:#}"))
}

/// For the log on this Mac.
fn not_resumed(id: Uuid, e: &Error) {
    let detail = printable(e.detail());
    note(&format!(
        "session {id} does not go on by itself: {e}: {detail}"
    ));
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
pub(crate) fn session_id(text: &str) -> Option<Uuid> {
    let id = Uuid::parse_str(text).ok()?;
    (id.to_string() == text).then_some(id)
}

/// A session and its Jack. Dropping it stops nothing.
pub struct Session {
    id: Uuid,
    /// As it was at the first start. The name can be another one by now.
    about: Arc<About>,
    name: Arc<Name>,
    /// For what a person should hear of who does not follow the session.
    teller: Teller,
    warnings: Vec<String>,
    dir: PathBuf,
    audit: Audit,
    /// `None` if the session is from before the daemon was started, or ended a while ago.
    process: Option<Process>,
    /// There is only one for each session, also when its Jack changes.
    files: Arc<Mutex<Files>>,
    /// Held while Jack is started again.
    alone: Arc<tokio::sync::Mutex<()>>,
    /// Of a session without a process, once somebody has asked for it: the number of the last message.
    newest: OnceLock<u64>,
    /// One prompt after the other, so that Jack gets them in the order of the log, and so that a second
    /// one with the same id finds out what became of the first.
    prompting: tokio::sync::Mutex<()>,
}

/// What is on disk of a session.
#[derive(Default)]
struct Files {
    /// For as long as somebody uses it. A second one would miss what the first one's writer adds.
    history: Weak<History>,
    /// They are being deleted. Whoever still has the session gets nothing more of it.
    removed: bool,
}

struct Name {
    now: Mutex<String>,
    /// Held while a new one is written, so that the file gets the last one too.
    saving: Mutex<()>,
}

impl Name {
    /// The name of the session `id`, and what tells of the session with the name it has then.
    fn of(about: &About, id: Uuid, events: Events) -> (Arc<Self>, Teller) {
        let name = Arc::new(Self {
            now: Mutex::new(about.name.clone()),
            saving: Mutex::default(),
        });
        let same = name.clone();
        let teller = Teller {
            events,
            session: id,
            name: Arc::new(move || same.get()),
        };
        (name, teller)
    }

    fn get(&self) -> String {
        let name = self.now.lock();
        name.unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Session {
    fn new(
        about: About,
        name: Arc<Name>,
        teller: Teller,
        warnings: Vec<String>,
        dir: PathBuf,
        audit: Audit,
        process: Option<Process>,
    ) -> Self {
        let history = process.as_ref().map(|p| Arc::downgrade(p.history()));
        Self {
            id: teller.session,
            about: about.into(),
            name,
            teller,
            warnings,
            dir,
            audit,
            process,
            files: Arc::new(Mutex::new(Files {
                history: history.unwrap_or_default(),
                removed: false,
            })),
            alone: Arc::default(),
            newest: OnceLock::new(),
            prompting: tokio::sync::Mutex::default(),
        }
    }

    /// The same session with another Jack, or with only what is on disk.
    fn with(&self, process: Option<Process>, warnings: Vec<String>) -> Self {
        // The last Jack adds nothing more, so nobody has to read the files for this number.
        let last = self.process.as_ref().filter(|_| process.is_none());
        let newest = last.map(|last| last.history().newest().into());
        Self {
            id: self.id,
            about: self.about.clone(),
            name: self.name.clone(),
            teller: self.teller.clone(),
            warnings,
            dir: self.dir.clone(),
            audit: self.audit.clone(),
            process,
            files: self.files.clone(),
            alone: self.alone.clone(),
            newest: newest.unwrap_or_default(),
            prompting: tokio::sync::Mutex::default(),
        }
    }

    pub fn id(&self) -> Uuid {
        self.id
    }

    pub fn name(&self) -> String {
        self.name.get()
    }

    fn rename(&self, name: &str) -> Result<(), Error> {
        let saving = self.name.saving.lock();
        let _saving = saving.unwrap_or_else(PoisonError::into_inner);
        if self.files().removed {
            return Err(no_such_session(self.id));
        }
        let about = About {
            name: name.into(),
            ..About::clone(&self.about)
        };
        let saved = about.save(&self.dir);
        saved.map_err(|e| Error::new(ErrorKind::NotRecorded, format!("{e:#}")))?;
        let now = self.name.now.lock();
        *now.unwrap_or_else(PoisonError::into_inner) = name.into();
        Ok(())
    }

    /// The real path.
    pub fn folder(&self) -> &Path {
        &self.about.folder
    }

    /// Milliseconds since the Unix epoch.
    pub fn started_at(&self) -> u64 {
        self.about.started_at
    }

    /// Of the Jack that began the session.
    pub fn jack_version(&self) -> &str {
        &self.about.jack_version
    }

    /// For the log on this Mac only: these lines name the user's MCP servers.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The number of the last message. Reads files if there is no process, but only once.
    pub fn newest(&self) -> Result<u64, Error> {
        if let Some(newest) = self.newest.get() {
            return Ok(*newest);
        }
        let newest = self.history()?.newest();
        if self.process.is_none() {
            let _ = self.newest.set(newest);
        }
        Ok(newest)
    }

    /// The number of the last Jack that this daemon started here. After the end it can belong to any
    /// other process.
    pub fn pid(&self) -> Option<u32> {
        self.process.as_ref().map(Process::pid)
    }

    pub fn state(&self) -> State {
        self.process.as_ref().map_or(State::Stopped, Process::state)
    }

    /// Whether the log says that Jack runs, and this is still the session without that Jack.
    fn has_next_jack(&self) -> bool {
        let history = self.files().history.upgrade();
        self.state() == State::Stopped && history.is_some_and(|history| !history.is_closed())
    }

    /// Whether the last daemon ended in the middle of a turn, and nobody had asked for the end of the session.
    /// Only the first look at the log can tell, and that also writes down that the turn is lost.
    fn was_cut_off(&self) -> Result<bool, Error> {
        let ended = log::has_ended(&self.dir);
        if ended.map_err(|e| Error::new(ErrorKind::Unreadable, format!("{e:#}")))? {
            return Ok(false);
        }
        Ok(self.history()?.was_cut_off() && !recover::was_stopping(&self.dir))
    }

    fn files(&self) -> MutexGuard<'_, Files> {
        self.files.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Reads files if there is no process.
    fn history(&self) -> Result<Arc<History>, Error> {
        if let Some(process) = &self.process {
            return Ok(process.history().clone());
        }
        let mut files = self.files();
        if files.removed {
            return Err(no_such_session(self.id));
        }
        if let Some(history) = files.history.upgrade() {
            return Ok(history);
        }
        let log = Writer::open(&self.dir, self.audit.clone(), self.teller.clone());
        let log = log.map_err(|e| Error::new(ErrorKind::Unreadable, format!("{e:#}")))?;
        let read = log.history();
        files.history = Arc::downgrade(&read);
        Ok(read)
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

    /// Stops the turn that runs, for a device. If none does, there is nothing to do, and `record` is not
    /// called: it writes the entry in the audit log. `is_paired` is as for [`Session::answer`].
    ///
    /// Returns once Jack was told, and [`interrupt::known`] says what came of it. An interrupt names no turn: it
    /// stops the one that runs when it reaches Jack. If the turn that was meant has just ended, that can be the
    /// turn of the next prompt, whoever sent it. If none runs then, nothing is stopped. Prompts that still
    /// wait get their turns all the same. Once begun, this goes on even if the caller stops waiting.
    pub(super) async fn interrupt<F>(
        self: &Arc<Self>,
        device: Device,
        is_paired: impl Fn() -> bool + Clone + Send + Sync + 'static,
        record: F,
    ) -> Result<Outcome, Error>
    where
        F: FnOnce() -> anyhow::Result<Recorded> + Send + 'static,
    {
        let process = self.process.as_ref();
        let process = process.filter(|process| process.state() != State::Stopped);
        let ended = || Error::new(ErrorKind::NotRunning, "Jack does not run");
        let process = process.ok_or_else(ended)?;
        let Some(turn) = process.history().turn() else {
            return Ok(interrupt::no_turn());
        };
        let line = process.line().ok_or_else(|| cannot(NO_LINE))?;
        if line.has_ended() {
            return Err(cannot(LINE_ENDED));
        }
        // Before anything waits, because Jack may ask for more.
        let open = process.approvals().asked_now();
        let by = open.iter();
        let by = by.map(|_| self.by(device.clone(), is_paired.clone()));
        let by = by.collect();
        let asking = Asking { turn, open, by };
        let this = self.clone();
        let name = device.name;
        let done = tokio::spawn(async move { this.interrupt_now(&name, asking, record).await });
        done.await
            .unwrap_or_else(|e| Err(Error::new(ErrorKind::NotRecorded, e.to_string())))
    }

    async fn interrupt_now<F>(&self, by: &str, asking: Asking, record: F) -> Result<Outcome, Error>
    where
        F: FnOnce() -> anyhow::Result<Recorded> + Send + 'static,
    {
        let recorded = blocking(move || {
            record().map_err(|e| Error::new(ErrorKind::NotRecorded, format!("{e:#}")))
        });
        let recorded = recorded.await?;
        let ended = || cannot(LINE_ENDED);
        let process = self.process.as_ref().ok_or_else(ended)?;
        // It ended while the disk was slow, and nobody meant the next one.
        if process.history().turn() != Some(asking.turn) {
            return Ok(interrupt::no_turn());
        }
        let line = process.line().ok_or_else(ended)?;
        let send = || line.interrupt(recorded, Author::Device(by));
        let (history, approvals) = (process.history(), process.approvals());
        let stops = process.stops();
        let told = stops.stop(asking, history, approvals, ended(), send);
        told.ok_or_else(ended)
    }

    fn by(&self, device: Device, is_paired: impl Fn() -> bool + Send + Sync + 'static) -> By {
        By {
            device,
            session: (self.id.to_string(), self.name()),
            audit: self.audit.clone(),
            is_paired: Box::new(is_paired),
            after_stop: false,
        }
    }

    /// Answers the request with this id for a device, see `approvals.rs`. `is_paired` says whether the device
    /// is still trusted.
    pub(super) async fn answer(
        &self,
        request: String,
        reply: Reply,
        device: Device,
        is_paired: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Result<(), Error> {
        let ended = || Error::new(ErrorKind::NotPending, "Jack does not run");
        let process = self.process.as_ref().ok_or_else(ended)?;
        let by = self.by(device, is_paired);
        process.approvals().answer(request, reply, by).await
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

    /// Whether a turn runs: true from a prompt until Jack's `result` for the last prompt it was given, and
    /// while Jack is in a turn that it began by itself. Work in the background does not count.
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

impl Claim {
    /// From now on, whoever asks for the messages hears that there is no such session, and nobody writes a
    /// new name. False if somebody follows the session, or uses its files right now: they were first.
    pub fn close(&self) -> bool {
        // Does not wait: reading a long log takes a while, and then somebody wants it.
        let Ok(_saving) = self.session.name.saving.try_lock() else {
            return false;
        };
        let Ok(mut files) = self.session.files.try_lock() else {
            return false;
        };
        files.removed = files.history.strong_count() == 0;
        files.removed
    }

    /// Nothing was deleted after all.
    pub fn reopen(&self) {
        self.session.files().removed = false;
    }
}

fn cannot(why: &'static str) -> Error {
    Error::new(ErrorKind::CannotInterrupt(why), why)
}

/// For what waits for the disk.
pub(crate) async fn blocking<T: Send + 'static>(
    what: impl FnOnce() -> Result<T, Error> + Send + 'static,
) -> Result<T, Error> {
    let done = tokio::task::spawn_blocking(what).await;
    done.unwrap_or_else(|e| Err(Error::new(ErrorKind::NotRecorded, e.to_string())))
}
