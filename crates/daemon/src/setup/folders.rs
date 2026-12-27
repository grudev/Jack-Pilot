//! Project folders: which ones the phone may use, and whether Jack trusts them.
//!
//! Which folder can hold a session is up to `session/folder.rs` and `session/project.rs`, and this step asks
//! them. A folder's path is shown in full and on a line of its own before a question about it: the frame
//! breaks lines at spaces, and then two paths could look the same.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{anyhow, bail, ensure, Context, Result};

use super::{config, tell, Change, Found, Place, Plan, Step, Thing, Undo, Value};
use crate::admin::printable;
use crate::session::{
    check_as_project, find_projects, name_for_jack, named_jack_config, touches_state, ErrorKind,
    TrustList,
};
use crate::state;

/// The names in the record, each with the path of a folder. They stay the same from version to version.
const MAY_USE: &str = "use by the phone";
const TRUSTS: &str = "Jack's trust";
/// For `jack --trust-workspace`.
const LIMIT: Duration = Duration::from_secs(20);

#[derive(Default)]
pub struct ProjectFolders {
    /// In which a session has to be able to start after this run.
    chosen: Vec<PathBuf>,
}

impl Step for ProjectFolders {
    fn id(&self) -> &'static str {
        "folders"
    }

    fn title(&self) -> &'static str {
        "Project folders"
    }

    /// Never right by itself: only the person knows whether a folder is missing or too much.
    fn check(&mut self, _: &mut Place) -> Result<Found> {
        Ok(Found::ToDo)
    }

    fn explain(&self) -> String {
        "The phone can only start sessions in the folders that you choose here. It gets their names and shows \
         them, for example shop-api. If two have the same name, a part of the path comes in front of it."
            .into()
    }

    fn plan(&mut self, place: &mut Place) -> Result<Plan> {
        self.chosen.clear();
        if named_jack_config().is_some() {
            tell(
                place,
                "JACK_CONFIG_DIR is set in this terminal. A daemon that starts at login does not use it, so \
                 this step does not use it either.",
            )?;
        }
        // With a list that can't be read, every folder would only look as if Jack did not trust it.
        trust_list(place)?;
        let listed = state::peek_config(&place.folders.state)?.projects;
        if !listed.is_empty() {
            tell(place, "The phone may use these folders now:")?;
            show(place, &listed, &[])?;
            if !place.ask_yes("Change this list, or let Jack trust a folder in it?")? {
                return Ok(Plan::Skip("The list stays as it is.".into()));
            }
        }
        let choice = choose(place, &listed)?;
        let Choice { list, gone, trust } = &choice;
        let new: Vec<_> = list.iter().filter(|f| !listed.contains(f)).collect();
        if new.is_empty() && gone.is_empty() && trust.is_empty() {
            return Ok(Plan::Skip(if listed.is_empty() {
                "You chose no folder, so the phone can't start a session yet.".into()
            } else {
                "The list stays as it is.".into()
            }));
        }

        if list.is_empty() {
            tell(
                place,
                "Then no folder is left, and the phone can't start a session.",
            )?;
        } else {
            tell(
                place,
                "The phone will show these folders, each by the name in front of its path:",
            )?;
            show(place, list, trust)?;
        }
        if !gone.is_empty() {
            tell(place, "It can't use these any longer:")?;
            say_paths(place, gone)?;
        }
        if !trust.is_empty() {
            tell(place, "Jack will trust these from now on:")?;
            say_paths(place, trust)?;
        }

        let listed_anew = new.len() + gone.len();
        if listed_anew > 0 {
            config::tell_what_stops_for(place, listed_anew)?;
        }
        // First the trust: without it, no session starts in a folder.
        let changes = trust.iter().map(|folder| (TRUSTS, folder, true));
        let changes = changes.chain(new.iter().map(|folder| (MAY_USE, *folder, true)));
        let changes = changes.chain(gone.iter().map(|folder| (MAY_USE, folder, false)));
        let changes = changes
            .map(|(name, folder, there)| (Thing::at(name, folder), Value::flag(there)))
            .collect();
        self.chosen = new.into_iter().chain(trust).cloned().collect();
        Ok(Plan::Changes(changes))
    }

    fn look(&mut self, place: &mut Place, thing: &Thing) -> Result<Value> {
        let there = match about(thing)? {
            (MAY_USE, folder) => {
                let config = state::peek_config(&place.folders.state)?;
                config.projects.iter().any(|listed| listed == folder)
            }
            (_, folder) => {
                let list = trust_list(place)?;
                list.folders.iter().any(|entry| stands_for(entry, folder))
            }
        };
        Ok(Value::flag(there))
    }

    fn make(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        set(place, &change.thing, &change.after)
    }

    fn before_undo(&mut self, place: &mut Place, change: &Change) -> Result<Undo> {
        let (name, folder) = about(&change.thing)?;
        tell(place, "\nThe next change to undo is about this folder:")?;
        say_paths(place, std::slice::from_ref(&folder.to_path_buf()))?;
        if name == MAY_USE {
            config::tell_what_stops(place)?;
            return Ok(Undo::Go);
        }
        let file = trust_list(place)?.file;
        tell(
            place,
            "The setup let Jack trust it, and since then you may have come to rely on that. Jack has no \
             command to take trust back. So the setup would take the folder out of Jack's own list, which is",
        )?;
        say_paths(place, &[file])?;
        Ok(Undo::Ask("Take Jack's trust in this folder back?".into()))
    }

    fn undo(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        set(place, &change.thing, &change.before)
    }

    fn verify(&mut self, place: &mut Place) -> Result<()> {
        for folder in &self.chosen {
            // It can be listed by a link.
            let real = folder.canonicalize();
            if let Some(why) = obstacle(place, real.as_ref().unwrap_or(folder)) {
                bail!("no session can start in {}: {why}", path_shown(folder));
            }
        }
        Ok(())
    }
}

