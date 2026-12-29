//! The daemon: a launchd agent that starts it at login, the copy of the program that the agent runs, and the
//! model settings that the daemon keeps for Jack.
//!
//! The agent runs a copy in the state folder. `cargo install` writes over its own file in place, and a running
//! daemon uses its own file to guard every tool call.
//!
//! **No value of a model setting leaves this file,** except to `model.json` through `model.rs`: only names are
//! said, and the record says that there is a value and not which. The same holds for an old plist, which can
//! have a key in it.

use std::ffi::OsString;
use std::io::Read;
use std::net::{IpAddr, SocketAddr};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use jack_pilot_proto::identity::create_private_dir;
use ring::digest;

use super::place::{shown_path, state_option};
use super::stopped::{self, Stopped};
use super::{config, tell, Change, Found, LastLook, Place, Plan, Step, Thing, Undo, Value};
use crate::admin::{self, printable};
use crate::model::{self, Model};
use crate::service::launchd::{self, Agent, Status, LOG};
use crate::state;

/// The names in the record. They stay the same from version to version.
const SETTINGS: &str = "model settings for Jack";
const PROGRAM: &str = "copy of jack-pilot for launchd";
const BUILD: &str = "build of that copy";
const OLD_AGENT: &str = "copy of the launchd agent from before";
const AGENT: &str = "launchd agent";
const DAEMON: &str = "daemon of that agent";

const RUNS: &str = "runs";
const DOES_NOT_RUN: &str = "does not run";

/// In the state folder.
const BIN: &str = "bin";
const NAME: &str = "jack-pilot";
/// Old plists: this, a number and `.plist`. The highest number is the newest.
const OLD: &str = "setup-agent-";

/// For a daemon that was just started to answer.
const START_TIME: Duration = Duration::from_secs(30);
/// For one that should be running already.
const LOOK_TIME: Duration = Duration::from_secs(5);
/// For one connection to an address of this Mac.
const CONNECT_TIME: Duration = Duration::from_secs(3);
const PAUSE: Duration = Duration::from_millis(250);
/// So many looks, with [`PAUSE`] between them, until launchd has a process again after a crash.
const LOOKS_FOR_PROCESS: usize = 12;
/// The same until the daemon has noticed an address that just came.
const LOOKS_FOR_ADDRESS: usize = 40;

pub struct Service {
    /// The program to copy. `None` for the one that runs now.
    program: Option<PathBuf>,
    tmutil: PathBuf,
    /// The model settings of the terminal. Never to be shown.
    env: Vec<(OsString, OsString)>,
    /// What the person wants the daemon to keep.
    keep: Option<Model>,
}

/// What is in `model.json`.
enum Kept {
    Nothing,
    These(Model),
    /// And why.
    Unusable(String),
}

/// Where the daemon can be reached.
#[derive(Default)]
struct Reach {
    answers: Vec<SocketAddr>,
    /// The daemon says that it listens there, but nobody answers.
    silent: Vec<SocketAddr>,
    /// This Mac has them and `config.json` names them, but the daemon doesn't listen there.
    left_out: Vec<IpAddr>,
    /// `config.json` names them, but this Mac doesn't have them now.
    absent: Vec<IpAddr>,
}

impl Service {
    /// With the model settings of this terminal. They leave the environment of this process, or each program
    /// that the wizard starts would get them. Only for a process that has no second thread yet.
    pub fn from_terminal() -> Self {
        let names = || model::VARIABLES.into_iter().chain([model::PROVIDER]);
        let ours = |name: &OsString| names().any(|v| name == v);
        let env = std::env::vars_os().filter(|(name, _)| ours(name)).collect();
        for name in names() {
            std::env::remove_var(name);
        }
        Self {
            program: None,
            tmutil: state::TMUTIL.into(),
            env,
            keep: None,
        }
    }

    /// For tests: with another program to copy, another one in place of `tmutil`, and this environment.
    pub fn pretend(program: PathBuf, tmutil: PathBuf, env: Vec<(OsString, OsString)>) -> Self {
        Self {
            program: Some(program),
            tmutil,
            env,
            keep: None,
        }
    }

    /// The program to copy.
    fn source(&self) -> Result<PathBuf> {
        let program = match &self.program {
            Some(program) => program.clone(),
            None => std::env::current_exe().context("cannot find the path of this program")?,
        };
        let real = program.canonicalize();
        real.with_context(|| format!("cannot find this program, {}", program.display()))
    }

