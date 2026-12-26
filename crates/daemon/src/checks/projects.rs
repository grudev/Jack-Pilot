use std::path::Path;

use super::{About, Check};
use crate::admin::printable;
use crate::session::{find_projects, is_trusted};
use crate::state::Config;

/// Folders by the names that a phone gets, never by their paths.
pub(crate) fn projects(config: Option<&Config>, home: Option<&Path>) -> Check {
    let about = About("projects", "Project folders");
    let (Some(config), Some(home)) = (config, home) else {
        return about.unknown("Correct config.json in the state folder.");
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
    let (trusted, untrusted): (Vec<_>, Vec<_>) = found
        .into_iter()
        .partition(|(_, path)| is_trusted(path, home));
    let names = |all: Vec<(String, _)>| all.into_iter().map(|(name, _)| name).collect::<Vec<_>>();
    let listed = match count {
        1 => "1 project folder is listed".into(),
        n => format!("{n} project folders are listed"),
    };
    if missing.is_empty() && untrusted.is_empty() {
        return about.ok(format!("{listed}: {}.", names(trusted).join(", ")));
    }
    let mut text = listed;
    let mut next = Vec::new();
    if !missing.is_empty() {
        text += &format!("; missing: {}", missing.join(", "));
        next.push("Bring the missing folders back or take them out of config.json.");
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