/// What the person wants.
struct Choice {
    /// The whole list as it will be. A new folder has its real path.
    list: Vec<PathBuf>,
    /// Those that were in the list and will not be.
    gone: Vec<PathBuf>,
    /// The real paths of those that Jack has to trust first.
    trust: Vec<PathBuf>,
}

/// The questions about each folder.
fn choose(place: &mut Place, listed: &[PathBuf]) -> Result<Choice> {
    let mut choice = Choice {
        list: listed.to_vec(),
        gone: Vec::new(),
        trust: Vec::new(),
    };
    if !listed.is_empty() {
        let options: Vec<_> = listed.iter().map(|folder| path_shown(folder)).collect();
        let question = "Which of these may the phone not use any longer?";
        let gone = place.choose_several(question, &options)?;
        choice.gone = gone.iter().map(|at| listed[*at].clone()).collect();
        choice.list.retain(|folder| !choice.gone.contains(folder));
    }
    for folder in choice.list.clone() {
        let real = folder.canonicalize().unwrap_or_else(|_| folder.clone());
        match obstacle(place, &real) {
            Some(Obstacle::NotTrusted) => {
                if may_trust(place, &real)? {
                    choice.trust.push(real);
                } else {
                    tell(
                        place,
                        "It stays in the list, but no session can start there.",
                    )?;
                }
            }
            // Trust would not help: Jack would write down the other path.
            Some(Obstacle::SecondPath(first)) => {
                tell(place, "No session can start in this folder of the list:")?;
                say_paths(place, &[folder])?;
                tell(
                    place,
                    "Jack knows it only by its other path. To use it, take it out of the list and add this one:",
                )?;
                say_paths(place, &[first])?;
            }
            _ => {}
        }
    }

    let mut offered: Vec<PathBuf> = Vec::new();
    for folder in trust_list(place)?.folders {
        let Ok(real) = folder.canonicalize() else {
            continue;
        };
        let known = is_in(place, listed, &real) || is_in(place, &offered, &real);
        if !known && obstacle(place, &real).is_none() {
            offered.push(real);
        }
    }
    if !offered.is_empty() {
        let options: Vec<_> = offered.iter().map(|folder| path_shown(folder)).collect();
        let question = "Jack trusts these folders already. Which of them may the phone use?";
        let chosen = place.choose_several(question, &options)?;
        let chosen = chosen.iter().map(|at| offered[*at].clone());
        choice.list.extend(chosen);
    }

    loop {
        let question = "Full path of a folder to add, or Enter to go on:";
        let line = place.ask_line(question)?.unwrap_or_default();
        if line.is_empty() {
            break;
        }
        let Some(typed) = full_path(&line, &place.folders.home) else {
            tell(
                place,
                "This is not a full path. One begins with / or with ~/ for your home folder.",
            )?;
            continue;
        };
        add(place, &mut choice, &typed)?;
    }
    Ok(choice)
}