    /// What to say about a setting of this terminal that Jack knows and `model.json` doesn't.
    fn not_kept(&self) -> Option<String> {
        let set = self.env.iter().any(|(name, value)| {
            name == model::PROVIDER && !value.to_string_lossy().trim().is_empty()
        });
        set.then(|| {
            format!(
                "{} is set in this terminal, but the setup does not keep it for the daemon. If your model needs \
                 it, sessions of the daemon may fail.",
                model::PROVIDER
            )
        })
    }

    /// Asks about the model settings. `None` if nothing is to be saved.
    fn ask_for_settings(&self, place: &mut Place) -> Result<Option<Model>> {
        if let Some(not_kept) = self.not_kept() {
            tell(place, &not_kept)?;
        }
        let here = match Model::from_env(&self.env) {
            Ok(here) => here,
            Err(e) => {
                tell(
                    place,
                    &format!("The model settings of this terminal can't be kept: {e:#}."),
                )?;
                Model::default()
            }
        };
        let kept = kept(place);
        let lacks = here.lacks();
        if !lacks.is_empty() {
            if !here.names().is_empty() {
                tell(
                    place,
                    &format!(
                        "This terminal has only a part of the model settings: {}, but not {}. They belong \
                         together, so the setup keeps none of them.",
                        here.names().join(" and "),
                        lacks.join(" and ")
                    ),
                )?;
            }
            tell_how_to_set(place, &kept)?;
            return Ok(None);
        }

        let has_key = here.names().contains(&model::VARIABLES[2]);
        let question = match &kept {
            Kept::These(kept) if kept.is_same(&here) => return Ok(None),
            Kept::Nothing => "Keep the model settings of this terminal for the daemon?",
            Kept::These(_) => {
                tell(
                    place,
                    "The daemon keeps other model settings than those of this terminal. The old ones would be \
                     written over, and --undo can't bring them back.",
                )?;
                "Replace them with those of this terminal?"
            }
            Kept::Unusable(why) => {
                tell(
                    place,
                    &format!("The daemon uses nothing of the file with its model settings: {why}."),
                )?;
                "Write that file anew, with the model settings of this terminal?"
            }
        };
        tell(
            place,
            &format!(
                "A daemon that starts at login does not get the model settings of your terminal, and Jack can't \
                 reach its model without them. Set here: {}.",
                here.names().join(", ")
            ),
        )?;
        if !has_key {
            tell(
                place,
                "JACK_API_KEY is not set here, so the daemon would have no key.",
            )?;
        }
        tell(
            place,
            "The setup can keep them in a file that only this user can read:",
        )?;
        place.say(&format!("  {}", path_shown(&settings_path(place))))?;
        tell(
            place,
            &format!(
                "A session's file tools can't reach that file, but a command in Bash that you approve can still \
                 read it{}.",
                if has_key { ", and with it the key" } else { "" }
            ),
        )?;
        if place.ask_yes(question)? {
            return Ok(Some(here));
        }
        tell(
            place,
            match &kept {
                Kept::Nothing => {
                    "Then the daemon has no model settings, and one that starts at login can't start a session."
                }
                Kept::These(_) => "The daemon keeps the ones that it has.",
                Kept::Unusable(_) => {
                    "The file stays as it is. A daemon that starts at login runs, but it refuses to start a \
                     session until the file is corrected."
                }
            },
        )?;
        Ok(None)
    }

    /// What has to change for the agent and its program, in this order.
    fn changes(&self, place: &mut Place) -> Result<Vec<(Thing, Value)>> {
        let mut changes = Vec::new();
        let copy = copy_path(place);
        if is_there(&copy)? {
            let build = build_of(&self.source()?)?;
            if !build_of(&copy)?.is(&build) {
                changes.push((Thing::at(BUILD, &copy), build));
            }
        } else {
            changes.push((Thing::at(PROGRAM, &copy), Value::flag(true)));
        }

        let agent = agent(place)?;
        let wanted = agent.own_path()?;
        let wanted = as_ours(place, &wanted.to_string_lossy());
        if !look_at_agent(place)?.is(&wanted) {
            if let Some(now) = agent.plist_now()? {
                let old = old_agents(place)?;
                // Or an earlier run made the copy and got no further.
                let kept = old.last().map(|(_, path)| std::fs::read(path));
                if !kept.is_some_and(|kept| kept.is_ok_and(|kept| kept == now)) {
                    let number = old.last().map_or(1, |(number, _)| number + 1);
                    let path = place.folders.state.join(format!("{OLD}{number}.plist"));
                    changes.push((Thing::at(OLD_AGENT, &path), Value::flag(true)));
                }
            }
            changes.push((Thing::at(AGENT, &agent.plist_path()?), wanted));
        }
        if !look_at_daemon(place)?.is(&Value::without_secret(RUNS)) {
            changes.push((Thing::named(DAEMON), Value::without_secret(RUNS)));
        }
        Ok(changes)
    }

