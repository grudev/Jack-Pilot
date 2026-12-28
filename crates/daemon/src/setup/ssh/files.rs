//! Files that only an administrator may write: from the wizard's own folder with `install`, and compared
//! afterwards.

use std::fs::{File, Metadata, OpenOptions};
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use anyhow::{ensure, Context, Result};

use crate::setup::Place;
use crate::state;

/// In the state folder, only while the step works. Nothing in it is a secret.
const FOLDER: &str = "setup-ssh";
/// In that folder: the beginning of the way back whose change was confirmed.
const CONFIRMED: &str = "confirmed";

/// The owner and the rights of a file.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rights {
    uid: u32,
    gid: u32,
    pub mode: u32,
}

impl Rights {
    /// Of every file that the setup writes as an administrator. Everybody can read them, so the wizard can
    /// compare them without a password, and nothing in them is a secret.
    pub const ROOT: Self = Self {
        uid: 0,
        gid: 0,
        mode: 0o644,
    };

    pub fn of(meta: &Metadata) -> Self {
        Self {
            uid: meta.uid(),
            gid: meta.gid(),
            mode: meta.permissions().mode() & 0o7777,
        }
    }

    pub fn install_args(&self) -> [String; 6] {
        let name = |id: u32, root: &str| match id {
            0 => root.to_string(),
            id => id.to_string(),
        };
        [
            "-o".into(),
            name(self.uid, "root"),
            "-g".into(),
            name(self.gid, "wheel"),
            "-m".into(),
            format!("{:o}", self.mode),
        ]
    }
}

/// The wizard's own folder for the files of this step. Only this user can use it.
pub fn folder(place: &Place) -> Result<PathBuf> {
    let folder = state::open_dir(&place.folders.state.join(FOLDER), true)?;
    Ok(folder.context("the folder of the setup disappeared")?.0)
}

/// Where [`folder`] is or would be.
pub fn path(place: &Place) -> PathBuf {
    place.folders.state.join(FOLDER)
}

/// Whether a setup with this state folder works on SSH, or was stopped while it did.
pub fn is_in_use(place: &Place) -> Result<bool> {
    exists(&path(place))
}

/// Notes that the change of this way back was confirmed. That it is gone would not say so: somebody else can have
/// taken it out.
pub fn note_confirmed(place: &Place, since: &[u8]) -> Result<()> {
    scratch(&folder(place)?.join(CONFIRMED), since)
}

/// Whether the change of the way back whose time began then was confirmed.
pub fn is_confirmed(place: &Place, since: &[u8]) -> Result<bool> {
    let noted = read(&place.folders.state.join(FOLDER).join(CONFIRMED))?;
    Ok(noted.as_deref() == Some(since))
}

pub fn clean(place: &mut Place) -> Result<()> {
    let folder = place.folders.state.join(FOLDER);
    place.remove_own_folder(&folder)
}

/// Writes a file in the wizard's own folder. It is only needed for a moment, so nothing has to last through a
/// power cut.
pub fn scratch(path: &Path, bytes: &[u8]) -> Result<()> {
    let write = || {
        let mut options = OpenOptions::new();
        options.write(true).create(true).truncate(true).mode(0o600);
        options.open(path)?.write_all(bytes)
    };
    write().with_context(|| format!("cannot write {}", path.display()))
}

/// Makes sure that a file or folder lasts through a power cut.
pub fn sync(path: &Path) -> Result<()> {
    let synced = File::open(path).and_then(|file| file.sync_all());
    synced.with_context(|| format!("cannot sync {}", path.display()))
}

/// Writes a file as an administrator. What arrives is compared, because another program of this user could
/// have changed it on the way.
pub fn put(place: &mut Place, bytes: &[u8], to: &Path, rights: Rights) -> Result<()> {
    let name = to.file_name().context("a file without a name")?;
    let from = folder(place)?.join(name);
    scratch(&from, bytes)?;
    let args = rights.install_args().into_iter().map(PathBuf::from);
    let args: Vec<_> = args.chain([from, to.to_path_buf()]).collect();
    let install = place.programs.install.clone();
    place.sudo(&install, &args)?;
    ensure!(
        read(to)?.as_deref() == Some(bytes),
        "{} is not what the setup wrote",
        to.display()
    );
    Ok(())
}

/// `None` if there is no such file.
pub fn read(path: &Path) -> Result<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot read {}", path.display())),
    }
}

pub fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).with_context(|| format!("cannot look at {}", path.display())),
    }
}
