use std::ffi::OsString;
use std::path::Path;

use super::{said, About, Check};
use crate::doctor::Setup;
use crate::jack::{launch, version};

pub(crate) fn jack(setup: &Setup) -> Check {
    let about = About("jack", "Jack");
    let Some(jack) = &setup.jack else {
        return about.attention(
            "There is no program `jack` in the PATH.",
            "Install Jack, or add the folder of `jack` to PATH.",
        );
    };
    let printed = said(launch::version_command(jack), setup.limit);
    let line = printed.as_deref().and_then(|text| text.lines().next());
    match line.filter(|line| !line.trim().is_empty()) {
        // Without the home folder before it is cut short, which would leave a part of the path.
        Some(line) => about.ok(format!(
            "Found {}.",
            version::shown(&without_home(line, setup.home.as_deref()))
        )),
        None => about.unknown("Run `jack --version` and see what it says."),
    }
}

/// The path of the home folder has the user's name.
fn without_home(line: &str, home: Option<&Path>) -> String {
    // Not for `/`, which is in every path.
    let home = home.filter(|home| home.parent().is_some());
    match home.and_then(Path::to_str) {
        Some(home) => line.replace(home, "~"),
        None => line.into(),
    }
}

/// Only names, never a value or a part of one.
pub(crate) fn model_settings(env: &[(OsString, OsString)]) -> Check {
    let about = About("model_settings", "Model settings");
    let missing = launch::missing_model_settings(env);
    if missing.is_empty() {
        return about.ok(
            "JACK_BASE_URL and JACK_MODEL are set here, but a daemon that starts at login does not get \
             them from your shell.",
        );
    }
    let missing = missing.join(" and ");
    about.attention(
        format!(
            "Missing here: {missing}; a daemon that starts at login does not get them from your shell \
             either."
        ),
        format!("Set {missing} where you start the daemon."),
    )
}