    /// Before the yes to these changes.
    fn tell_about(&self, place: &mut Place, changes: &[(Thing, Value)]) -> Result<()> {
        let has = |name: &str| changes.iter().any(|(thing, _)| thing.name == name);
        if has(PROGRAM) || has(BUILD) {
            tell(
                place,
                "launchd gets a copy of this program of its own, so that an update of the original changes \
                 nothing under a running daemon:",
            )?;
            place.say(&format!("  {}", path_shown(&copy_path(place))))?;
        }
        if has(AGENT) {
            let agent = agent(place)?;
            tell(
                place,
                "This file tells launchd to start the daemon at each login, and again after a crash:",
            )?;
            place.say(&format!("  {}", path_shown(&agent.plist_path()?)))?;
            if agent.plist_now()?.is_some() {
                tell(
                    place,
                    "There is such a file already. Its text is kept in the state folder, and --undo puts it \
                     back.",
                )?;
                if let Some(state) = other_state(place) {
                    tell(
                        place,
                        "The agent that is there now works with another state folder. That one has no agent any \
                         more then:",
                    )?;
                    place.say(&format!("  {}", path_shown(&state)))?;
                }
            }
        }
        if has(PROGRAM) || has(BUILD) || has(AGENT) {
            tell_about_firewall(place)?;
        }
        config::tell_what_stops(place)
    }

    fn save_settings(&self, place: &mut Place) -> Result<()> {
        let settings = self.keep.as_ref();
        let settings = settings.context("there are no model settings to save")?;
        tell(
            place,
            "Saving the model settings. If macOS was not told yet to keep the state folder out of the backups, \
             it is told first, and that can take a minute.",
        )?;
        let (dir, tmutil) = (place.folders.state.clone(), self.tmutil.clone());
        let save = |place: &mut Place| {
            place.point("before the model settings are saved");
            model::save_with(&dir, settings, &tmutil)?;
            place.point("after the model settings are saved");
            Ok(())
        };
        match place.agent()? {
            // It would not read them before its next start.
            Some((_, Status::Running { .. } | Status::Unknown)) => {
                config::while_stopped(place, "the file with the model settings", |place, _| {
                    save(place)
                })
            }
            _ => save(place),
        }
    }

    /// Puts the program in the place of the copy, if there is one. An installed daemon that runs the copy is
    /// stopped for it.
    fn put_program(&self, place: &mut Place) -> Result<()> {
        let source = self.source()?;
        let agent = agent(place)?;
        wait_for_by_hand(place)?;
        if is_there(&copy_path(place))? && runs_the_copy(place)? {
            tell(
                place,
                "Replacing the program. This can take a minute: if the new one does not answer, the old one \
                 comes back.",
            )?;
            let mut note = Stopped::if_loaded(place)?;
            place.point("before the program is replaced");
            let replaced = agent.replace_program_with(&source, &mut |what| {
                note.has_ended(place);
                place.point(what);
            });
            note.over(place);
            replaced?;
            place.point("after the program is replaced");
            return Ok(());
        }
        // Under another name until it is whole, so that nobody can start a part of it.
        let bin = agent.program.parent().context("a file without a folder")?;
        create_private_dir(bin)?;
        let fresh = bin.join(format!("{NAME}.tmp{}", std::process::id()));
        place.point("before the copy of the program");
        launchd::copy_program(&source, &fresh)?;
        std::fs::set_permissions(&fresh, PermissionsExt::from_mode(0o700))
            .with_context(|| format!("cannot change {}", fresh.display()))?;
        place.point("before the copy of the program gets its name");
        std::fs::rename(&fresh, &agent.program)
            .with_context(|| format!("cannot write {}", agent.program.display()))?;
        place.point("after the copy of the program got its name");
        launchd::sync_folder(&agent.program)
    }

