//! The model settings that the daemon keeps for Jack: `model.json` in the state folder.
//!
//! Jack takes the address of its model, the name of the model and a key from its environment. A daemon that
//! launchd starts at login has none of them, so they can be kept here. The daemon reads the file once, at its
//! start, and adds the values to the environment of each Jack that it starts and of nothing else.
//!
//! One value can be a secret, and the others can tell where somebody works. So no error here has a value, a
//! part of one or a position in the file, which would tell how long one is. And [`Model`] can't be printed:
//!
//! ```compile_fail,E0277
//! println!("{:?}", jack_pilot::model::Model::default());
//! ```
//! ```compile_fail,E0277
//! println!("{}", jack_pilot::model::Model::default());
//! ```
//! ```compile_fail,E0277
//! serde_json::to_string(&jack_pilot::model::Model::default());
//! ```

use std::ffi::OsString;
use std::fs::{File, OpenOptions};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{ensure, Context, Result};
use jack_pilot_proto::identity::write_private;
use serde::{Deserialize, Serialize};

use crate::jack::launch;
use crate::state;

const FILE: &str = "model.json";
const BASE_URL: &str = "JACK_BASE_URL";
const MODEL: &str = "JACK_MODEL";
const API_KEY: &str = "JACK_API_KEY";
/// All that can be kept.
pub(crate) const VARIABLES: [&str; 3] = [BASE_URL, MODEL, API_KEY];

/// Which format Jack uses to talk to its model. It isn't kept, and the setup says so.
pub(crate) const PROVIDER: &str = "JACK_PROVIDER";

/// Up to three values. Private, because everything that shows one would be a mistake.
#[derive(Default)]
pub struct Model {
    base_url: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
}

/// `model.json`. Only for the way to the disk and back.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Stored {
    version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    base_url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    model: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    api_key: Option<String>,
}

impl Model {
    /// A value that is empty or only spaces counts as missing, as it does for the start of a session.
    pub fn new(
        base_url: Option<String>,
        model: Option<String>,
        api_key: Option<String>,
    ) -> Result<Self> {
        let given = |value: Option<String>| value.filter(|value| !value.trim().is_empty());
        let all = Self {
            base_url: given(base_url),
            model: given(model),
            api_key: given(api_key),
        };
        for (name, value) in all.variables() {
            // Nothing could be started with a zero byte, and a line break has no place in a request.
            ensure!(
                !value.contains(char::is_control),
                "the value for {name} has a line break or another control character"
            );
        }
        Ok(all)
    }

    /// What is set in `env`.
    pub(crate) fn from_env(env: &[(OsString, OsString)]) -> Result<Self> {
        let value = |name: &str| {
            let found = env.iter().rev().find(|(k, _)| k == name);
            let text = found.map(|(_, value)| value.clone().into_string());
            // The error of the standard library has the value.
            text.transpose()
                .map_err(|_| anyhow::anyhow!("the value for {name} is not UTF-8"))
        };
        Self::new(value(BASE_URL)?, value(MODEL)?, value(API_KEY)?)
    }

    /// The names of what is here.
    pub(crate) fn names(&self) -> Vec<&'static str> {
        self.variables().map(|(name, _)| name).collect()
    }

    /// The names of what Jack needs and is not here.
    pub(crate) fn lacks(&self) -> Vec<&'static str> {
        let names = self.names();
        let needed = [BASE_URL, MODEL].into_iter();
        needed.filter(|name| !names.contains(name)).collect()
    }

    pub(crate) fn is_same(&self, other: &Self) -> bool {
        self.variables().eq(other.variables())
    }

    /// What Jack gets, by the names that it knows.
    fn variables(&self) -> impl Iterator<Item = (&'static str, &str)> {
        let all = [
            (BASE_URL, &self.base_url),
            (MODEL, &self.model),
            (API_KEY, &self.api_key),
        ];
        all.into_iter()
            .filter_map(|(name, value)| Some((name, value.as_deref()?)))
    }

    /// What to change for Jack in `env`, which wins, each variable for itself. Only the key follows the
    /// address: it is used with an address from the same place, or with the same one. So no server gets a key
    /// that was meant for another one.
    pub(crate) fn beside(self, env: &[(OsString, OsString)]) -> ForJack {
        let set = |name: &str| {
            let value = env.iter().rev().find(|(k, _)| k == name).map(|(_, v)| v);
            value.filter(|value| !value.to_string_lossy().trim().is_empty())
        };
        let (url, model, key) = (set(BASE_URL), set(MODEL), set(API_KEY));
        let kept_url = self.base_url.as_deref();
        let url_from_file = url.is_none() && kept_url.is_some();
        let same_server = url.is_none_or(|url| kept_url.is_some_and(|kept| *url == *kept));
        let use_kept = same_server && (url_from_file || key.is_none());
        ForJack {
            own_key_left_out: url_from_file && key.is_some(),
            kept_key_left_out: !same_server && key.is_none() && self.api_key.is_some(),
            needs_file: false,
            add: Self {
                base_url: self.base_url.filter(|_| url.is_none()),
                model: self.model.filter(|_| model.is_none()),
                api_key: self.api_key.filter(|_| use_kept),
            },
        }
    }
}

