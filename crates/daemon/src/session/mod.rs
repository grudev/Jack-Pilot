//! Jack's sessions. The daemon owns their processes, so a session does not notice whether a phone is
//! connected. If the daemon itself ends, however it ends, the system closes Jack's standard input,
//! and Jack ends after the turns it already has. `recover.rs` ends it sooner if the session goes on.
//!
//! What happens in a session is numbered and on disk before anyone sees it, see `log.rs`. [`serve()`] shows
//! it to a client and takes its messages. `old_logs.rs` deletes what is old or too much.

mod approvals;
#[cfg(test)]
mod approvals_tests;
mod at;
#[cfg(test)]
mod bridge_tests;
mod children;
mod conversation;
mod folder;
mod interrupt;
mod log;
mod manager;
mod name;
mod old_logs;
mod process;
mod project;
mod recover;
#[cfg(test)]
mod replay_tests;
mod serve;
mod source;
#[cfg(test)]
mod tests;

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use jack_pilot_proto::wire::error_code;

pub use children::Leftover;
pub(crate) use folder::TrustList;
pub(crate) use log::note;
pub use log::{Follower, Position};
pub(crate) use manager::{blocking, session_id};
pub use manager::{Manager, NewName, NewSession, Prompt, Session, Settings};
pub use process::{End, State, Times};
pub use serve::serve;

use crate::jack::version;

/// The listed folders that are there, each with the name that a phone gets and its real path. And those
/// that are not, with why. For code that only looks: see `project.rs`.
#[allow(clippy::type_complexity)]
pub(crate) fn find_projects(
    listed: &[PathBuf],
    home: Option<&Path>,
) -> (Vec<(String, PathBuf)>, Vec<(PathBuf, io::Error)>) {
    let (found, missing) = project::find(listed, home);
    let found = found.into_iter().map(|p| (p.name, p.path)).collect();
    (found, missing)
}

/// Whether no session can ever run in the folder with this real path, because it is the home folder or above
/// it.
pub(crate) fn holds_home(real: &Path, home: &Path) -> io::Result<bool> {
    project::holds_home(real, home)
}

/// Whether Jack trusts the folder with this real path, as it is checked before a session starts.
pub(crate) fn is_trusted(real: &Path, home: &Path) -> bool {
    folder::check_trust(real, &folder::jack_config(home)).is_ok()
}

/// Whether a session could start in the folder with this real path if it were a project. As the daemon checks
/// it, but with the list of trusted folders in `jack_config`.
pub(crate) fn check_as_project(real: &Path, home: &Path, jack_config: &Path) -> Result<(), Error> {
    folder::check(real, &[real.into()], home, jack_config).map(drop)
}

/// Whether the folder with this real path is the daemon's state folder, in it or above it.
pub(crate) fn touches_state(real: &Path, state: &Path) -> io::Result<bool> {
    folder::touches_state(real, state)
}

/// The path under which Jack trusts the folder with this real path, and so the only one under which the daemon
/// can start a session there.
pub(crate) fn name_for_jack(real: &Path) -> io::Result<PathBuf> {
    folder::name_for_jack(real)
}

/// `JACK_CONFIG_DIR`, if this process has it. A daemon that starts at login doesn't.
pub(crate) fn named_jack_config() -> Option<PathBuf> {
    folder::named_jack_config()
}

