use std::path::Path;

use serde::de::IgnoredAny;
use serde::Deserialize;

use super::{About, Check};
use crate::devices::FILE;
use crate::state::peek;

/// Only how many there are: their names were chosen by strangers.
#[derive(Deserialize)]
struct Stored {
    devices: Vec<IgnoredAny>,
}

pub(crate) fn devices(state: &Path) -> Check {
    let about = About("devices", "Paired devices");
    let count = match peek::<Stored>(state, FILE) {
        Ok(stored) => stored.map_or(0, |stored| stored.devices.len()),
        Err(_) => {
            return about.attention(
                "The list of devices is damaged or open to others.",
                "Run `jack-pilot devices`, which says what is wrong with it.",
            );
        }
    };
    match count {
        0 => about.attention(
            "No device is paired.",
            "With the daemon running, run `jack-pilot pair`.",
        ),
        1 => about.ok("1 device is paired."),
        n => about.ok(format!("{n} devices are paired.")),
    }
}
