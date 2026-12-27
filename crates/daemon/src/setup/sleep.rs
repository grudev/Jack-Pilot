//! Sleep: keeps the Mac awake while it is on power, for people who need to reach it when they are away.

use std::time::Duration;

use anyhow::{ensure, Context, Result};

use super::{Change, Found, Place, Plan, Step, Thing, Value};
use crate::checks::{minutes_until_sleep, sleep_command, ON_BATTERY, ON_POWER};

/// In the record. It stays the same from version to version.
const MINUTES: &str = "minutes until the Mac sleeps on power, with 0 for never";
/// For `pmset`, which only reads then.
const LIMIT: Duration = Duration::from_secs(5);

pub struct Sleep;

impl Step for Sleep {
    fn id(&self) -> &'static str {
        "sleep"
    }

    fn title(&self) -> &'static str {
        "Sleep"
    }

    /// Reads nothing yet: that is only for people who said that they are away, and the frame asks later.
    fn check(&mut self, _: &mut Place) -> Result<Found> {
        Ok(Found::ToDo)
    }

    fn explain(&self) -> String {
        "No phone reaches a Mac that sleeps. This step keeps it from going to sleep by itself while it is on \
         power. The screen can still turn off, nothing changes on battery, and closing the lid can still put \
         the Mac to sleep."
            .into()
    }

    fn only_for_remote_access(&self) -> bool {
        true
    }

    fn plan(&mut self, place: &mut Place) -> Result<Plan> {
        if read(place)?.on_power == 0 {
            let right = "This is right already: on power, the Mac does not go to sleep by itself.";
            return Ok(Plan::Skip(right.into()));
        }
        Ok(Plan::Changes(vec![(
            Thing::named(MINUTES),
            Value::number(0),
        )]))
    }

    fn look(&mut self, place: &mut Place, _: &Thing) -> Result<Value> {
        Ok(Value::number(read(place)?.on_power.into()))
    }

    fn make(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        set(place, &change.after)
    }

    fn undo(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        set(place, &change.before)
    }

    fn verify(&mut self, place: &mut Place) -> Result<()> {
        ensure!(
            read(place)?.on_power == 0,
            "the Mac still goes to sleep by itself on power"
        );
        Ok(())
    }
}

/// The minutes until the Mac sleeps, 0 for never.
struct Minutes {
    on_power: u32,
    /// `None` for a Mac without one.
    on_battery: Option<u32>,
}

fn read(place: &mut Place) -> Result<Minutes> {
    let out = place.run(sleep_command(&place.programs.pmset), LIMIT)?;
    let said = String::from_utf8_lossy(&out.stdout);
    let on_power = minutes_until_sleep(&said, ON_POWER).filter(|_| out.status.success());
    Ok(Minutes {
        on_power: on_power
            .context("`pmset -g custom` does not say when this Mac goes to sleep on power")?,
        on_battery: minutes_until_sleep(&said, ON_BATTERY),
    })
}

fn set(place: &mut Place, minutes: &Value) -> Result<()> {
    let minutes = minutes.as_number().and_then(|n| u32::try_from(n).ok());
    let minutes = minutes.context("not a number of minutes")?.to_string();
    let before = read(place)?.on_battery;
    let pmset = place.programs.pmset.clone();
    // `-c` is for power only.
    place.sudo(&pmset, &["-c", "sleep", &minutes])?;
    ensure!(
        read(place)?.on_battery == before,
        "the time until the Mac sleeps on battery has changed too, and that was not intended. See \
         `pmset -g custom`"
    );
    Ok(())
}
