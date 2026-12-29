//! The last step: pairs a device and sends it a test message and a test notification, to show that all of it
//! works.
//!
//! The pairing is the one of `jack-pilot pair`, with the same questions. Its code goes to the terminal and
//! doesn't come through here. A test that fails is no error of the setup: the device is paired and stays so,
//! and the test can be sent again without another pairing.

use std::time::Duration;

use anyhow::{bail, Context, Result};
use jack_pilot_proto::Fingerprint;
use serde::de::IgnoredAny;
use serde::Deserialize;

use super::place::state_option;
use super::{tell, Change, Found, Place, Plan, Step, Thing, Undo, Value};
use crate::admin::{self, Listed, Reply};
use crate::cli::quoted;
use crate::control::{Test, Tested};
use crate::{devices, state};

/// In the record, with the number that the device got. It stays the same from version to version.
const DEVICE: &str = "paired device";

/// For the daemon to say which devices are paired.
const LOOK_TIME: Duration = Duration::from_secs(5);

pub struct PairDevice {
    /// For the device to connect, so long that somebody can open an app or start a program.
    connect: Duration,
    /// And then to confirm.
    answer: Duration,
    /// What this run has paired, and as which thing.
    paired: Option<(Thing, Fingerprint)>,
    all_confirmed: bool,
}

impl Default for PairDevice {
    fn default() -> Self {
        Self::pretend(Duration::from_secs(60), Duration::from_secs(15))
    }
}

impl PairDevice {
    /// For tests: with other times.
    pub fn pretend(connect: Duration, answer: Duration) -> Self {
        Self {
            connect,
            answer,
            paired: None,
            all_confirmed: false,
        }
    }

    /// Until the device has confirmed both, or the person has enough.
    fn try_out(&mut self, place: &mut Place, device: &Fingerprint) -> Result<()> {
        let mut open = vec![Test::Message, Test::Notification];
        loop {
            tell(
                place,
                &format!(
                    "\nNow the test. The device has to be connected for it: open the app there, or run \
                     `jack-pilot-client listen` if it is a computer. The setup waits up to {} seconds.",
                    self.connect.as_secs()
                ),
            )?;
            let mut failed = Vec::new();
            let mut reachable = true;
            for test in open {
                if !reachable {
                    tell(
                        place,
                        &format!("{}: not sent, for the same reason.", name(test)),
                    )?;
                    failed.push(test);
                    continue;
                }
                let (line, tested) = self.send(place, device, test)?;
                tell(place, &format!("{}: {line}", name(test)))?;
                if tested != Some(Tested::Confirmed) {
                    failed.push(test);
                }
                // One that is there and doesn't answer may know the other one.
                reachable = matches!(tested, Some(Tested::Confirmed | Tested::NoAnswer));
            }
            self.all_confirmed = failed.is_empty();
            if self.all_confirmed {
                return Ok(());
            }
            open = failed;
            if !place.ask_yes("Try again? The device stays paired either way.")? {
                return Ok(());
            }
        }
    }

    /// What to say about it, and how it ended if it could be sent.
    fn send(
        &self,
        place: &mut Place,
        device: &Fingerprint,
        test: Test,
    ) -> Result<(String, Option<Tested>)> {
        let state = &place.folders.state;
        let (tested, seen) = match admin::send_test(state, *device, test, self.connect, self.answer)
        {
            Ok(Reply::Tested { tested, seen }) => (tested, seen),
            Ok(Reply::Unknown) => bail!("the device is not paired any more"),
            Ok(Reply::Failed { reason }) => {
                return Ok((format!("not sent. The daemon says: {reason}."), None))
            }
            Ok(_) => return Ok(("the daemon gave an answer that does not fit.".into(), None)),
            Err(_) => return Ok((
                "not confirmed, because the daemon does not answer. `jack-pilot doctor` says more."
                    .into(),
                None,
            )),
        };
        let line = match tested {
            Tested::Confirmed => "the device has confirmed it.",
            Tested::NotConnected if seen => {
                "not sent, because the device is not connected now. It was connected before, so look whether \
                 the app is open there and the device has a network."
            }
            Tested::NotConnected => {
                "not sent, because the device has never connected since it was paired. It has to be in the same \
                 network as this Mac, or in the same VPN, and the app has to be open."
            }
            Tested::WentAway => {
                "not confirmed. The device was connected and went away before it answered."
            }
            Tested::NoAnswer => {
                "not confirmed. The device is connected, but it did not answer. An older app does not know \
                 the test. A phone does not confirm a notification while Android's settings do not allow \
                 the app to show any."
            }
        };
        Ok((line.into(), Some(tested)))
    }
}

