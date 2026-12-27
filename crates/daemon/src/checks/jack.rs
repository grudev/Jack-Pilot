use std::ffi::OsString;
use std::path::Path;

use super::{key, said, About, Check};
use crate::doctor::Setup;
use crate::jack::{launch, version};
use crate::model;

const SETUP_KEEPS_THEM: &str =
    "Set JACK_BASE_URL and JACK_MODEL in a terminal, and run `jack-pilot setup` there, which can keep them \
     for the daemon.";
const SETUP_WRITES_IT: &str =
    "set JACK_BASE_URL and JACK_MODEL in a terminal, and run `jack-pilot setup` there.";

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

/// Only names, never a value or a part of one. `model.json` is loaded as the daemon does it, and what is in it
/// is dropped here.
pub(crate) fn model_settings(env: &[(OsString, OsString)], state: &Path) -> Check {
    let about = About("model_settings", "Model settings");
    let missing = launch::missing_model_settings(env).join(" and ");
    // The errors have the path of the state folder.
    if model::is_there(state).is_err() {
        return match key::is_private(state) {
            Ok(true) => about.attention(
                "model.json is not a file of yours that only you can use, so the daemon uses nothing of it.",
                "Make model.json a file of your own, not a link and with no second name, with `chmod 600` \
                 and no access list, and start the daemon again.",
            ),
            Ok(false) => key::open_folder(about),
            // Then nobody knows whether there is such a file.
            Err(_) => about.unknown("Look at the state folder with `ls -ld`."),
        };
    }
    match model::load(state).map(|kept| kept.map(|kept| kept.lacks())) {
        Ok(Some(lacks)) if lacks.is_empty() => about.ok(
            "There is a file with model settings that the daemon can use, also one that starts at login. A \
             running daemon reads it only at its start.",
        ),
        Ok(Some(lacks)) => about.attention(
            format!(
                "model.json has no {}, so a daemon that starts at login can't start a session.",
                lacks.join(" and no ")
            ),
            SETUP_KEEPS_THEM,
        ),
        Ok(None) if missing.is_empty() => about.ok(
            "JACK_BASE_URL and JACK_MODEL are set here, but a daemon that starts at login does not get \
             them from your shell. `jack-pilot setup` can keep them for it.",
        ),
        Ok(None) => about.attention(
            format!(
                "Missing here: {missing}; a daemon that starts at login does not get them from your shell \
                 either."
            ),
            SETUP_KEEPS_THEM,
        ),
        Err(e) if e.is::<model::UnknownFormat>() => about.attention(
            "model.json has a format that this version of jack-pilot does not know, so a daemon of this \
             version uses nothing of it.",
            format!("Use the version that wrote it. Or let this one write it anew: {SETUP_WRITES_IT}"),
        ),
        Err(_) => about.attention(
            "model.json is damaged, so the daemon uses nothing of it.",
            format!(
                "Correct model.json and start the daemon again, which reads it only at its start. Or let it be \
                 written anew: {SETUP_WRITES_IT}"
            ),
        ),
    }
}
