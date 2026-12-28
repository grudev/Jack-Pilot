//! Why something did not work, as far as a person or a script has to tell it apart.

use std::fmt;

use jack_pilot_proto::wire::error_code;

use crate::screen::printable;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Failure {
    /// No address answers, or none like a daemon.
    Offline,
    /// The daemon has the right key and does not know ours.
    NotPaired,
    /// Somebody answers who does not hold the key that was paired. Nothing was sent.
    WrongKey,
    /// The connection worked and ended too early. A new one can work.
    Lost(&'static str),
    /// The daemon said no, or something that this client does not know. As it came, so not safe to print.
    Refused { code: String, message: String },
}

impl Failure {
    pub fn refused(code: &str, message: &str) -> Self {
        Self::Refused {
            code: code.into(),
            message: message.into(),
        }
    }

    /// For `--json`. The daemon's own codes are in the contract.
    pub fn code(&self) -> &str {
        match self {
            Self::Offline => "offline",
            Self::NotPaired => "not_paired",
            Self::WrongKey => "wrong_key",
            Self::Lost(_) => "lost",
            Self::Refused { code, .. } => code,
        }
    }

    /// 2 is for a wrong command line.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Refused { code, .. } if code == error_code::NOT_PENDING => 6,
            Self::Lost(_) | Self::Refused { .. } => 1,
            Self::Offline => 3,
            Self::NotPaired => 4,
            Self::WrongKey => 5,
        }
    }
}

impl fmt::Display for Failure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Offline => f.write_str("machine offline: none of its addresses answers"),
            Self::NotPaired => f.write_str(
                "this device isn't paired: run `jack-pilot pair` on the Mac and \
                 `jack-pilot-client pair` here",
            ),
            Self::WrongKey => f.write_str(
                "wrong key: whoever answers is not the Mac that was paired, and was sent nothing",
            ),
            Self::Lost(what) => f.write_str(what),
            Self::Refused { message, .. } => f.write_str(&printable(message)),
        }
    }
}

impl std::error::Error for Failure {}