impl Step for PairDevice {
    fn id(&self) -> &'static str {
        "pair"
    }

    fn title(&self) -> &'static str {
        "Pair a device and test it"
    }

    fn check(&mut self, _place: &mut Place) -> Result<Found> {
        // Also if a device is paired: then `plan` offers to pair another one or to send the test again.
        Ok(Found::ToDo)
    }

    fn explain(&self) -> String {
        "A device can only connect to this Mac after it was paired here. This step shows a code for it, \
         as `jack-pilot pair` does, and asks you before the device is trusted. Then it sends the device a test \
         message and a test notification, to see that they arrive."
            .into()
    }

    fn plan(&mut self, place: &mut Place) -> Result<Plan> {
        let options = state_option(&place.folders);
        let Some(devices) = admin::daemon_devices(&place.folders.state, LOOK_TIME) else {
            return Ok(Plan::Skip(format!(
                "No daemon answers, and only a running one can pair or test a device. Start it with \
                 `jack-pilot run{options}` in another window, or let the setup install it, and run the setup \
                 again."
            )));
        };
        if !devices.is_empty() {
            let many = match devices.len() {
                1 => "1 device is paired.".into(),
                n => format!("{n} devices are paired."),
            };
            tell(place, &format!("Already right: {many}"))?;
            let mut choices = vec!["Pair another device".to_string()];
            choices.extend(
                devices
                    .iter()
                    .map(|d| format!("Send the test to {}", shown(d))),
            );
            match place.choose("You can still do one of these:", &choices)? {
                None => return Ok(Plan::Skip(many)),
                Some(0) => {}
                Some(n) => {
                    self.try_out(place, &devices[n - 1].fingerprint)?;
                    return Ok(Plan::Skip(
                        if self.all_confirmed {
                            "The device was paired already, and it has confirmed the test."
                        } else {
                            "The device was paired already, but it has not confirmed the whole test."
                        }
                        .into(),
                    ));
                }
            }
        }
        let thing = Thing::named(&format!("{DEVICE} {}", devices.len() + 1));
        Ok(Plan::Changes(vec![(thing, Value::flag(true))]))
    }

    fn look(&mut self, place: &mut Place, thing: &Thing) -> Result<Value> {
        let number = thing.name.strip_prefix(DEVICE).map(str::trim);
        let number: usize = number
            .and_then(|number| number.parse().ok())
            .with_context(|| format!("this step does not know {}", thing.shown()))?;
        // The device that answered can have been paired before, and then there is not one more.
        let now = matches!(&self.paired, Some((paired, _)) if paired == thing);
        Ok(Value::flag(now || count(place)? >= number))
    }

    fn make(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        let device = place.pair()?;
        self.paired = Some((change.thing.clone(), device));
        Ok(())
    }

    fn before_undo(&mut self, place: &mut Place, _change: &Change) -> Result<Undo> {
        let options = state_option(&place.folders);
        Ok(Undo::Stay(format!(
            "It can still connect. `jack-pilot devices{options}` lists the paired devices, and \
             `jack-pilot revoke <name>{options}` removes one."
        )))
    }

    fn always_stays(&self) -> bool {
        true
    }

    fn undo(&mut self, _place: &mut Place, _change: &Change) -> Result<()> {
        bail!("the setup does not remove a paired device")
    }

    fn verify(&mut self, place: &mut Place) -> Result<()> {
        // Without one, somebody else has paired a device in the moment before this step would have done it.
        let Some((_, device)) = self.paired else {
            return Ok(());
        };
        self.try_out(place, &device)
    }

    fn done(&self) -> &'static str {
        if self.all_confirmed {
            "Done and checked."
        } else {
            "The device is paired, but the test is not confirmed. Run the setup again to repeat it."
        }
    }
}

fn name(test: Test) -> &'static str {
    match test {
        Test::Message => "Test message",
        Test::Notification => "Test notification",
    }
}

fn shown(device: &Listed) -> String {
    format!("{} ({})", quoted(&device.name), device.fingerprint.short())
}

/// How many devices are paired, also if no daemon runs.
fn count(place: &Place) -> Result<usize> {
    #[derive(Deserialize)]
    struct Stored {
        devices: Vec<IgnoredAny>,
    }
    let stored = state::peek::<Stored>(&place.folders.state, devices::FILE)?;
    Ok(stored.map_or(0, |stored| stored.devices.len()))
}
