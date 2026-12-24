//! Jack's sessions. The daemon owns their processes, so a session does not notice whether a phone is
//! connected. If the daemon itself ends, however it ends, the system closes Jack's standard input,
//! and Jack ends after the turns it already has.

mod children;
mod folder;
mod manager;
mod process;
#[cfg(test)]
mod tests;

use std::fmt;

pub use children::Leftover;
pub use manager::{Manager, NewSession, Session, Settings};
pub use process::{Dropped, End, Line, Page, State, Times};

/// Why something was refused, for code that answers a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ErrorKind {
    /// Not a folder, not in one of the projects, or one that never holds a session.
    FolderNotAllowed,
    /// Allowed, but Jack does not trust it, or its list cannot be read.
    FolderNotTrusted,
    /// Another folder took its place while the session was starting. Jack did not run.
    FolderReplaced,
    CannotStart,
    NoSuchSession,
    /// The session has ended.
    NotRunning,
    /// The session is stopping, or Jack does not take any more input at the moment.
    Busy,
    /// Jack skips a prompt without text and never answers it.
    EmptyPrompt,
}

/// `Display` has only the kind. The details can hold paths and names.
#[derive(Clone, Debug)]
pub struct Error {
    pub kind: ErrorKind,
    detail: String,
}

impl Error {
    fn new(kind: ErrorKind, detail: impl Into<String>) -> Self {
        let detail = detail.into();
        Self { kind, detail }
    }

    /// For the log on this Mac only.
    pub fn detail(&self) -> &str {
        &self.detail
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self.kind {
            ErrorKind::FolderNotAllowed => "sessions are not allowed in this folder",
            ErrorKind::FolderNotTrusted => "Jack does not trust this folder",
            ErrorKind::FolderReplaced => "the folder was replaced during the start",
            ErrorKind::CannotStart => "Jack could not be started",
            ErrorKind::NoSuchSession => "there is no such session",
            ErrorKind::NotRunning => "the session has ended",
            ErrorKind::Busy => "the session cannot take this now",
            ErrorKind::EmptyPrompt => "the prompt is empty",
        })
    }
}

impl std::error::Error for Error {}
