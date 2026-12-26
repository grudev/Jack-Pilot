use std::process::Command;

use super::{said, About, Check};
use crate::doctor::Setup;
use crate::jack::version::shown;

/// The first macOS on which FileVault can be unlocked over SSH.
const UNLOCKS_OVER_SSH: u32 = 26;

pub(crate) fn macos(setup: &Setup) -> Check {
    let about = About("macos", "macOS version");
    let mut command = Command::new(&setup.sw_vers);
    command.arg("-productVersion");
    let version = said(command, setup.limit);
    let major = version.as_deref().and_then(major);
    let (Some(version), Some(major)) = (version, major) else {
        return about.unknown("See the version in System Settings > General > About.");
    };
    let version = shown(&version);
    if major < UNLOCKS_OVER_SSH {
        // A remark and no fault: everything else works.
        about.ok(format!(
            "macOS {version} works, but only from {UNLOCKS_OVER_SSH} on can FileVault be unlocked over SSH."
        ))
    } else {
        about.ok(format!("macOS {version}."))
    }
}

fn major(version: &str) -> Option<u32> {
    version.trim().split('.').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_number_counts() {
        assert_eq!(major("26.7.3\n"), Some(26));
        assert_eq!(major("15"), Some(15));
        assert_eq!(major("macOS"), None);
        assert_eq!(major(""), None);
    }
}
