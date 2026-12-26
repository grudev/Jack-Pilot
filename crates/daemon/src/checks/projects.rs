use std::path::Path;

use super::{About, Check};
use crate::admin::printable;
use crate::session::{find_projects, holds_home, is_trusted};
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
            "Add full paths to `projects` in config.json in the state folder, and start the daemon again.",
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
    if missing.is_empty() && too_high.is_empty() && untrusted.is_empty() {
        return about.ok(format!("{listed}: {}.", names(trusted).join(", ")));
    }
    let mut text = listed;
    let mut next = Vec::new();
    if !missing.is_empty() {
        text += &format!("; missing: {}", missing.join(", "));
        next.push("Bring the missing folders back or take them out of config.json.");
    }
    if !too_high.is_empty() {
        let names = names(too_high).join(", ");
        text += &format!("; cannot be a project, being the home folder or above it: {names}");
        next.push("In config.json, list the project folders inside it instead.");
    }
    if !untrusted.is_empty() {
        text += &format!("; not trusted by Jack: {}", names(untrusted).join(", "));
        next.push("Start `jack` once in each folder that it does not trust, and trust it.");
    }
    about.attention(format!("{text}."), next.join(" "))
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