    fn install(&self, place: &mut Place) -> Result<()> {
        let agent = agent(place)?;
        wait_for_by_hand(place)?;
        if let Some(now) = agent.plist_now()? {
            let old = old_agents(place)?;
            let kept = old.last().map(|(_, path)| std::fs::read(path));
            ensure!(
                kept.is_some_and(|kept| kept.is_ok_and(|kept| kept == now)),
                "{} has changed just now, so it was not written over",
                agent.plist_path()?.display()
            );
        }
        tell(
            place,
            "Installing the agent. This can take a minute: if the new one can't be started, the old one comes \
             back.",
        )?;
        let mut note = Stopped::if_loaded(place)?;
        place.point("before the agent is installed");
        let installed = agent.install_with(&mut |what| {
            note.has_ended(place);
            place.point(what);
        });
        note.over(place);
        installed?;
        place.point("after the agent is installed");
        Ok(())
    }
}

impl Step for Service {
    fn id(&self) -> &'static str {
        "service"
    }

    fn title(&self) -> &'static str {
        "Daemon"
    }

    /// The lock of the record is held, so no other wizard is writing now. The daemon writes none of these.
    fn clean_up(&mut self, place: &mut Place) -> Result<()> {
        // The key can be in the first one.
        let half = |name: &str| {
            let old = name.strip_prefix(OLD).and_then(|n| n.split_once(".tmp"));
            let number = |text: &str| !text.is_empty() && text.bytes().all(|b| b.is_ascii_digit());
            model::is_leftover(name) || old.is_some_and(|(n, pid)| number(n) && number(pid))
        };
        state::remove_leftovers(&place.folders.state, half)?;
        // The `.old` one can be the only program that works, see `replace_program`.
        let old = format!("{NAME}.old");
        remove_copies(place, |name| name != NAME && name != old)
    }

    fn check(&mut self, place: &mut Place) -> Result<Found> {
        // Without all of them, or with others, there is something to say or to ask.
        let settings = match (kept(place), Model::from_env(&self.env)) {
            (Kept::These(kept), Ok(here)) => {
                kept.lacks().is_empty() && (here.names().is_empty() || here.is_same(&kept))
            }
            _ => false,
        };
        if !settings || !self.changes(place)?.is_empty() || agent(place)?.check(LOOK_TIME).is_err()
        {
            return Ok(Found::ToDo);
        }
        let reach = reach(place)?;
        if reach.trouble(place).is_some() || reach.answers.is_empty() {
            return Ok(Found::ToDo);
        }
        let mut line = format!(
            "launchd runs the daemon, it has its model settings, and it answers on {}.",
            list(&reach.answers)
        );
        if let Some(not_kept) = self.not_kept() {
            line = format!("{line} {not_kept}");
        }
        Ok(Found::AlreadyRight(line))
    }

    fn explain(&self) -> String {
        "The daemon is the part of Jack Pilot that runs the sessions and that the phone connects to. This step \
         lets launchd start it at each login, and gives it the settings with which Jack finds its model."
            .into()
    }

    fn plan(&mut self, place: &mut Place) -> Result<Plan> {
        self.keep = self.ask_for_settings(place)?;
        let mut changes = Vec::new();
        if self.keep.is_some() {
            // First, because the daemon reads them only at its start.
            let settings = Thing::at(SETTINGS, &settings_path(place));
            changes.push((settings, Value::not_kept()));
        }
        changes.extend(self.changes(place)?);
        if changes.is_empty() {
            return Ok(Plan::Skip(match self.verify(place) {
                Ok(()) => "The daemon is installed, and it stays as it is.".into(),
                Err(e) => format!("The daemon is installed, but {e:#}."),
            }));
        }
        self.tell_about(place, &changes)?;
        Ok(Plan::Changes(changes))
    }

    fn look(&mut self, place: &mut Place, thing: &Thing) -> Result<Value> {
        let copy = copy_path(place);
        match name_of(thing)? {
            // Which ones they are, nobody may see.
            SETTINGS => Ok(match is_there(&settings_path(place))? {
                true => Value::not_kept(),
                false => Value::nothing(),
            }),
            PROGRAM => Ok(Value::flag(is_there(&copy)?)),
            BUILD if is_there(&copy)? => build_of(&copy),
            BUILD => Ok(Value::nothing()),
            OLD_AGENT => Ok(Value::flag(is_there(old_agent(thing)?)?)),
            AGENT => look_at_agent(place),
            _ => look_at_daemon(place),
        }
    }

    fn make(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        match name_of(&change.thing)? {
            SETTINGS => self.save_settings(place),
            PROGRAM | BUILD => self.put_program(place),
            OLD_AGENT => {
                let now = agent(place)?.plist_now()?;
                let now = now.context("the launchd agent is gone just now")?;
                // Its text can have a key in it, which must not get into a backup.
                let dir = state::open_dir(&place.folders.state, false)?;
                let (dir, folder) = dir.context("the state folder disappeared")?;
                state::keep_out_of_backups_now(&dir, &folder, &self.tmutil)?;
                place.write_private(old_agent(&change.thing)?, &now)
            }
            AGENT => self.install(place),
            _ => {
                wait_for_by_hand(place)?;
                tell(place, "Starting the daemon.")?;
                // One that an earlier run left off has a note already.
                let note = Stopped::if_loaded(place)?;
                let started = agent(place)?.start();
                note.over(place);
                started
            }
        }
    }

    fn before_undo(&mut self, place: &mut Place, change: &Change) -> Result<Undo> {
        Ok(match name_of(&change.thing)? {
            SETTINGS => {
                if !change.before.is_nothing() {
                    tell(
                        place,
                        "\nBefore the setup there were other model settings. They were not kept, so they can't \
                         come back.",
                    )?;
                }
                Undo::Clear("Delete the model settings that the daemon keeps?".into())
            }
            BUILD => Undo::Stay(
                "The older one was not kept. The copy itself goes when its own change is undone."
                    .into(),
            ),
            OLD_AGENT => {
                let kept = std::fs::read(old_agent(&change.thing)?).ok();
                if kept.is_some() && kept == agent(place)?.plist_now()? {
                    return Ok(Undo::Go);
                }
                Undo::Ask("Delete this copy, although that agent is not installed now?".into())
            }
            AGENT => {
                if matches!(
                    place.agent()?,
                    Some((_, Status::Running { .. } | Status::Unknown))
                ) {
                    tell(
                        place,
                        "\nWithout this agent the daemon ends, and the sessions that run now end with it.",
                    )?;
                }
                if !change.before.is_nothing() && old_agents(place)?.is_empty() {
                    return Ok(Undo::Remove);
                }
                Undo::Go
            }
            DAEMON => Undo::Stay("The daemon runs as long as its agent is installed.".into()),
            _ => Undo::Go,
        })
    }

    fn undo(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        match name_of(&change.thing)? {
            SETTINGS => {
                place.point("before the model settings are removed");
                model::remove(&place.folders.state)
            }
            PROGRAM => {
                ensure!(
                    !runs_the_copy(place)?,
                    "the launchd agent still runs this copy. Undo the agent first"
                );
                wait_for_by_hand(place)?;
                remove_copies(place, |_| true)
            }
            OLD_AGENT => place.remove_file(old_agent(&change.thing)?),
            AGENT if change.before.is_nothing() => remove_agent(place),
            AGENT => match old_agents(place)?.pop() {
                Some((_, kept)) => put_old_agent_back(place, &kept),
                None => {
                    tell(
                        place,
                        "The older agent can't be put back, because the copy of its file is gone from the state \
                         folder.",
                    )?;
                    remove_agent(place)
                }
            },
            // `before_undo` lets nothing else come here.
            name => bail!("the {name} can't be changed back"),
        }
    }

    fn verify(&mut self, place: &mut Place) -> Result<()> {
        let log = place.folders.state.join(LOG);
        let failed = || format!("the daemon does not work yet. See {}", log.display());
        agent(place)?.check(START_TIME).with_context(failed)?;
        let mut now = reach(place)?;
        for _ in 0..LOOKS_FOR_ADDRESS {
            if now.left_out.is_empty() {
                break;
            }
            // The daemon looks for new addresses only every few seconds.
            place.wait(PAUSE);
            now = reach(place)?;
        }
        if let Some(trouble) = now.trouble(place) {
            bail!(trouble);
        }
        if !now.answers.is_empty() {
            tell(
                place,
                &format!("The daemon answers on {}.", list(&now.answers)),
            )?;
        }
        if !now.absent.is_empty() {
            tell(
                place,
                &format!(
                    "This Mac does not have {} now, so the daemon does not listen there yet. It begins by \
                     itself when the address is there, for example when WireGuard is on.",
                    list(&now.absent)
                ),
            )?;
        }
        if now.answers.is_empty() && now.absent.is_empty() {
            tell(
                place,
                "The daemon runs, but it has no address to listen on yet. It begins by itself when this Mac \
                 is in a network.",
            )?;
        }
        Ok(())
    }

    /// For all steps that stop the daemon.
    fn last_look(&mut self, place: &mut Place, undoing: bool) -> Result<LastLook> {
        stopped::last_look(place, undoing)
    }
}