/// Why something was refused, for code that answers a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// No project has this name.
    NoSuchProject,
    /// Not a folder, not in one of the projects, or one that never holds a session.
    FolderNotAllowed,
    /// Allowed, but Jack does not trust it, or its list cannot be read.
    FolderNotTrusted,
    /// Another folder took its place while the session was starting. Jack did not run.
    FolderReplaced,
    CannotStart,
    /// Git was too slow for the guard, also after a wait. Jack did not run.
    GitTooSlow,
    /// `model.json` can't be used, and the daemon's environment has not all that Jack needs. Jack did not run.
    ModelSettings,
    /// Jack's first message is not what the daemon expects. It got no prompt and was stopped.
    JackNotSupported,
    /// Jack did not say its first message in time. It got no prompt and was stopped.
    JackSilent,
    /// The last Jack of this session may still be at work, and two must never share one.
    OldJackRuns,
    /// Not usable as the name of a session, for this reason.
    BadName(&'static str),
    /// Another open session has this name, or is just getting it.
    NameTaken,
    /// As many sessions are open as may be.
    TooMany,
    NoSuchSession,
    /// The session has ended.
    NotRunning,
    /// The session is stopping, or Jack does not take any more input at the moment.
    Busy,
    /// A turn runs, and the daemon has no line to this Jack, for this reason.
    CannotInterrupt(&'static str),
    /// A turn runs, and an interrupt did not end it.
    NoEffect(interrupt::NoEffect),
    /// Jack skips a prompt without text and never answers it.
    EmptyPrompt,
    /// The id of a prompt is empty, too long or has control characters. Or another prompt has it, which
    /// Jack did not get.
    BadPromptId,
    /// The session's log or the audit log cannot be written. Jack did not get the prompt or the answer.
    NotRecorded,
    /// Nobody waits for this answer: the request was answered or is over, or there never was one.
    NotPending,
    /// Jack would not take an answer of this length. The request is still open.
    AnswerTooLong,
    /// Jack did not take the answer. The request is still open.
    AnswerRefused,
    /// The session's log cannot be read.
    Unreadable,
}

impl ErrorKind {
    /// For the `code` of an error that a device gets.
    pub fn code(self) -> &'static str {
        match self {
            Self::NoSuchProject | Self::FolderNotAllowed | Self::FolderNotTrusted => {
                error_code::NO_SUCH_PROJECT
            }
            Self::NoSuchSession => error_code::NO_SUCH_SESSION,
            Self::NotRunning => error_code::NOT_RUNNING,
            Self::NotPending => error_code::NOT_PENDING,
            Self::NoEffect(_) => error_code::CANNOT_INTERRUPT,
            // There is no code of their own for these. After `busy` a client tries again by itself, and each
            // time a Jack would start that cannot be used.
            Self::JackNotSupported | Self::JackSilent => error_code::NOT_RUNNING,
            // Not over before the daemon is started again.
            Self::ModelSettings => error_code::NOT_RUNNING,
            Self::EmptyPrompt | Self::BadPromptId | Self::BadName(_) | Self::AnswerTooLong => {
                error_code::BAD_FRAME
            }
            // There is no code of their own for these. All of them can be over at the next try.
            Self::FolderReplaced
            | Self::CannotStart
            | Self::GitTooSlow
            | Self::OldJackRuns
            | Self::NameTaken
            | Self::TooMany
            | Self::Busy
            | Self::CannotInterrupt(_)
            | Self::NotRecorded
            | Self::AnswerRefused
            | Self::Unreadable => error_code::BUSY,
        }
    }
}

/// `Display` has only the kind, and the version of a Jack that is not supported. The details can hold paths
/// and names.
#[derive(Clone, Debug)]
pub struct Error {
    pub kind: ErrorKind,
    detail: String,
    /// Safe to show. Empty for any other kind.
    jack_version: String,
}

impl Error {
    pub(crate) fn new(kind: ErrorKind, detail: impl Into<String>) -> Self {
        Self {
            kind,
            detail: detail.into(),
            jack_version: String::new(),
        }
    }

    fn jack_not_supported(version: &str, detail: String) -> Self {
        let named = !version.trim().is_empty();
        Self {
            jack_version: version::shown(if named { version } else { "unknown" }),
            ..Self::new(ErrorKind::JackNotSupported, detail)
        }
    }

    /// For the log on this Mac only.
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.kind {
            ErrorKind::NoSuchProject => "there is no such project",
            ErrorKind::FolderNotAllowed => "sessions are not allowed in this folder",
            ErrorKind::FolderNotTrusted => "Jack does not trust this folder",
            ErrorKind::FolderReplaced => "the folder was replaced during the start",
            ErrorKind::CannotStart => "Jack could not be started",
            ErrorKind::GitTooSlow => {
                "git on the Mac did not answer in time, so Jack was not started. Try again when the Mac is \
                 less busy. If that doesn't help, run `git status` in the project's folder in a terminal \
                 there and see whether it answers."
            }
            ErrorKind::ModelSettings => {
                "the model settings on the Mac can't be used; `jack-pilot doctor` there says more"
            }
            ErrorKind::JackNotSupported => {
                let version = &self.jack_version;
                return write!(f, "This version of Jack isn't supported yet: {version}");
            }
            ErrorKind::JackSilent => {
                "Jack did not answer in time and was stopped. An MCP server that does not answer can be the \
                 reason."
            }
            ErrorKind::NoEffect(why) => return why.fmt(f),
            ErrorKind::OldJackRuns => "the last Jack of this session may still be running",
            ErrorKind::BadName(why) | ErrorKind::CannotInterrupt(why) => why,
            ErrorKind::NameTaken => "another open session has this name",
            ErrorKind::TooMany => "too many sessions are open; stop one first",
            ErrorKind::NoSuchSession => "there is no such session",
            ErrorKind::NotRunning => "the session has ended",
            ErrorKind::Busy => "the session cannot take this now",
            ErrorKind::EmptyPrompt => "the prompt is empty",
            ErrorKind::BadPromptId => "the prompt cannot have this id",
            ErrorKind::NotRecorded => "the Mac cannot record this now, so it was not done",
            ErrorKind::NotPending => {
                "this request is not open: it was already answered, or its turn or session is over"
            }
            ErrorKind::AnswerTooLong => {
                "this answer is too long for Jack; the request is still open, so send a shorter one"
            }
            ErrorKind::AnswerRefused => "Jack did not take this answer; the request is still open",
            ErrorKind::Unreadable => "the history of this session cannot be read",
        })
    }
}

impl std::error::Error for Error {}
