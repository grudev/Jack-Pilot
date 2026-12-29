//! The checks of `doctor`, one file for each subject. A check only reads (the one of the push server also sends it
//! a message), never asks for a password, and
//! writes no secret, no key and no path of the home folder. From `config.json` it writes the addresses to
//! listen on and the names of the project folders. Of the model settings it writes which are missing, and
//! never a value. What somebody else wrote goes through `printable`.

mod daemon;
mod devices;
mod filevault;
mod jack;
mod key;
mod macos;
mod projects;
mod push;
mod remote_login;
mod sleep;
mod vpn;

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::Duration;

use serde::Serialize;

pub(crate) use daemon::{daemon, listening};
pub(crate) use devices::devices;
pub(crate) use filevault::{filevault, filevault_command, filevault_is_on};
pub(crate) use jack::{jack, model_settings};
pub(crate) use key::key;
pub(crate) use macos::{macos, macos_by, version_command};
pub(crate) use projects::projects;
pub(crate) use push::push;
pub(crate) use remote_login::remote_login;
pub(crate) use sleep::{minutes_until_sleep, sleep, sleep_command, ON_BATTERY, ON_POWER};
pub(crate) use vpn::{configured, is_private, tunnels, vpn};

use crate::jack::launch;

/// Of what one program prints.
const MOST_SAID: u64 = 64 << 10;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Ok,
    Attention,
    NotNeeded,
}

#[derive(Clone, Debug, Serialize)]
pub struct Check {
    /// Stays the same from version to version.
    pub id: &'static str,
    pub title: &'static str,
    pub state: Outcome,
    /// One sentence.
    pub text: String,
    /// What to do. Only with [`Outcome::Attention`].
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next: Option<String>,
}

/// Which check it is, before its result is known.
#[derive(Clone, Copy)]
struct About(&'static str, &'static str);

impl About {
    fn ok(self, text: impl Into<String>) -> Check {
        self.check(Outcome::Ok, text.into(), None)
    }

    fn attention(self, text: impl Into<String>, next: impl Into<String>) -> Check {
        self.check(Outcome::Attention, text.into(), Some(next.into()))
    }

    fn not_needed(self, text: impl Into<String>) -> Check {
        self.check(Outcome::NotNeeded, text.into(), None)
    }

    /// For what could not be found out. `next` says how a person can.
    fn unknown(self, next: impl Into<String>) -> Check {
        self.attention("This could not be checked.", next)
    }

    /// For a check that needs `config.json`, which could not be read. The fault can be the folder's.
    fn no_config(self, state: &Path) -> Check {
        match key::is_private(state) {
            Ok(false) => key::open_folder(self),
            _ => self.unknown("Correct config.json in the state folder."),
        }
    }

    fn check(self, state: Outcome, text: String, next: Option<String>) -> Check {
        let About(id, title) = self;
        Check {
            id,
            title,
            state,
            text,
            next,
        }
    }
}

/// What a program printed. `None` if it could not run, failed or took longer than `limit`.
fn said(command: Command, limit: Duration) -> Option<String> {
    let out = launch::run_keeping(command, b"", limit, Stdio::null(), MOST_SAID).ok()?;
    let good = out.status.success();
    good.then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}
