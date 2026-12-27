//! SSH: keys only, and only from the addresses that were chosen. Not built yet.

use anyhow::{bail, Result};

use super::{Change, Found, Place, Plan, Step, Thing, Value};

pub struct Ssh;

/// The confirmation that the SSH step will need. Not built yet.
pub fn confirm(_: &mut Place) -> Result<()> {
    bail!("this version does not set up SSH yet")
}

impl Step for Ssh {
    fn id(&self) -> &'static str {
        "ssh"
    }

    fn title(&self) -> &'static str {
        "SSH"
    }

    fn check(&mut self, _: &mut Place) -> Result<Found> {
        let line = "This version does not set up SSH yet.";
        Ok(Found::NotNeeded(line.into()))
    }

    fn explain(&self) -> String {
        String::new()
    }

    fn plan(&mut self, _: &mut Place) -> Result<Plan> {
        Ok(Plan::Changes(Vec::new()))
    }

    fn look(&mut self, _: &mut Place, _: &Thing) -> Result<Value> {
        bail!("this version does not set up SSH yet")
    }

    fn make(&mut self, _: &mut Place, _: &Change) -> Result<()> {
        bail!("this version does not set up SSH yet")
    }

    fn undo(&mut self, _: &mut Place, _: &Change) -> Result<()> {
        bail!("this version does not set up SSH yet")
    }

    fn verify(&mut self, _: &mut Place) -> Result<()> {
        Ok(())
    }
}