/// One folder that was typed, if it can be used and the person lets Jack trust it.
fn add(place: &mut Place, choice: &mut Choice, typed: &Path) -> Result<()> {
    let real = typed.canonicalize();
    let real = real.and_then(|real| name_for_jack(&real));
    // One that isn't there has no other name, and is refused for that.
    let real = real.unwrap_or_else(|_| typed.into());
    let obstacle = obstacle(place, &real);
    if let Some(Obstacle::Never(why)) = obstacle {
        return place.say(&format!("This folder can't be used. {why}"));
    }
    if is_in(place, &choice.list, &real) {
        return tell(place, "This folder is in the list already.");
    }
    if obstacle.is_some() {
        if !may_trust(place, &real)? {
            return tell(
                place,
                "It is left out: no session can start in a folder that Jack does not trust.",
            );
        }
        choice.trust.push(real.clone());
    }
    // One that was just taken away comes back as it was, but not by a second path.
    let is_it = |gone: &PathBuf| gone.canonicalize().is_ok_and(|gone| gone == real);
    let again = choice.gone.iter().position(is_it);
    let folder = again.map_or(real, |at| choice.gone.remove(at));
    choice.list.push(folder);
    Ok(())
}

fn may_trust(place: &mut Place, real: &Path) -> Result<bool> {
    tell(place, "Jack does not trust this folder yet:")?;
    say_paths(place, &[real.into()])?;
    tell(
        place,
        "Trust means that Jack reads the settings, hooks and MCP servers of this folder, and can run the \
         programs that they name. So only say yes if you know where its files come from. It is for this folder \
         and not for those inside it, and it also counts when you start Jack there yourself.",
    )?;
    place.ask_yes("Let Jack trust this folder?")
}

/// Why no session can start in a folder.
enum Obstacle {
    /// That can be changed.
    NotTrusted,
    /// The folder has another path, by which it can be used.
    SecondPath(PathBuf),
    Never(String),
}

impl std::fmt::Display for Obstacle {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::NotTrusted => "Jack does not trust it",
            Self::SecondPath(_) => "Jack knows it by another path",
            Self::Never(why) => why,
        })
    }
}

/// For the real path of a folder, or for the path of one that isn't there.
fn obstacle(place: &Place, real: &Path) -> Option<Obstacle> {
    let folders = &place.folders;
    let checked = check_as_project(real, &folders.home, &folders.jack_config);
    let trusted = match checked {
        Ok(()) => true,
        Err(e) if e.kind == ErrorKind::FolderNotTrusted => false,
        Err(e) => return Some(Obstacle::Never(printable(e.detail()))),
    };
    let never = |why: String| Some(Obstacle::Never(format!("{}: {why}", path_shown(real))));
    match touches_state(real, &folders.state) {
        Ok(false) => match name_for_jack(real) {
            Ok(name) if name != real => Some(Obstacle::SecondPath(name)),
            Ok(_) => (!trusted).then_some(Obstacle::NotTrusted),
            Err(e) => never(format!("its path is unclear: {e}")),
        },
        Ok(true) => never("Jack Pilot's own folder, or in it or above it".into()),
        Err(e) => never(format!("Jack Pilot's own folder is unclear: {e}")),
    }
}

/// Whether the daemon would take the folder for one of these.
fn is_in(place: &Place, all: &[PathBuf], real: &Path) -> bool {
    let count = |all: &[PathBuf]| find_projects(all, Some(&place.folders.home)).0.len();
    count(all) == count(&[all, &[real.into()]].concat())
}

/// Each folder with the name that the phone gets, and with what keeps a session from it. `trust` are those that
/// Jack will trust.
fn show(place: &mut Place, all: &[PathBuf], trust: &[PathBuf]) -> Result<()> {
    let (found, missing) = find_projects(all, Some(&place.folders.home));
    for (name, folder) in found {
        let obstacle = obstacle(place, &folder).filter(|_| !trust.contains(&folder));
        let but = obstacle.map(|why| match why {
            Obstacle::NotTrusted => " (not shown, because Jack does not trust it)",
            Obstacle::SecondPath(_) => " (not shown, because Jack knows it by another path)",
            Obstacle::Never(_) => " (not shown, because no session can ever run there)",
        });
        let but = but.unwrap_or_default();
        place.say(&format!("  {name}: {}{but}", path_shown(&folder)))?;
    }
    for (folder, _) in missing {
        place.say(&format!(
            "  {} (not shown, because it is not there)",
            path_shown(&folder)
        ))?;
    }
    Ok(())
}

/// Each one in full on a line of its own.
fn say_paths(place: &mut Place, paths: &[PathBuf]) -> Result<()> {
    for path in paths {
        place.say(&format!("  {}", path_shown(path)))?;
    }
    Ok(())
}

/// On one line, whatever is in it.
fn path_shown(path: &Path) -> String {
    printable(&path.to_string_lossy())
}