impl Reach {
    /// Only what is wrong. An address that isn't there yet is not.
    fn trouble(&self, place: &Place) -> Option<String> {
        if !self.silent.is_empty() {
            return Some(format!(
                "nobody answers on {}, although the daemon listens there. The firewall of macOS can be the \
                 reason: see System Settings > Network > Firewall, and allow jack-pilot there",
                list(&self.silent)
            ));
        }
        (!self.left_out.is_empty()).then(|| {
            format!(
                "it does not listen on {}, although this Mac has that address and config.json names it. See {}",
                list(&self.left_out),
                place.folders.state.join(LOG).display()
            )
        })
    }
}

/// Asks the daemon where it listens, and connects to each of these addresses for a moment.
fn reach(place: &mut Place) -> Result<Reach> {
    let listening = admin::daemon_status(&place.folders.state, LOOK_TIME);
    let listening = listening
        .flatten()
        .context("the daemon does not say where it listens")?;
    let config = state::peek_config(&place.folders.state)?;
    let present = place.addresses()?;
    let mut reach = Reach::default();
    for named in &config.listen.addresses {
        let named = named.to_canonical();
        if listening.iter().any(|a| a.ip().to_canonical() == named) {
            continue;
        }
        let here = present.iter().any(|p| p.addr.to_canonical() == named);
        let list = if here {
            &mut reach.left_out
        } else {
            &mut reach.absent
        };
        list.push(named);
    }
    for addr in listening {
        match place.answers(addr, CONNECT_TIME) {
            true => reach.answers.push(addr),
            false => reach.silent.push(addr),
        }
    }
    Ok(reach)
}

