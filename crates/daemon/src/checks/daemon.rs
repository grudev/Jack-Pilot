//! The daemon, as launchd and its socket tell it.

use std::net::SocketAddr;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::process::Command;

use super::{said, About, Check};
use crate::doctor::Setup;
use crate::service::launchd::{Agent, Status};

const START: &str = "Start it with `jack-pilot run` (with the same --state, if you use one).";

pub(crate) fn daemon(setup: &Setup, answers: bool) -> Check {
    let about = About("daemon", "Daemon");
    let agent = Agent::named(
        &setup.label,
        setup.agents.clone(),
        setup.launchctl.clone(),
        setup.plutil.clone(),
    );
    let status = agent.status_with(setup.limit);
    // launchd has one daemon for this label, which may be of another state folder than the one looked at.
    let ours = match status {
        Ok(Status::NotInstalled) | Err(_) => None,
        Ok(_) => launchd_uses(setup),
    };
    match (answers, status) {
        (true, Ok(Status::Running { .. })) => match ours {
            Some(true) => about.ok("The daemon answers, and launchd runs it."),
            Some(false) => about.ok(
                "The daemon answers; it was started by hand, which is fine, and launchd runs one for \
                 another state folder.",
            ),
            None => about.ok("The daemon answers; whether launchd runs it could not be checked."),
        },
        (true, Ok(Status::Unknown) | Err(_)) => {
            about.ok("The daemon answers; whether launchd runs it could not be checked.")
        }
        (true, Ok(_)) => about.ok("The daemon answers; it was started by hand, which is fine."),
        (false, Ok(status)) if status != Status::NotInstalled && ours != Some(true) => {
            let text = match ours {
                Some(_) => {
                    "No daemon answers for this state folder; the one that is installed for launchd uses \
                     another."
                }
                None => {
                    "No daemon answers for this state folder, and which folder the daemon of launchd uses \
                     could not be checked."
                }
            };
            about.attention(text, START)
        }
        (false, Ok(Status::Running { .. })) => about.attention(
            "launchd runs a daemon, but none answers for this state folder.",
            "Look at daemon.log in its state folder.",
        ),
        (false, Ok(Status::NotRunning { .. })) => about.attention(
            "launchd knows the daemon, but it does not run.",
            "Run `jack-pilot setup`, which starts it. If it ends again, look at daemon.log in the state folder.",
        ),
        (false, Ok(Status::Unknown)) => about.attention(
            "No daemon answers, and whether launchd runs it could not be checked.",
            "Look at daemon.log in the state folder.",
        ),
        (false, Ok(Status::NotLoaded)) => about.attention(
            "The daemon is installed for launchd but not loaded.",
            "Run `jack-pilot setup`, which starts it, or log in again.",
        ),
        (false, Ok(Status::NotInstalled)) => about.attention(
            "No daemon runs.",
            "Run `jack-pilot setup`, which installs it so that it starts at login. Or start it by hand with \
             `jack-pilot run` (with the same --state, if you use one).",
        ),
        (false, Err(_)) => about.attention(
            "No daemon answers, and whether launchd has one could not be checked.",
            START,
        ),
    }
}

/// Whether the daemon that is installed for launchd uses the state folder. `None` if its plist does not
/// say. Not with [`Agent::installed`], which would wait much longer for `plutil`.
fn launchd_uses(setup: &Setup) -> Option<bool> {
    let mut command = Command::new(&setup.plutil);
    command
        .args(["-extract", "ProgramArguments.3", "raw", "-o", "-"])
        .arg(setup.agents.join(format!("{}.plist", setup.label)));
    let out = said(command, setup.limit)?;
    let folder = Path::new(out.strip_suffix('\n').unwrap_or(&out));
    // launchd would take a relative one from another folder than this program's.
    folder
        .is_absolute()
        .then(|| same_folder(folder, &setup.state))
}

/// As [`crate::state::State`] sees them: a slash at the end means nothing, and a link in the place of the
/// folder is not the folder.
fn same_folder(one: &Path, other: &Path) -> bool {
    let plain = |path: &Path| path.components().collect::<PathBuf>();
    let identity = |path: &Path| {
        let found = std::fs::symlink_metadata(plain(path)).ok();
        let found = found.filter(|meta| meta.is_dir());
        found.map(|meta| (meta.dev(), meta.ino()))
    };
    plain(one) == plain(other) || identity(one).is_some_and(|one| identity(other) == Some(one))
}

