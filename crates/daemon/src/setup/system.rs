//! The basics: macOS, Jack and disk encryption. This step only looks and changes nothing.

use std::net::Ipv4Addr;
use std::process::Command;
use std::time::Duration;

use anyhow::{bail, Result};

use super::{Change, Found, Place, Plan, Step, Thing, Value};
use crate::checks::{self, Check};
use crate::doctor;
use crate::service::launchd::LABEL;

/// For each program that is asked.
const LIMIT: Duration = Duration::from_secs(5);

#[derive(Default)]
pub struct System {
    /// What the last check found, in sentences.
    good: Vec<String>,
    /// What the person has to decide about.
    doubts: Vec<String>,
}

impl System {
    fn sort(&mut self, check: Check) {
        match check.next {
            Some(next) => self
                .doubts
                .push(format!("{}: {} {next}", check.title, check.text)),
            None => self.good.push(check.text),
        }
    }
}

impl Step for System {
    fn id(&self) -> &'static str {
        "system"
    }

    fn title(&self) -> &'static str {
        "This Mac"
    }

    fn check(&mut self, place: &mut Place) -> Result<Found> {
        *self = Self::default();
        let version = said(place, checks::version_command(&place.programs.sw_vers));
        self.sort(checks::macos_by(version.as_deref()));

        let jack = checks::jack(&for_jack(place));
        if place.programs.jack.is_none() {
            let next = jack.next.unwrap_or_default();
            return Ok(Found::Stop(format!(
                "{} Jack Pilot steers Jack, so the setup needs it first. {next}",
                jack.text
            )));
        }
        self.sort(jack);

        let status = said(place, checks::filevault_command(&place.programs.fdesetup));
        match checks::filevault_is_on(status.as_deref()) {
            Some(true) => self.good.push("FileVault is on.".into()),
            Some(false) => self.doubts.push(
                "FileVault is off, so your password does not protect the disk. Whoever gets hold of this Mac \
                 may be able to read your projects, and also the key by which your phone knows this Mac. You \
                 can turn FileVault on in System Settings > Privacy & Security (needs administrator rights)."
                    .into(),
            ),
            None => self.doubts.push(
                "Whether FileVault is on could not be read. See System Settings > Privacy & Security. Without \
                 it, whoever gets hold of this Mac may be able to read your projects and the daemon's key."
                    .into(),
            ),
        }
        if self.doubts.is_empty() {
            return Ok(Found::AlreadyRight(self.good.join(" ")));
        }
        Ok(Found::ToDo)
    }

    fn explain(&self) -> String {
        let good = self.good.join(" ");
        let texts = std::iter::once(&good).filter(|good| !good.is_empty());
        let texts: Vec<_> = texts.chain(&self.doubts).map(String::as_str).collect();
        texts.join("\n")
    }

    fn plan(&mut self, place: &mut Place) -> Result<Plan> {
        Ok(if place.ask_yes("Go on all the same?")? {
            Plan::Skip("Nothing was changed, and you go on as it is.".into())
        } else {
            Plan::Stop("Nothing was changed.".into())
        })
    }

    fn look(&mut self, _: &mut Place, _: &Thing) -> Result<Value> {
        bail!("this step changes nothing")
    }

    fn make(&mut self, _: &mut Place, _: &Change) -> Result<()> {
        bail!("this step changes nothing")
    }

    fn undo(&mut self, _: &mut Place, _: &Change) -> Result<()> {
        bail!("this step changes nothing")
    }

    fn verify(&mut self, _: &mut Place) -> Result<()> {
        Ok(())
    }
}

/// What a program printed. `None` if it could not run or failed.
fn said(place: &mut Place, command: Command) -> Option<String> {
    let out = place.run(command, LIMIT).ok()?;
    let good = out.status.success();
    good.then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// For the check of `doctor`, which only takes the program, the home folder and the time from it. The rest
/// is there because it has to be.
fn for_jack(place: &Place) -> doctor::Setup {
    let (folders, programs) = (place.folders.clone(), place.programs.clone());
    doctor::Setup {
        state: folders.state,
        home: Some(folders.home),
        env: Vec::new(),
        sw_vers: programs.sw_vers,
        fdesetup: programs.fdesetup,
        pmset: programs.pmset,
        launchctl: programs.launchctl,
        plutil: programs.plutil,
        jack: programs.jack,
        label: LABEL.into(),
        agents: folders.agents,
        ssh: (Ipv4Addr::LOCALHOST, 22).into(),
        ssh_file: folders.sshd_config_d,
        interfaces: Box::new(|| Ok(Vec::new())),
        limit: LIMIT,
    }
}