fn list(all: &[impl ToString]) -> String {
    let all: Vec<_> = all.iter().map(ToString::to_string).collect();
    all.join(", ")
}

/// The agent as this version installs it.
fn agent(place: &Place) -> Result<Agent> {
    let mut agent = named(place);
    agent.program = copy_path(place);
    agent.state.clone_from(&place.folders.state);
    let jack = place.programs.jack.as_deref().and_then(Path::parent);
    agent.path = jack.map(Into::into).unwrap_or_default();
    // The value that launchd gives anyway, said here so that it is the one of the `Place`.
    let home = place.folders.home.to_str();
    let home = home.context("the path of the home folder is not UTF-8")?;
    agent.extra_env = vec![("HOME".into(), home.into())];
    Ok(agent)
}

/// Enough to look at the agent, to stop, to start and to remove it.
pub(super) fn named(place: &Place) -> Agent {
    Agent::named(
        &place.folders.label,
        place.folders.agents.clone(),
        place.programs.launchctl.clone(),
        place.programs.plutil.clone(),
    )
}

fn copy_path(place: &Place) -> PathBuf {
    place.folders.state.join(BIN).join(NAME)
}

fn settings_path(place: &Place) -> PathBuf {
    place.folders.state.join("model.json")
}

fn path_shown(path: &Path) -> String {
    printable(&path.to_string_lossy())
}

fn name_of(thing: &Thing) -> Result<&'static str> {
    let names = [SETTINGS, PROGRAM, BUILD, OLD_AGENT, AGENT, DAEMON];
    let name = names.into_iter().find(|name| *name == thing.name);
    name.with_context(|| format!("\"{}\" is not from this step", thing.name))
}

fn old_agent(thing: &Thing) -> Result<&Path> {
    let path = thing.path.as_deref();
    path.context("the record does not say where the old launchd agent is")
}

/// A link that leads nowhere is there too.
fn is_there(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("cannot look at {}", path.display())),
    }
}

fn kept(place: &Place) -> Kept {
    match model::load(&place.folders.state) {
        Ok(None) => Kept::Nothing,
        Ok(Some(kept)) => Kept::These(kept),
        // Its errors never have a value.
        Err(e) => Kept::Unusable(format!("{e:#}")),
    }
}

