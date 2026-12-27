use std::path::Path;
use std::process::Command;

use super::{said, About, Check};
use crate::doctor::Setup;

pub(crate) fn filevault(setup: &Setup) -> Check {
    let about = About("filevault", "FileVault");
    let status = said(filevault_command(&setup.fdesetup), setup.limit);
    match filevault_is_on(status.as_deref()) {
        Some(true) => about.ok(
            "FileVault is on, so after a restart nothing runs until the disk is unlocked and you log in.",
        ),
        Some(false) => about.attention(
            "FileVault is off, so the disk with the daemon's key is not encrypted.",
            "Turn it on in System Settings > Privacy & Security (needs administrator rights).",
        ),
        None => about.unknown("See FileVault in System Settings > Privacy & Security."),
    }
}

pub(crate) fn filevault_command(fdesetup: &Path) -> Command {
    let mut command = Command::new(fdesetup);
    command.arg("status");
    command
}

/// By what [`filevault_command`] printed, which is `None` if it failed. `None` if that doesn't tell.
pub(crate) fn filevault_is_on(status: Option<&str>) -> Option<bool> {
    let status = status?;
    let on = status.starts_with("FileVault is On");
    (on || status.starts_with("FileVault is Off")).then_some(on)
}
