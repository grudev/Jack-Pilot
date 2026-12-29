//! Changing `config.json`, for every step that has a setting there.
//!
//! A daemon reads the file when it starts, and locks the state folder as long as it runs. So it has to stop
//! for a change. A step names only the part that it changes as its `Thing`, for example one address. So an
//! undo takes back that part, and what the person changed beside it stays.

use std::time::Duration;

use anyhow::{bail, ensure, Result};

use super::place::state_option;
use super::stopped::Stopped;
use super::{service, tell, Place};
use crate::admin;
use crate::service::launchd::{process_behind, Agent, Status};
use crate::state::{Config, State};

/// For a daemon that is just starting, and has the lock before it answers.
const LOOKS_FOR_ANSWER: usize = 40;
const PAUSE: Duration = Duration::from_millis(250);

/// For before the yes of the person: what it means for a daemon that runs now, or that may run.
pub(super) fn tell_what_stops(place: &mut Place) -> Result<()> {
    tell_what_stops_for(place, 1)
}

/// [`tell_what_stops`] for so many changes, each with a stop of its own: the frame writes down every change by
/// itself, and between two of them nobody would start the daemon again after an error.
pub(super) fn tell_what_stops_for(place: &mut Place, changes: usize) -> Result<()> {
    let text = match agent_here(place) {
        Ok(Some((_, Status::Running { .. }))) if changes > 1 => &format!(
            "The daemon runs now, and it has to stop for a moment for this, {changes} times: once for each \
             folder. The sessions that run now end with it. You can resume them afterwards."
        ),
        Ok(Some((_, Status::Running { .. }))) => {
            "The daemon runs now, and it has to stop for a moment for this. The sessions that run now end \
             with it. You can resume them afterwards."
        }
        // It can be clear a moment later, when `change` stops the daemon.
        Ok(Some((_, Status::Unknown))) | Err(_) => {
            "It is not clear whether the daemon runs now. If it does, it has to stop for a moment for this, \
             and the sessions that run then end with it. You can resume them afterwards."
        }
        Ok(_) => return Ok(()),
    };
    tell(place, text)
}

/// The agent whose daemon works with this state folder. The plist of one that was made by hand doesn't have to
/// name the folder. Then it is the one whose process answers there.
fn agent_here(place: &mut Place) -> Result<Option<(Agent, Status)>> {
    if let Some(found) = place.agent()? {
        return Ok(Some(found));
    }
    let Some(behind) = process_behind(&place.folders.state) else {
        return Ok(None);
    };
    let named = service::named(place);
    let status = named.status().ok();
    let same = status.filter(|s| matches!(s, Status::Running { pid } if *pid == behind));
    Ok(same.map(|status| (named, status)))
}

/// Whether nobody answers here yet, while launchd runs a daemon whose plist doesn't say where it works.
fn may_be_starting(place: &Place) -> bool {
    let runs = || matches!(service::named(place).status(), Ok(Status::Running { .. }));
    process_behind(&place.folders.state).is_none() && runs()
}

/// An agent that was told to stop.
struct Told {
    agent: Agent,
    /// Whether it did. After an error it may have stopped or not.
    stopped: bool,
    note: Stopped,
}

/// Changes `config.json` with `edit`, if the result is valid, as [`while_stopped`] does it.
pub(super) fn change(place: &mut Place, edit: impl FnOnce(&mut Config)) -> Result<()> {
    while_stopped(place, "config.json", |place, mut state| {
        set(place, &mut state, edit)
    })
}

/// The change itself, for who has stopped the daemon already.
pub(super) fn set(
    place: &mut Place,
    state: &mut State,
    edit: impl FnOnce(&mut Config),
) -> Result<()> {
    let mut config = state.config().clone();
    edit(&mut config);
    if config == *state.config() {
        return Ok(());
    }
    place.point("before the change of config.json");
    state.set_config(config)?;
    place.point("after the change of config.json");
    Ok(())
}

/// Changes a file with the name `what` that a daemon reads at its start. A daemon that launchd runs is stopped
/// for it and started again, also after an error. One that was started by hand has to be ended by the person.
pub(super) fn while_stopped(
    place: &mut Place,
    what: &str,
    change: impl FnOnce(&mut Place, State) -> Result<()>,
) -> Result<()> {
    let mut told = None;
    let changed = take(place, &mut told).and_then(|state| change(place, state));
    // The folder is not locked any more.
    let Some(Told {
        agent,
        stopped,
        note,
    }) = told
    else {
        return changed;
    };
    // Also if it may not have stopped: it does nothing to one that runs.
    let started = place.start_agent(&agent);
    note.over(place);
    match (changed, started) {
        (changed, Ok(())) => {
            let said = tell(
                place,
                if stopped {
                    "The daemon was started again."
                } else {
                    "Stopping the daemon failed. In case it stopped all the same, launchd was told to start it."
                },
            );
            changed.and(said)
        }
        (Err(why), Err(e)) if !stopped => bail!(
            "the change of {what} failed: {why:#}. The daemon may have stopped or not, and telling \
             launchd to start it failed too: {e:#}. `jack-pilot doctor` says whether it runs. If it does not, \
             log in again, or start it by hand with `jack-pilot run`"
        ),
        (changed, Err(e)) => {
            let change = match changed {
                Ok(()) => format!("{what} was changed"),
                Err(why) => format!("the change of {what} failed: {why:#}"),
            };
            bail!(
                "{change}. The daemon was stopped for it and could not be started again: {e:#}. Log in again, \
                 or start it by hand with `jack-pilot run`"
            )
        }
    }
}

/// The state folder, when no daemon uses it any more. `told` gets the agent before it is told to stop, so that
/// the caller can start it again whatever happens.
fn take(place: &mut Place, told: &mut Option<Told>) -> Result<State> {
    let mut looks = 0;
    loop {
        if let Some(state) = admin::try_open(&place.folders.state)? {
            return Ok(state);
        }
        match agent_here(place)? {
            Some((agent, Status::Running { .. } | Status::Unknown)) if told.is_none() => {
                let options = state_option(&place.folders);
                // With the command, because an undo comes here too, and running that again may start nothing.
                tell(
                    place,
                    &format!(
                        "Stopping the daemon. If you end the setup before it says that the daemon was started \
                         again, the daemon stays off until you log in again. If you run \
                         `jack-pilot setup{options}` again, it starts the daemon, or says how you can."
                    ),
                )?;
                let named = !agent.state.as_os_str().is_empty();
                let state = if named {
                    &agent.state
                } else {
                    &place.folders.state
                };
                let note = Stopped::note(place, Some(&state.clone()))?;
                let told = told.insert(Told {
                    agent,
                    stopped: false,
                    note,
                });
                place.stop_agent(&told.agent)?;
                told.stopped = true;
                told.note.has_ended(place);
            }
            None if looks < LOOKS_FOR_ANSWER && may_be_starting(place) => {
                looks += 1;
                place.wait(PAUSE);
            }
            _ => wait_for_the_other(place)?,
        }
    }
}

/// For a daemon that launchd does not run, so that only the person can end it.
pub(super) fn wait_for_the_other(place: &mut Place) -> Result<()> {
    tell(
        place,
        "Another jack-pilot uses the state folder now, probably a daemon that you started by hand. End it \
         with Ctrl-C in its window. The sessions that it runs end with it.",
    )?;
    let answer = place.ask_line("Press Enter when it has ended:")?;
    ensure!(
        answer.is_some(),
        "another jack-pilot still uses {}",
        place.folders.state.display()
    );
    Ok(())
}