fn tell_how_to_set(place: &mut Place, kept: &Kept) -> Result<()> {
    let now = match kept {
        Kept::These(kept) if kept.lacks().is_empty() => {
            return tell(
                place,
                "The daemon has model settings already, and they stay as they are.",
            );
        }
        Kept::These(kept) => format!(
            "The model settings that the daemon keeps have no {}, so one that starts at login can't start a \
             session.",
            kept.lacks().join(" and no ")
        ),
        Kept::Nothing => "The daemon has no model settings, so one that starts at login can't start a \
                          session."
            .into(),
        Kept::Unusable(why) => format!(
            "The daemon uses nothing of the file with its model settings, so one that starts at login can't \
             start a session: {why}."
        ),
    };
    tell(
        place,
        &format!(
            "{now} To change that, set JACK_BASE_URL and JACK_MODEL in this terminal, and JACK_API_KEY if your \
             model needs a key. Then run this again:"
        ),
    )?;
    let options = state_option(&place.folders);
    place.say(&format!("  jack-pilot setup{options}"))
}

/// Which build of a program a file is. Not its version, which two builds can share.
fn build_of(program: &Path) -> Result<Value> {
    let hash = || {
        let mut file = std::fs::File::open(program)?;
        let mut context = digest::Context::new(&digest::SHA256);
        let mut some = vec![0; 1 << 16];
        loop {
            match file.read(&mut some)? {
                0 => return std::io::Result::Ok(context.finish()),
                n => context.update(&some[..n]),
            }
        }
    };
    let hash = hash().with_context(|| format!("cannot read {}", program.display()))?;
    let start: String = hash.as_ref()[..8]
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok(Value::without_secret(format!("build {start}")))
}

/// What the record says of a plist that this step wrote with this `PATH`. The rest of it is the same in each.
fn as_ours(place: &Place, path: &str) -> Value {
    let program = copy_path(place);
    let program = program.to_string_lossy();
    Value::without_secret(format!("runs {program} with the PATH {path}"))
}

/// Any other plist can have a key in it, so nothing of that one is said.
fn look_at_agent(place: &Place) -> Result<Value> {
    let agent = agent(place)?;
    let Some(now) = agent.plist_now()? else {
        return Ok(Value::nothing());
    };
    // The one in the file, so that it doesn't matter where `jack` is found today.
    let path = agent.path_now()?;
    let ours = path.filter(|path| {
        let text = agent.plist_with(path.as_ref());
        text.is_ok_and(|text| text.as_bytes() == now)
    });
    Ok(ours.map_or_else(Value::not_kept, |path| as_ours(place, &path)))
}

fn look_at_daemon(place: &mut Place) -> Result<Value> {
    let agent = named(place);
    for _ in 0..LOOKS_FOR_PROCESS {
        match agent.status()? {
            Status::Running { .. } => return Ok(Value::without_secret(RUNS)),
            Status::NotInstalled | Status::NotLoaded => break,
            // launchd waits a moment before it starts one again that has ended.
            Status::NotRunning { .. } | Status::Unknown => place.wait(PAUSE),
        }
    }
    Ok(Value::without_secret(DOES_NOT_RUN))
}

/// Whether the installed agent runs the copy, whatever else its plist says.
fn runs_the_copy(place: &Place) -> Result<bool> {
    let named = named(place);
    if named.plist_now()?.is_none() {
        return Ok(false);
    }
    let (launchctl, plutil) = (named.launchctl, named.plutil);
    let there = Agent::installed(&named.label, named.folder, launchctl, plutil)?;
    Ok(there.program == copy_path(place) && there.state == place.folders.state)
}

/// The state folder of the installed agent, if it is another one.
fn other_state(place: &Place) -> Option<PathBuf> {
    let named = named(place);
    let (launchctl, plutil) = (named.launchctl, named.plutil);
    let there = Agent::installed(&named.label, named.folder, launchctl, plutil).ok()?;
    let names_one = !there.state.as_os_str().is_empty();
    (names_one && there.state != place.folders.state).then_some(there.state)
}

/// The old plists that are kept, by their numbers.
fn old_agents(place: &Place) -> Result<Vec<(u32, PathBuf)>> {
    let folder = &place.folders.state;
    let read = || format!("cannot list {}", folder.display());
    let mut all = Vec::new();
    for entry in std::fs::read_dir(folder).with_context(read)? {
        let entry = entry.with_context(read)?;
        let name = entry.file_name();
        let number = name.to_str().and_then(|name| {
            let number = name.strip_prefix(OLD)?.strip_suffix(".plist")?;
            number.parse().ok()
        });
        if let Some(number) = number {
            all.push((number, entry.path()));
        }
    }
    all.sort_unstable();
    Ok(all)
}