/// What the daemon changes in its environment for each Jack that it starts.
#[derive(Default)]
pub struct ForJack {
    add: Model,
    /// The key in the environment, because only the file has an address.
    pub(crate) own_key_left_out: bool,
    /// The key in the file, because the environment has another address.
    pub(crate) kept_key_left_out: bool,
    /// The file can't be used, and the environment has not all that Jack needs. So no Jack can start.
    pub(crate) needs_file: bool,
}

impl ForJack {
    /// For a file that can't be used. Nothing of it counts.
    pub(crate) fn without_file(env: &[(OsString, OsString)]) -> Self {
        Self {
            needs_file: !launch::missing_model_settings(env).is_empty(),
            ..Self::default()
        }
    }

    /// For a command that has the environment of the daemon.
    pub(crate) fn apply(&self, command: &mut Command) {
        if self.own_key_left_out {
            command.env_remove(API_KEY);
        }
        command.envs(self.add.variables());
    }

    /// The names of what Jack needs and neither `env` nor the file has.
    pub(crate) fn missing(&self, env: &[(OsString, OsString)]) -> Vec<&'static str> {
        let mut missing = launch::missing_model_settings(env);
        missing.retain(|name| self.add.variables().all(|(kept, _)| kept != *name));
        missing
    }
}

/// Why [`load`] refuses a file that another version wrote. It is not damaged.
#[derive(Debug)]
pub(crate) struct UnknownFormat(PathBuf);

impl std::fmt::Display for UnknownFormat {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let path = self.0.display();
        write!(
            f,
            "{path} has a format version that this daemon does not know"
        )
    }
}

impl std::error::Error for UnknownFormat {}

/// `None` if there is no such file. One that others can use, that is a link or that is damaged is refused.
pub fn load(dir: &Path) -> Result<Option<Model>> {
    let Some((path, file)) = open(dir)? else {
        return Ok(None);
    };
    let mut bytes = Vec::new();
    file.take(state::MOST_TO_LOOK_AT + 1)
        .read_to_end(&mut bytes)
        .with_context(|| format!("cannot read {}", path.display()))?;
    ensure!(
        bytes.len() as u64 <= state::MOST_TO_LOOK_AT,
        "{} is too large",
        path.display()
    );
    let kept = parse(&bytes, &path)?;
    let model = Model::new(kept.base_url, kept.model, kept.api_key);
    model
        .with_context(|| format!("{} is not valid", path.display()))
        .map(Some)
}

/// Whether there is a file that [`load`] would read. It is not read here, so it can still be damaged. An error
/// is about its kind or its rights.
pub(crate) fn is_there(dir: &Path) -> Result<bool> {
    Ok(open(dir)?.is_some())
}

/// Keeps these settings and no others. The daemon can run meanwhile, and gets them at its next start.
///
/// The state folder is created on first use, and marked for Time Machine before anything is written: a copy
/// of the key in a backup would stay there when the key is removed here.
pub fn save(dir: &Path, model: &Model) -> Result<()> {
    save_with(dir, model, Path::new(state::TMUTIL))
}

/// `save` with another program in place of `tmutil`, so that tests leave Time Machine alone.
pub(crate) fn save_with(dir: &Path, model: &Model, tmutil: &Path) -> Result<()> {
    let bytes = state::encode(&Stored {
        version: state::VERSION,
        base_url: model.base_url.clone(),
        model: model.model.clone(),
        api_key: model.api_key.clone(),
    })?;
    let (dir, folder) = state::open_dir(dir, true)?.context("the state folder disappeared")?;
    state::keep_out_of_backups_now(&dir, &folder, tmutil)
        .context("the model settings are not saved")?;
    let path = dir.join(FILE);
    write_private(&path, &bytes)
        .with_context(|| format!("cannot save {}", path.display()))
        .inspect_err(|_| {
            // A part of the key can be in it. If this fails too, the next start of the daemon does it.
            let _ = state::remove_leftovers(&dir, is_leftover);
        })?;
    sync(&dir, &folder)
}

/// Also removes what an interrupted [`save`] left. It is no error if there is nothing.
pub fn remove(dir: &Path) -> Result<()> {
    let Some((dir, folder)) = state::open_dir(dir, false)? else {
        return Ok(());
    };
    let path = dir.join(FILE);
    match std::fs::remove_file(&path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(e).with_context(|| format!("cannot remove {}", path.display()));
        }
        _ => {}
    }
    state::remove_leftovers(&dir, is_leftover)?;
    sync(&dir, &folder)
}

