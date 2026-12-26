//! The daemon, as launchd and its socket tell it.

use std::net::SocketAddr;

use super::{About, Check};
use crate::doctor::Setup;
use crate::service::launchd::{Agent, Status};

const START: &str = "Start it with `jack-pilot run` (with the same --state, if you use one).";

pub(crate) fn daemon(setup: &Setup, answers: bool) -> Check {
    let about = About("daemon", "Daemon");
    let agent = Agent::named(&setup.label, setup.agents.clone());
    let status = agent.status_with(&setup.launchctl, setup.limit);
    match (answers, status) {
        (true, Ok(Status::Running { .. })) => about.ok("The daemon answers, and launchd runs it."),
        (true, Ok(_)) => about.ok("The daemon answers; it was started by hand, which is fine."),
        (true, Err(_)) => {
            about.ok("The daemon answers; whether launchd runs it could not be checked.")
        }
        (false, Ok(Status::Running { .. })) => about.attention(
            "launchd runs a daemon, but none answers for this state folder.",
            "Look at daemon.log in its state folder.",
        ),
        (false, Ok(Status::NotRunning { .. })) => about.attention(
            "launchd knows the daemon, but it does not run.",
            "Look at daemon.log in the state folder.",
        ),
        (false, Ok(Status::NotLoaded)) => about.attention(
            "The daemon is installed for launchd but not loaded.",
            "Log in again, or start it with `jack-pilot run`.",
        ),
        (false, Ok(Status::NotInstalled)) => about.attention("No daemon runs.", START),
        (false, Err(_)) => about.attention(
            "No daemon answers, and whether launchd has one could not be checked.",
            START,
        ),
    }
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
