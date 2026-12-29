//! `jack-pilot doctor`: what is set up on this Mac and what is left to do. People read it, and programs and
//! models read it as JSON.
//!
//! It changes nothing on this Mac. With a push server, it sends one message there, which tells nothing: see
//! `checks/push.rs`. Everything else only reads. Nothing here opens the state as the daemon does, which would
//! create, repair and lock it.
//! And nothing that it writes may hold a secret, a key, anything from Jack's settings, or the name of the
//! user: see `checks/`.

use std::ffi::OsString;
use std::net::{Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result};
use serde::Serialize;

use crate::admin;
use crate::checks;
pub use crate::checks::{Check, Outcome};
use crate::cli::find_jack_in;
use crate::net::{this_machine, Source};
use crate::service::launchd::{Agent, LABEL};
use crate::state;

/// Of the JSON form.
const VERSION: u32 = 1;
/// For one program or one answer.
const LIMIT: Duration = Duration::from_secs(5);

/// What the checks look at. Another one than the real one is for tests.
pub struct Setup {
    /// The state folder.
    pub state: PathBuf,
    pub home: Option<PathBuf>,
    /// The environment in which `jack` and its model settings are looked for.
    pub env: Vec<(OsString, OsString)>,
    pub sw_vers: PathBuf,
    pub fdesetup: PathBuf,
    pub pmset: PathBuf,
    pub launchctl: PathBuf,
    pub plutil: PathBuf,
    pub jack: Option<PathBuf>,
    /// Of the launchd agent, and the folder of its plist.
    pub label: String,
    pub agents: PathBuf,
    /// Where Remote Login answers.
    pub ssh: SocketAddr,
    /// Jack Pilot's settings for it.
    pub ssh_file: PathBuf,
    /// The addresses of this Mac.
    pub interfaces: Source,
    /// For each program and each answer.
    pub limit: Duration,
}

impl Setup {
    pub fn real(state: PathBuf) -> Result<Self> {
        let env: Vec<_> = std::env::vars_os().collect();
        let path = env.iter().find(|(name, _)| name == "PATH");
        // As the daemon takes it: with a slash at the end, the system would follow a symlink.
        let state = std::path::absolute(state)?.components().collect();
        Ok(Self {
            state,
            home: std::env::home_dir().filter(|home| home.is_absolute()),
            jack: path.and_then(|(_, path)| find_jack_in(path)),
            env,
            sw_vers: "/usr/bin/sw_vers".into(),
            fdesetup: "/usr/bin/fdesetup".into(),
            pmset: "/usr/bin/pmset".into(),
            launchctl: "/bin/launchctl".into(),
            plutil: "/usr/bin/plutil".into(),
            label: LABEL.into(),
            agents: Agent::real_folder().context("cannot look for the launchd agent")?,
            ssh: (Ipv4Addr::LOCALHOST, 22).into(),
            ssh_file: "/etc/ssh/sshd_config.d/050-jack-pilot.conf".into(),
            interfaces: this_machine(),
            limit: LIMIT,
        })
    }
}

#[derive(Debug, Serialize)]
pub struct Report {
    pub version: u32,
    /// In the order in which they are best dealt with.
    pub checks: Vec<Check>,
}

pub fn report(setup: &mut Setup) -> Report {
    let config = state::peek_config(&setup.state).ok();
    let config = config.as_ref();
    let daemon = admin::daemon_status(&setup.state, setup.limit);
    let key = checks::key(&setup.state);
    let ready = key.state == Outcome::Ok;
    let present = (setup.interfaces)();
    let checks = vec![
        checks::macos(setup),
        checks::jack(setup),
        checks::model_settings(&setup.env, &setup.state),
        key,
        checks::projects(config, &setup.state, setup.home.as_deref()),
        checks::daemon(setup, daemon.is_some()),
        checks::listening(daemon, ready),
        checks::devices(&setup.state),
        checks::push(config, &setup.state, setup.limit),
        checks::filevault(setup),
        checks::vpn(
            config.map(|c| &c.listen),
            &setup.state,
            present.ok().as_deref(),
        ),
        checks::remote_login(setup),
        checks::sleep(setup),
    ];
    Report {
        version: VERSION,
        checks,
    }
}

impl Report {
    pub fn json(&self) -> serde_json::Result<String> {
        serde_json::to_string_pretty(self)
    }

    /// One block per check. The state is a word, so no colour is needed.
    pub fn text(&self) -> String {
        let blocks = self.checks.iter().map(|check| {
            let state = match check.state {
                Outcome::Ok => "ok",
                Outcome::Attention => "needs attention",
                Outcome::NotNeeded => "not needed",
            };
            let mut block = format!("{}: {state}\n  {}\n", check.title, check.text);
            if let Some(next) = &check.next {
                block += &format!("  Next: {next}\n");
            }
            block
        });
        blocks.collect::<Vec<_>>().join("\n")
    }
}
