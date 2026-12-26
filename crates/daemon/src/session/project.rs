//! The folders from the config, and the names by which clients know them.
//!
//! They are resolved once, when the daemon starts. If that happened at each start of a session, whoever
//! can replace a listed folder by a link would decide where sessions may run. The price: a folder that is
//! not there when the daemon starts, on a disk that is not connected for example, is no project until
//! the daemon starts again.

use std::io;
use std::path::{Path, PathBuf};

use super::folder::Identity;
use super::log::note;
use crate::admin::printable;

pub(super) struct Project {
    /// The last part of the path, with as many of the parts before it as tell it from the others.
    pub name: String,
    /// The real path.
    pub path: PathBuf,
}

/// The home folder and those above it stay in, because a folder below them may be allowed through them.
/// They never hold a session, so no client ever gets their names.
pub(super) fn resolve(listed: &[PathBuf], home: Option<&Path>) -> Vec<Project> {
    let (projects, missing) = find(listed, home);
    for (folder, e) in missing {
        note(&format!(
            "{} is no project until the daemon starts again: {e}",
            printable(&folder.to_string_lossy())
        ));
    }
    projects
}

/// [`resolve`] that says nothing: the folders that are not there are the caller's to report.
pub(super) fn find(
    listed: &[PathBuf],
    home: Option<&Path>,
) -> (Vec<Project>, Vec<(PathBuf, io::Error)>) {
    let home = home.and_then(|home| identity(home).ok());
    let mut found: Vec<(Identity, PathBuf)> = Vec::new();
    let mut missing = Vec::new();
    for folder in listed {
        let real = folder.canonicalize();
        match real.and_then(|real| Ok((identity(&real)?, real))) {
            Ok((this, _)) if found.iter().any(|(other, _)| *other == this) => {}
            Ok(new) => found.push(new),
            Err(e) => missing.push((folder.clone(), e)),
        }
    }
    let parts: Vec<_> = found.iter().map(|(_, path)| parts(path, home)).collect();
    let paths = found.into_iter().map(|(_, path)| path);
    let named = names(&parts).into_iter().zip(paths);
    let projects = named.map(|(name, path)| Project { name, path }).collect();
    (projects, missing)
}

fn identity(folder: &Path) -> io::Result<Identity> {
    Ok(Identity::from(&std::fs::metadata(folder)?))
}

/// The parts of a path, the last one first. A path in the home folder ends with `~`: the name of that
/// folder is the user's, and no phone needs it.
fn parts(path: &Path, home: Option<Identity>) -> Vec<String> {
    let mut parts = Vec::new();
    for folder in path.ancestors() {
        if home.is_some() && identity(folder).ok() == home {
            parts.push("~".into());
            break;
        }
        let name = folder.file_name().unwrap_or_default();
        parts.push(printable(&name.to_string_lossy()));
    }
    parts
}

fn names(parts: &[Vec<String>]) -> Vec<String> {
    let mut used = vec![1; parts.len()];
    loop {
        let name = |(parts, used): (&Vec<String>, &usize)| {
            let used: Vec<_> = parts[..*used].iter().rev().map(String::as_str).collect();
            used.join("/")
        };
        let names: Vec<_> = parts.iter().zip(&used).map(name).collect();
        let mut longer = false;
        for (i, name) in names.iter().enumerate() {
            let same = names.iter().filter(|other| *other == name).count();
            if same > 1 && used[i] < parts[i].len() {
                used[i] += 1;
                longer = true;
            }
        }
        if !longer {
            return names;
        }
    }
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn control_projects_with_the_same_name_get_more_of_their_path() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let home = root.join("alex");
        let all = [
            "alex/work/shop-api",
            "alex/old/shop-api",
            "alex/shop-api",
            "alex/a/web/ui",
            "alex/b/web/ui",
            "alex/docs",
            "srv/docs",
            "alex/login\u{202e}fix",
        ];
        let mut listed: Vec<_> = all.iter().map(|path| root.join(path)).collect();
        for folder in &listed {
            std::fs::create_dir_all(folder).unwrap();
        }
        // The same folder again, and one that is not there.
        symlink(&listed[0], root.join("link")).unwrap();
        listed.extend([root.join("link"), listed[1].clone(), root.join("missing")]);

        let projects = resolve(&listed, Some(&home));
        let names: Vec<_> = projects.iter().map(|p| p.name.as_str()).collect();
        let expected = [
            "work/shop-api",
            "old/shop-api",
            "~/shop-api",
            "a/web/ui",
            "b/web/ui",
            "~/docs",
            "srv/docs",
            "login\\u202efix",
        ];
        assert_eq!(names, expected);
        for (project, folder) in projects.iter().zip(all) {
            assert_eq!(project.path, root.join(folder));
        }
        // Alone, each needs only its own name.
        let alone = resolve(&listed[..1], Some(&home));
        assert_eq!(alone[0].name, "shop-api");
    }
}