/// Whether [`save`] left this file half-written. Not if its process still runs: a save takes no lock, so it
/// can be writing right now.
pub(crate) fn is_leftover(name: &str) -> bool {
    let stem = FILE.trim_end_matches("json");
    let Some(pid) = name
        .strip_prefix(stem)
        .and_then(|rest| rest.strip_prefix("tmp"))
    else {
        return false;
    };
    if pid.is_empty() || !pid.bytes().all(|b| b.is_ascii_digit()) {
        return false;
    }
    let runs = |pid: i32| {
        // SAFETY: signal 0 is never sent, the call only looks for the process.
        pid > 0 && pid as u32 != std::process::id() && unsafe { libc::kill(pid, 0) } == 0
    };
    !pid.parse().is_ok_and(runs)
}

/// The file with its full path, after every check that needs no look into it.
fn open(dir: &Path) -> Result<Option<(PathBuf, File)>> {
    let Some((dir, _)) = state::open_dir(dir, false)? else {
        return Ok(None);
    };
    let path = dir.join(FILE);
    let Some(file) = state::open_checked(&path, OpenOptions::new().read(true), 0)? else {
        return Ok(None);
    };
    let file = state::only_one_file(file, &path)?;
    Ok(Some((path, file)))
}

fn parse(bytes: &[u8], path: &Path) -> Result<Stored> {
    #[derive(Deserialize)]
    struct Header {
        version: u32,
    }

    // Not even the position, which the other files of the daemon name.
    let damaged = |_| anyhow::anyhow!("{} is damaged", path.display());
    let header: Header = serde_json::from_slice(bytes).map_err(damaged)?;
    if header.version != state::VERSION {
        return Err(UnknownFormat(path.into()).into());
    }
    serde_json::from_slice(bytes).map_err(damaged)
}

/// Makes a new or a removed name last through a power cut.
fn sync(dir: &Path, folder: &File) -> Result<()> {
    folder
        .sync_all()
        .with_context(|| format!("cannot sync {}", dir.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::tests::{chmod, private_tempdir, refusal};
    use crate::state::NO_BACKUP_MARK;

    #[test]
    fn model_settings_are_only_written_with_the_backup_mark() {
        let tmp = private_tempdir();
        let model = Model::new(None, None, Some("not-a-real-key".into())).unwrap();
        // It writes down what is in the folder when it is asked, and leaves the mark or not.
        let stand_in = |name: &str, mark: bool| {
            let tool = tmp.path().join(name);
            let last = if mark {
                let mark = NO_BACKUP_MARK.to_str().unwrap();
                format!("exec /usr/bin/xattr -w {mark} test \"$2\"")
            } else {
                "exit 0".into()
            };
            let script = format!(
                "#!/bin/sh\necho \"$1\" >> \"$0.asked\"\nls -A \"$2\" >> \"$0.saw\"\n{last}\n"
            );
            std::fs::write(&tool, script).unwrap();
            chmod(&tool, 0o700);
            tool
        };
        let read = |tool: &Path, end: &str| {
            std::fs::read_to_string(tool.with_extension(end)).unwrap_or_default()
        };
        let dir = tmp.path().join("pilot");
        let empty = || std::fs::read_dir(&dir).unwrap().next().is_none();

        let without = stand_in("without", false);
        for (tool, reason) in [
            (without.as_path(), "left no mark"),
            (Path::new("/usr/bin/false"), "failed"),
            (Path::new("/nonexistent/tmutil"), "failed"),
        ] {
            let error = refusal(save_with(&dir, &model, tool));
            assert!(
                error.contains("not saved") && error.contains(reason),
                "{error}"
            );
            assert!(empty(), "{reason}");
        }
        assert_eq!(read(&without, "asked"), "addexclusion\n");

        // It was asked before anything was there, and is not asked again.
        let with = stand_in("with", true);
        for _ in 0..2 {
            save_with(&dir, &model, &with).unwrap();
            assert!(is_there(&dir).unwrap());
        }
        assert_eq!(read(&with, "asked"), "addexclusion\n");
        assert_eq!(read(&with, "saw"), "");
    }

    #[test]
    fn model_settings_with_control_characters_are_refused() {
        for value in ["not-a-real-key\n", "a\0b", "a\tb"] {
            let error = refusal(Model::new(None, None, Some(value.into())));
            assert!(error.contains(API_KEY), "{error}");
            assert!(!error.contains(value), "{error}");
        }
    }

    #[test]
    fn model_settings_leftovers_have_the_name_of_an_ended_process() {
        for name in [
            "model.tmp",
            "model.tmp1x",
            "model.tmp+1",
            "model.json",
            "other.tmp1",
            "model.json.tmp1",
        ] {
            assert!(!is_leftover(name), "{name}");
        }
        // launchd always runs, and belongs to another user. The others are no numbers of a process.
        for name in ["model.tmp1", "model.tmp0", "model.tmp99999999999"] {
            assert!(is_leftover(name), "{name}");
        }
    }
}
