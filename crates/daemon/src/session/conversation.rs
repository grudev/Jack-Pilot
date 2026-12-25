//! Whether Jack has a conversation for a session that is resumed.
//!
//! A session has its id from the start, but Jack keeps nothing of it before it has got a prompt. Then each
//! conversation is a file of its own, `projects/<folder>/<id>.jsonl` in Jack's settings folder. Jack 0.2
//! does this:
//! - **There is a file in the session's folder**, also an empty one or one that a crash cut off: `--resume`
//!   goes on with what it has, and `--session-id` ends with an error and changes nothing.
//! - **There is none:** `--resume` ends with an error, and `--session-id` begins a conversation. It does that
//!   too if there is one below another folder, which nobody would see again.
//!
//! So a conversation is begun only for a session that certainly has none:
//! - no folder has such a file, and all could be read;
//! - the session never had a prompt, or its log has no answer and its last Jack had the same settings folder.
//!
//! If Jack should keep its files elsewhere one day, its own error for `--session-id` still protects them.

use std::io::ErrorKind::{NotADirectory, NotFound};
use std::path::Path;
use std::sync::Arc;

use anyhow::{ensure, Context, Result};
use uuid::Uuid;

use super::log::History;
use super::{folder, recover};
use crate::jack::launch;

/// How the next Jack of the session in `dir` has to start. The last one must be gone, or it could still
/// begin a conversation. An error means that it is not certain. Reads files.
pub(super) fn next(id: Uuid, dir: &Path, history: &Arc<History>) -> Result<launch::Session> {
    let config = folder::own_jack_config().context("there is no home folder")?;
    if exists(&config, id)? {
        return Ok(launch::Session::Resume(id));
    }
    if history.has_prompts() {
        ensure!(
            !history.has_answers()?,
            "Jack has answered in session {id}, but its conversation is not in {}",
            config.display()
        );
        let last = recover::jack_config(dir)?;
        ensure!(
            last == config,
            "the conversation of session {id} may be in {}, but Jack's settings are in {} now",
            last.display(),
            config.display()
        );
    }
    Ok(launch::Session::New(id))
}

/// Whether there is a conversation with this id, whatever its folder.
fn exists(config: &Path, id: Uuid) -> Result<bool> {
    let projects = config.join("projects");
    let unclear = || format!("cannot look for conversations in {}", projects.display());
    let folders = match std::fs::read_dir(&projects) {
        Ok(folders) => folders,
        // Jack makes it for its first conversation.
        Err(e) if e.kind() == NotFound => return Ok(false),
        Err(e) => return Err(e).with_context(unclear),
    };
    for folder in folders {
        let folder = folder.with_context(unclear)?.path();
        let file = folder.join(format!("{id}.jsonl"));
        match std::fs::symlink_metadata(&file) {
            Ok(_) => return Ok(true),
            Err(e) if e.kind() == NotADirectory => {}
            // Not if the folder is a link that leads nowhere at the moment.
            Err(e) if e.kind() == NotFound && folder.exists() => {}
            Err(e) => return Err(e).with_context(|| format!("cannot look for {}", file.display())),
        }
    }
    Ok(false)
}

#[cfg(test)]
mod tests {
    use std::fs::Permissions;
    use std::os::unix::fs::{symlink, PermissionsExt};

    use super::*;

    #[test]
    fn resume_finds_a_conversation_or_says_that_it_cannot() {
        let config = tempfile::tempdir().unwrap();
        let config = config.path();
        let id = Uuid::new_v4();
        let found = || exists(config, id).map_err(|e| format!("{e:#}"));
        assert_eq!(found(), Ok(false));
        let projects = config.join("projects");
        let (shop, docs) = (projects.join("-alex-shop-api"), projects.join("-alex-docs"));
        for folder in [&shop, &docs] {
            std::fs::create_dir_all(folder).unwrap();
        }
        // What else is there: a file, another conversation, and what Jack writes at its start.
        std::fs::write(projects.join("notes"), "").unwrap();
        std::fs::write(shop.join(format!("{}.jsonl", Uuid::new_v4())), "{}").unwrap();
        std::fs::write(shop.join(format!("{id}.lock")), "{}").unwrap();
        assert_eq!(found(), Ok(false));

        let file = docs.join(format!("{id}.jsonl"));
        std::fs::write(&file, "").unwrap();
        assert_eq!(found(), Ok(true));
        std::fs::set_permissions(&file, Permissions::from_mode(0o000)).unwrap();
        assert_eq!(found(), Ok(true));
        std::fs::remove_file(&file).unwrap();
        symlink("nowhere", &file).unwrap();
        assert_eq!(found(), Ok(true));
        std::fs::remove_file(&file).unwrap();
        assert_eq!(found(), Ok(false));

        for closed in [&docs, &projects] {
            std::fs::set_permissions(closed, Permissions::from_mode(0o000)).unwrap();
            let unclear = found();
            std::fs::set_permissions(closed, Permissions::from_mode(0o700)).unwrap();
            assert!(unclear.unwrap_err().contains("cannot look for"));
        }
        let away = projects.join("-away");
        symlink("not-mounted", &away).unwrap();
        assert!(found().unwrap_err().contains("cannot look for"));
        std::fs::remove_file(&away).unwrap();
        assert_eq!(found(), Ok(false));
    }
}