/// `daemon` is what [`crate::admin::daemon_status`] said, and `ready` whether there is a key, so that the
/// setup is there but for a daemon.
pub(crate) fn listening(daemon: Option<Option<Vec<SocketAddr>>>, ready: bool) -> Check {
    let about = About("listening", "Listening addresses");
    match daemon {
        Some(Some(addrs)) if addrs.is_empty() => about.attention(
            "The daemon listens on no address yet.",
            "Connect to a network, or correct `listen` in config.json.",
        ),
        Some(Some(addrs)) => {
            let addrs: Vec<_> = addrs.iter().map(ToString::to_string).collect();
            about.ok(format!("The daemon listens on {}.", addrs.join(", ")))
        }
        Some(None) => {
            about.unknown("Start the daemon again, so that it is as new as this program.")
        }
        None if ready => about.attention("Nothing listens, because no daemon answers.", START),
        None => about.not_needed("Nothing listens before the daemon is set up."),
    }
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{symlink, PermissionsExt};
    use std::time::Duration;

    use super::*;
    use crate::checks::Outcome;

    fn script(path: &Path, body: &str) {
        std::fs::write(path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(path, Permissions::from_mode(0o755)).unwrap();
    }

    #[test]
    fn doctor_says_whose_daemon_launchd_runs() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let (usual, other) = (root.join("usual"), root.join("other"));
        for folder in [&usual, &other] {
            std::fs::create_dir(folder).unwrap();
        }
        symlink(&root, root.join("way")).unwrap();
        symlink(&usual, root.join("link")).unwrap();
        let mut setup = Setup::real(usual.clone()).unwrap();
        setup.agents = root.clone();
        setup.launchctl = root.join("launchctl");
        setup.limit = Duration::from_secs(30);
        let plist = root.join(format!("{}.plist", setup.label));
        let installed = |state: &Path| {
            let (launchctl, plutil) = (setup.launchctl.clone(), setup.plutil.clone());
            let mut agent = Agent::named(&setup.label, root.clone(), launchctl, plutil);
            agent.program = "/usr/local/bin/jack-pilot".into();
            agent.state = state.into();
            std::fs::write(root.join("jack"), "").unwrap();
            std::fs::set_permissions(root.join("jack"), Permissions::from_mode(0o755)).unwrap();
            agent.path = root.clone().into();
            std::fs::write(&plist, agent.plist().unwrap()).unwrap();
        };
        let running = "printf '\\tpid = 4242\\n'";
        script(&setup.launchctl, running);

        // The same folder, also by another way to it.
        for state in [usual.clone(), root.join("way/usual/")] {
            installed(&state);
            let found = daemon(&setup, true);
            assert_eq!(found.text, "The daemon answers, and launchd runs it.");
            let found = daemon(&setup, false);
            assert!(found.text.starts_with("launchd runs a daemon"), "{found:?}");

            // It runs, but the number cannot be read: neither "it runs" nor "it does not" would be known.
            script(
                &setup.launchctl,
                "printf '\\tstate = running\\n\\tpid = ?\\n'",
            );
            for answers in [true, false] {
                let found = daemon(&setup, answers);
                assert!(
                    found
                        .text
                        .contains("whether launchd runs it could not be checked"),
                    "{found:?}"
                );
            }
            // It knows the agent and runs nothing, or it doesn't know it.
            for launchd in ["printf '\\tstate = not running\\n'", "exit 113"] {
                script(&setup.launchctl, launchd);
                let found = daemon(&setup, false);
                assert_eq!(found.state, Outcome::Attention);
                let next = found.next.unwrap();
                assert!(
                    next.starts_with("Run `jack-pilot setup`, which starts it"),
                    "{next}"
                );
            }
            script(&setup.launchctl, running);
        }

        // Another folder, and a link in the place of this one, which no daemon takes.
        for state in [other, root.join("link")] {
            installed(&state);
            let found = daemon(&setup, true);
            assert_eq!(found.state, Outcome::Ok);
            assert!(found.text.contains("started by hand"), "{found:?}");
            assert!(found.text.contains("another state folder"), "{found:?}");
            for launchd in [running, "true", "exit 113"] {
                script(&setup.launchctl, launchd);
                let found = daemon(&setup, false);
                assert_eq!(found.state, Outcome::Attention);
                assert!(found.text.ends_with("uses another."), "{found:?}");
                assert_eq!(found.next.as_deref(), Some(START));
            }
            script(&setup.launchctl, running);
        }

        // A plist that says nothing, and none at all.
        for damaged in [true, false] {
            if damaged {
                std::fs::write(&plist, "no plist").unwrap();
            } else {
                std::fs::remove_file(&plist).unwrap();
            }
            for answers in [true, false] {
                let found = daemon(&setup, answers);
                assert!(found.text.contains("could not be checked"), "{found:?}");
            }
        }

        // `plutil` gets the same short time as the other programs.
        installed(&usual);
        setup.plutil = root.join("hangs");
        script(&setup.plutil, "exec /bin/sleep 1000");
        setup.limit = Duration::from_secs(1);
        let (done, ended) = std::sync::mpsc::channel();
        std::thread::spawn(move || done.send(daemon(&setup, true)));
        let found = ended.recv_timeout(Duration::from_secs(20)).expect("no end");
        assert!(found.text.contains("could not be checked"), "{found:?}");
    }
}