fn remove_agent(place: &mut Place) -> Result<()> {
    named(place).remove()?;
    tell(
        place,
        "The daemon is off now and does not start at login any more. The paired devices, the key of this Mac, \
         the logs, config.json and events.json, which has the names of sessions, stay in this folder:",
    )?;
    place.say(&format!("  {}", path_shown(&place.folders.state.clone())))?;
    tell(place, "To delete them too, when this undo is done:")?;
    place.say(&format!("  rm -r {}", shown_path(&place.folders.state)))
}

fn put_old_agent_back(place: &mut Place, path: &Path) -> Result<()> {
    let agent = named(place);
    let text = std::fs::read(path).with_context(|| format!("cannot read {}", path.display()))?;
    tell(
        place,
        "Putting the old agent back. This can take a minute, because the daemon has to end first.",
    )?;
    let mut note = Stopped::if_loaded(place)?;
    place.point("before the old agent is put back");
    agent.stop()?;
    note.has_ended(place);
    place.point("after the stop of the agent");
    agent.restore_plist(Some(&text))?;
    note.has_ended(place);
    place.point("before the old agent is started");
    let started = agent.start();
    note.over(place);
    match started {
        Ok(()) => tell(place, "launchd has started the old agent again."),
        Err(e) => tell(
            place,
            &format!("The old agent is back, but it could not be started now: {e:#}. The next login does it."),
        ),
    }
}

/// Removes what [`Service::put_program`] and a replacement of the program make in their folder.
fn remove_copies(place: &mut Place, which: impl Fn(&str) -> bool) -> Result<()> {
    let folder = place.folders.state.join(BIN);
    if !is_there(&folder)? {
        return Ok(());
    }
    let read = || format!("cannot list {}", folder.display());
    let mut found = Vec::new();
    for entry in std::fs::read_dir(&folder).with_context(read)? {
        let entry = entry.with_context(read)?;
        let name = entry.file_name();
        let ours = name.to_str().is_some_and(|name| {
            let end = name.strip_prefix(NAME);
            let pid = end.and_then(|end| end.strip_prefix(".tmp"));
            let unfinished = pid.is_some_and(|pid| pid.bytes().all(|b| b.is_ascii_digit()));
            (matches!(end, Some("" | ".new" | ".old")) || unfinished) && which(name)
        });
        if ours {
            found.push(entry.path());
        }
    }
    // The program itself first: without it, the others are only leftovers.
    found.sort();
    found.iter().try_for_each(|path| place.remove_file(path))?;
    // Only if nothing is left there, also of somebody else.
    let _ = std::fs::remove_dir(&folder);
    Ok(())
}

/// A daemon that was started by hand holds the state folder, and it runs until the person ends it.
fn wait_for_by_hand(place: &mut Place) -> Result<()> {
    let mut sure = false;
    while let Some(pid) = launchd::process_behind(&place.folders.state) {
        match named(place).status()? {
            Status::Running { pid: ours } if ours == pid => break,
            // Then nobody can tell, and whoever stops the agent says so.
            Status::Unknown => break,
            // The agent may have got a new process between the two looks.
            _ if !sure => {
                sure = true;
                place.wait(PAUSE);
            }
            _ => {
                config::wait_for_the_other(place)?;
                sure = false;
            }
        }
    }
    Ok(())
}

/// Only reads. If the firewall doesn't say whether it is on, nothing is said either.
fn tell_about_firewall(place: &mut Place) -> Result<()> {
    let mut command = Command::new(&place.programs.socketfilterfw);
    command.arg("--getglobalstate");
    let said = match place.run(command, LOOK_TIME) {
        Ok(out) if out.status.success() => String::from_utf8_lossy(&out.stdout).into_owned(),
        _ => return Ok(()),
    };
    if said.contains("State = 1") {
        tell(
            place,
            "The firewall of macOS is on. macOS may ask whether jack-pilot may accept incoming connections: the \
             answer is Allow, or no phone gets through. It can ask again after an update.",
        )?;
    } else if said.contains("State = 2") {
        tell(
            place,
            "The firewall of macOS blocks all incoming connections, so no phone gets through. Change that in \
             System Settings > Network > Firewall. Then macOS may ask whether jack-pilot may accept incoming \
             connections: the answer is Allow. It can ask again after an update.",
        )?;
    }
    Ok(())
}
