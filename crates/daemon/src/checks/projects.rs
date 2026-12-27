use std::path::{Path, PathBuf};

use super::{About, Check};
use crate::admin::printable;
use crate::session::{find_projects, holds_home, is_trusted, name_for_jack, named_jack_config};
use crate::state::Config;

/// Folders by the names that a phone gets, never by their paths.
pub(crate) fn projects(config: Option<&Config>, state: &Path, home: Option<&Path>) -> Check {
    let about = About("projects", "Project folders");
    let Some(config) = config else {
        return about.no_config(state);
    };
    let no_home = "Set HOME to your home folder, and run this again.";
    let Some(home) = home else {
        return about.unknown(no_home);
    };
    if config.projects.is_empty() {
        return about.attention(
            "No project folder is listed, so no session can start.",
            "Run `jack-pilot setup` and choose the folders.",
        );
    }
    let (found, missing) = find_projects(&config.projects, Some(home));
    let count = found.len() + missing.len();
    let missing: Vec<_> = missing.iter().map(|(path, _)| last_part(path)).collect();
    // Such a folder is not asked about trust: nobody may be advised to give it.
    let (mut too_high, mut usable) = (Vec::new(), Vec::new());
    for (name, path) in found {
        match holds_home(&path, home) {
            Ok(true) => too_high.push((name, path)),
            Ok(false) => usable.push((name, path)),
            Err(_) => return about.unknown(no_home),
        }
    }
    let (trusted, untrusted): (Vec<_>, Vec<_>) = usable
        .into_iter()
        .partition(|(_, path)| is_trusted(path, home));
    let names = |all: Vec<(String, _)>| all.into_iter().map(|(name, _)| name).collect::<Vec<_>>();
    let listed = match count {
        1 => "1 project folder is listed".into(),
        n => format!("{n} project folders are listed"),
    };
    // Its list was read here, and it can be another one than the daemon's.
    let elsewhere = match named_jack_config() {
        Some(_) => {
            " What Jack trusts was read from JACK_CONFIG_DIR, which is set here. A daemon that starts at login \
             does not use that variable."
        }
        None => "",
    };
    if missing.is_empty() && too_high.is_empty() && untrusted.is_empty() {
        let names = names(trusted).join(", ");
        return about.ok(format!("{listed}: {names}.{elsewhere}"));
    }
    let mut text = listed;
    let mut next = Vec::new();
    if !missing.is_empty() {
        text += &format!("; missing: {}", missing.join(", "));
        next.push(
            "Bring the missing folders back, or take them out of the list with `jack-pilot setup`.",
        );
    }
    if !too_high.is_empty() {
        let names = names(too_high).join(", ");
        text += &format!("; cannot be a project, being the home folder or above it: {names}");
        next.push("With `jack-pilot setup`, list the project folders inside it instead.");
    }
    if !untrusted.is_empty() {
        // Jack would write down the other path of such a folder, so trust does not help there.
        let second_path =
            |(_, path): &(String, PathBuf)| name_for_jack(path).is_ok_and(|n| n != *path);
        let (second, plain): (Vec<_>, Vec<_>) = untrusted.iter().partition(|one| second_path(one));
        if !plain.is_empty() {
            next.push("Start `jack` once in each folder that it does not trust, and trust it, or let `jack-pilot setup` do it.");
        }
        if !second.is_empty() {
            next.push("Jack knows a folder of the list only by another path: `jack-pilot setup` says which one to list.");
        }
        text += &format!("; not trusted by Jack: {}", names(untrusted).join(", "));
    }
    about.attention(format!("{text}.{elsewhere}"), next.join(" "))
}

/// What a folder that is not there is called.
fn last_part(path: &Path) -> String {
    // Below `/Users` the last part is somebody's name.
    if path.parent() == Some(Path::new("/Users")) {
        return "a home folder".into();
    }
    let name = path.file_name().unwrap_or_default();
    printable(&name.to_string_lossy())
}
