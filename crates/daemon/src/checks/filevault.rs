use std::process::Command;

use super::{said, About, Check};
use crate::doctor::Setup;

pub(crate) fn filevault(setup: &Setup) -> Check {
    let about = About("filevault", "FileVault");
    let mut command = Command::new(&setup.fdesetup);
    command.arg("status");
    match said(command, setup.limit).as_deref() {
        Some(status) if status.starts_with("FileVault is On") => about.ok(
            "FileVault is on, so after a restart nothing runs until the disk is unlocked and you log in.",
        ),
        Some(status) if status.starts_with("FileVault is Off") => about.attention(
            "FileVault is off, so the disk with the daemon's key is not encrypted.",
            "Turn it on in System Settings > Privacy & Security (needs administrator rights).",
        ),
        _ => about.unknown("See FileVault in System Settings > Privacy & Security."),
    }
}