/// `None` for a relative one, also for `~somebody`.
fn full_path(typed: &str, home: &Path) -> Option<PathBuf> {
    let path = match typed.strip_prefix('~') {
        Some("") => home.into(),
        Some(rest) => home.join(rest.strip_prefix('/')?.trim_start_matches('/')),
        None => PathBuf::from(typed),
    };
    path.is_absolute().then_some(path)
}

/// What a thing from [`ProjectFolders::plan`] is about: one of the two names, and the folder.
fn about(thing: &Thing) -> Result<(&'static str, &Path)> {
    let name = [MAY_USE, TRUSTS].into_iter().find(|n| *n == thing.name);
    let both = name.zip(thing.path.as_deref());
    both.with_context(|| format!("\"{}\" is not from this step", thing.name))
}

fn set(place: &mut Place, thing: &Thing, there: &Value) -> Result<()> {
    let there = there.as_flag().context("not a yes or no")?;
    match about(thing)? {
        (MAY_USE, folder) => config::change(place, |config| {
            let projects = &mut config.projects;
            if !there {
                projects.retain(|listed| listed != folder);
            } else if !projects.iter().any(|listed| listed == folder) {
                projects.push(folder.into());
            }
        }),
        (_, folder) if there => trust(place, folder),
        (_, folder) => take_trust_back(place, folder),
    }
}

/// The one that a daemon reads which starts at login, whatever is set in this terminal.
fn trust_list(place: &Place) -> Result<TrustList> {
    let list = TrustList::read(&place.folders.jack_config);
    list.map_err(|e| {
        anyhow!(
            "Jack's list of trusted folders can't be used: {}",
            e.detail()
        )
    })
}

/// Also if the folder is gone: when it comes back, Jack would trust it again.
fn stands_for(entry: &Path, folder: &Path) -> bool {
    entry == folder || entry.is_absolute() && entry.canonicalize().is_ok_and(|e| e == folder)
}

fn trust(place: &mut Place, folder: &Path) -> Result<()> {
    let jack = place.programs.jack.clone();
    let jack = jack.context("there is no program `jack` in the PATH")?;
    // Jack takes the folder in which it starts, and a link could have led it to another one by now.
    ensure!(
        folder.canonicalize().is_ok_and(|real| real == folder),
        "{} has changed meanwhile",
        path_shown(folder)
    );
    let mut command = Command::new(jack);
    command
        .arg("--trust-workspace")
        .current_dir(folder)
        .env("HOME", &place.folders.home)
        .env_remove("JACK_CONFIG_DIR")
        .env("JACK_AUTO_UPDATE", "0");
    let out = place.run(command, LIMIT)?;
    ensure!(
        out.status.success(),
        "`jack --trust-workspace` failed ({}): {}",
        out.status,
        printable(String::from_utf8_lossy(&out.stderr).trim())
    );
    Ok(())
}

/// Takes the folder out of Jack's own list and leaves everything else in it. Only if the list is still what was
/// read here, because Jack can write to it at any time. A moment remains between that look and the change.
fn take_trust_back(place: &mut Place, folder: &Path) -> Result<()> {
    let mut list = trust_list(place)?;
    list.folders.retain(|entry| !stands_for(entry, folder));
    // As Jack writes it.
    let mut bytes = serde_json::to_vec_pretty(&list.folders)?;
    bytes.push(b'\n');

    // Somebody may keep the file elsewhere, with a link to it.
    let failed = || format!("cannot change {}", path_shown(&list.file));
    let file = list.file.canonicalize().with_context(failed)?;
    let mode = file.metadata().with_context(failed)?.permissions().mode() & 0o777;
    // The same name each time, so that nothing piles up if this is stopped.
    let new = file.with_extension("json.jack-pilot");
    place.remove_file(&new)?;
    let mut options = std::fs::OpenOptions::new();
    let options = options.write(true).create_new(true).mode(mode);
    let written = options.open(&new).and_then(|mut new| {
        new.write_all(&bytes)?;
        new.sync_all()
    });
    written.with_context(failed)?;

    place.point("before the change of Jack's list");
    if std::fs::read(&file).ok() != list.bytes {
        place.remove_file(&new)?;
        bail!(
            "{} has changed just now, probably by Jack. The setup left it alone",
            path_shown(&list.file)
        );
    }
    std::fs::rename(&new, &file).with_context(failed)?;
    let folder = file.parent().context("a file without a folder")?;
    let synced = std::fs::File::open(folder).and_then(|folder| folder.sync_all());
    synced.with_context(failed)?;
    place.point("after the change of Jack's list");
    Ok(())
}
