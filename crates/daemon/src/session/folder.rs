//! In which folders a session may run.

use std::fs::{File, Metadata, OpenOptions};
use std::io::{self, ErrorKind::NotFound};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};

use super::{Error, ErrorKind};

const TRUSTED: &str = "trusted-workspaces.json";

/// Where Jack keeps its settings: `JACK_CONFIG_DIR`, else `.jack` in the home folder.
pub(super) fn jack_config(home: &Path) -> PathBuf {
    match std::env::var("JACK_CONFIG_DIR") {
        Ok(dir) if !dir.trim().is_empty() => dir.trim().into(),
        _ => home.join(".jack"),
    }
}

/// The one of this daemon, and so of every Jack that it starts. `None` if there is no home folder.
pub(super) fn own_jack_config() -> Option<PathBuf> {
    std::env::home_dir().map(|home| jack_config(&home))
}

/// Which folder it is, whatever its name: device and inode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Identity {
    device: u64,
    inode: u64,
}

impl From<&Metadata> for Identity {
    fn from(folder: &Metadata) -> Self {
        Self {
            device: folder.dev(),
            inode: folder.ino(),
        }
    }
}

impl Identity {
    /// Whether this is the current folder. Only a system call and a comparison, so that a new process
    /// may ask before it runs its program.
    pub fn is_current_folder(self) -> bool {
        let mut found = std::mem::MaybeUninit::<libc::stat>::uninit();
        // SAFETY: the path ends with a zero byte, and the buffer has the right size.
        if unsafe { libc::stat(c".".as_ptr(), found.as_mut_ptr()) } != 0 {
            return false;
        }
        // SAFETY: the call succeeded, so it filled the buffer.
        let found = unsafe { found.assume_init() };
        self.device == found.st_dev as u64 && self.inode == found.st_ino
    }
}

/// A folder in which a session may run.
#[derive(Debug)]
pub(super) struct Folder {
    /// The real path. Still only a name, which can lead to another folder at any time.
    pub path: PathBuf,
    /// Of the folder that was checked. Whoever goes there by the path has to compare.
    pub identity: Identity,
    /// While this is open, no new folder can get the same inode.
    _open: File,
}

/// Opens a folder by its real path. Fails if any part of the path is a link by now, so what is open is
/// what the path says.
fn open(real: &Path) -> io::Result<File> {
    let flags = libc::O_DIRECTORY | libc::O_NOFOLLOW_ANY;
    OpenOptions::new().read(true).custom_flags(flags).open(real)
}

/// Whether the folder is the home folder or above it, so that no session ever runs in it. Compared by
/// identity too, because macOS shows the same folder under more than one real path.
pub(super) fn holds_home(real: &Path, identity: Identity, home: &Path) -> io::Result<bool> {
    for above in home.canonicalize()?.ancestors() {
        if real == above || identity == Identity::from(&std::fs::metadata(above)?) {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Accepts `folder` if it is in one of the `projects` and Jack trusts it. The projects are real paths, from
/// when the daemon started: see `project.rs`.
pub(super) fn check(
    folder: &Path,
    projects: &[PathBuf],
    home: &Path,
    jack_config: &Path,
) -> Result<Folder, Error> {
    let not_allowed = |why: &str| {
        let detail = format!("{}: {why}", folder.display());
        Error::new(ErrorKind::FolderNotAllowed, detail)
    };
    if !folder.is_absolute() {
        return Err(not_allowed("not an absolute path"));
    }
    let real = folder
        .canonicalize()
        .map_err(|e| not_allowed(&e.to_string()))?;
    // The path and the identity must belong together, so everything below is about this one folder.
    let open = open(&real).map_err(|e| not_allowed(&e.to_string()))?;
    let this = open.metadata().map_err(|e| not_allowed(&e.to_string()))?;
    let identity = Identity::from(&this);
    // Compared by identity too, because macOS shows the same folder under more than one real path.
    let too_high = holds_home(&real, identity, home)
        .map_err(|e| not_allowed(&format!("the home folder is unclear: {e}")))?;
    if too_high {
        return Err(not_allowed("the home folder, or above it"));
    }
    // A project was a real path once. If it leads to another place now, it must not stand for that one,
    // not even if that is a project too.
    if projects.iter().any(|project| project == folder) && real != folder {
        return Err(not_allowed("a link has taken its place"));
    }
    if !projects.iter().any(|project| real.starts_with(project)) {
        return Err(not_allowed("not in one of the projects"));
    }
    check_trust(&real, jack_config)?;
    Ok(Folder {
        path: real,
        identity,
        _open: open,
    })
}

/// Jack trusts exactly the folders in its list, not those below them. It compares real paths.
pub(super) fn check_trust(real: &Path, jack_config: &Path) -> Result<(), Error> {
    let file = jack_config.join(TRUSTED);
    let refused = |why: String| Err(Error::new(ErrorKind::FolderNotTrusted, why));
    // Jack would look for a relative one in the session's folder, which could then trust itself.
    if !file.is_absolute() {
        return refused("JACK_CONFIG_DIR is not an absolute path".into());
    }
    let list = match std::fs::read(&file) {
        Ok(list) => list,
        Err(e) if e.kind() == NotFound => b"[]".to_vec(),
        Err(e) => return refused(format!("cannot read {}: {e}", file.display())),
    };
    let Ok(list) = serde_json::from_slice::<Vec<PathBuf>>(&list) else {
        return refused(format!("{} is damaged", file.display()));
    };
    let trusted = list
        .iter()
        .filter(|entry| entry.is_absolute())
        .any(|entry| entry.canonicalize().is_ok_and(|entry| entry == real));
    if trusted {
        return Ok(());
    }
    refused(format!(
        "{} is not trusted; run `jack --trust-workspace` there",
        real.display()
    ))
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    struct Place {
        _dir: tempfile::TempDir,
        root: PathBuf,
        home: PathBuf,
        shop: PathBuf,
    }

    impl Place {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let root = dir.path().canonicalize().unwrap();
            let home = root.join("home");
            let shop = home.join("shop-api");
            std::fs::create_dir_all(shop.join("web")).unwrap();
            std::fs::create_dir(home.join(".jack")).unwrap();
            let _dir = dir;
            Self {
                _dir,
                root,
                home,
                shop,
            }
        }

        fn trust(&self, folders: &[&Path]) {
            let list = serde_json::to_vec(folders).unwrap();
            std::fs::write(self.home.join(".jack").join(TRUSTED), list).unwrap();
        }

        fn check(&self, folder: &Path, projects: &[&Path]) -> Result<PathBuf, ErrorKind> {
            // As at the start of the daemon.
            let projects = projects.iter().map(|p| p.canonicalize().unwrap());
            let projects: Vec<PathBuf> = projects.collect();
            let config = self.home.join(".jack");
            let checked = check(folder, &projects, &self.home, &config);
            checked.map(|f| f.path).map_err(|e| e.kind)
        }
    }

    #[test]
    fn a_session_folder_must_be_allowed_and_trusted() {
        let place = Place::new();
        let (shop, web) = (place.shop.clone(), place.shop.join("web"));
        let other = place.home.join("other");
        std::fs::create_dir(&other).unwrap();

        // Without a list, Jack trusts nothing.
        let untrusted = Err(ErrorKind::FolderNotTrusted);
        assert_eq!(place.check(&shop, &[&shop]), untrusted);

        place.trust(&[&shop, &other]);
        assert_eq!(place.check(&shop, &[&shop]), Ok(shop.clone()));
        // Inside a project, but trust does not reach down.
        assert_eq!(place.check(&web, &[&shop]), untrusted);
        place.trust(&[&shop, &web, &other]);
        assert_eq!(place.check(&web, &[&shop]), Ok(web.clone()));

        let refused = Err(ErrorKind::FolderNotAllowed);
        assert_eq!(place.check(&other, &[&shop]), refused);
        assert_eq!(place.check(&shop, &[]), refused);
        assert_eq!(place.check(&shop, &[&web]), refused);
        // A name that only begins the same.
        let api2 = place.home.join("shop-api2");
        std::fs::create_dir(&api2).unwrap();
        place.trust(&[&api2]);
        assert_eq!(place.check(&api2, &[&shop]), refused);
        // Not a folder at all.
        std::fs::write(shop.join("a.txt"), "x").unwrap();
        for odd in [
            shop.join("a.txt"),
            shop.join("missing"),
            "shop-api".into(),
            PathBuf::new(),
        ] {
            assert_eq!(place.check(&odd, &[&shop]), refused, "{odd:?}");
        }
    }

    #[test]
    fn links_do_not_lead_a_session_out_of_the_projects() {
        let place = Place::new();
        let shop = &place.shop;
        let outside = place.root.join("outside");
        std::fs::create_dir(&outside).unwrap();
        let link = shop.join("link");
        symlink(&outside, &link).unwrap();
        place.trust(&[shop, &link, &outside]);
        let refused = Err(ErrorKind::FolderNotAllowed);
        assert_eq!(place.check(&link, &[shop]), refused);
        assert_eq!(place.check(&shop.join("../../outside"), &[shop]), refused);

        // The other way round is fine: the real folder is allowed and trusted.
        let way_in = place.root.join("way-in");
        symlink(shop, &way_in).unwrap();
        assert_eq!(place.check(&way_in, &[shop]), Ok(shop.clone()));
        assert_eq!(place.check(shop, &[&way_in]), Ok(shop.clone()));
        place.trust(&[&way_in]);
        assert_eq!(place.check(shop, &[shop]), Ok(shop.clone()));
    }

    #[test]
    fn control_a_link_in_place_of_a_project_is_refused() {
        let place = Place::new();
        let (shop, web) = (place.shop.clone(), place.home.join("shop-web"));
        let outside = place.root.join("outside");
        for folder in [&web, &outside] {
            std::fs::create_dir(folder).unwrap();
        }
        // Jack would trust each of them, under any name.
        place.trust(&[&shop, &web, &outside]);
        let projects = [shop.clone(), web.clone()];
        let config = place.home.join(".jack");
        let start = || check(&shop, &projects, &place.home, &config);
        assert_eq!(start().unwrap().path, shop);
        std::fs::rename(&shop, place.home.join("moved")).unwrap();
        for target in [&outside, &web] {
            symlink(target, &shop).unwrap();
            assert_eq!(start().unwrap_err().kind, ErrorKind::FolderNotAllowed);
            std::fs::remove_file(&shop).unwrap();
        }
        // A folder that is there again under the same path is the same project.
        std::fs::create_dir(&shop).unwrap();
        assert_eq!(start().unwrap().path, shop);
    }

    #[test]
    fn a_session_folder_is_opened_only_by_its_real_path() {
        let place = Place::new();
        let web = place.shop.join("web");
        let opened = open(&web).unwrap().metadata().unwrap();
        let identity = Identity::from(&opened);
        assert_eq!(identity, Identity::from(&std::fs::metadata(&web).unwrap()));
        assert_ne!(
            identity,
            Identity::from(&std::fs::metadata(&place.shop).unwrap())
        );

        // As if a part of the path had been replaced after it was resolved: the last one, or one above.
        let moved = place.home.join("moved");
        std::fs::rename(&place.shop, &moved).unwrap();
        symlink(&moved, &place.shop).unwrap();
        for path in [&place.shop, &web] {
            let error = open(path).unwrap_err();
            assert_eq!(error.raw_os_error(), Some(libc::ELOOP), "{path:?}");
        }
    }

    #[test]
    fn the_home_folder_never_holds_a_session() {
        let place = Place::new();
        let link = place.shop.join("to-home");
        symlink(&place.home, &link).unwrap();
        let above: Vec<&Path> = place.home.ancestors().collect();
        place.trust(&above);
        for folder in above.iter().copied().chain([link.as_path()]) {
            let answer = place.check(folder, &above);
            assert_eq!(answer, Err(ErrorKind::FolderNotAllowed), "{folder:?}");
        }
        // Below it, a listed home folder counts like any other.
        place.trust(&[&place.shop]);
        assert!(place.check(&place.shop, &[&place.home]).is_ok());
    }

    #[test]
    fn a_damaged_trust_list_allows_no_session() {
        let place = Place::new();
        let file = place.home.join(".jack").join(TRUSTED);
        let shop = place.shop.to_str().unwrap();
        for text in [
            "".to_string(),
            format!("[\"{shop}\""),
            format!("{{\"{shop}\": true}}"),
            format!("[\"{shop}\", 7]"),
            "[\"shop-api\", \".\", \"\"]".into(),
        ] {
            std::fs::write(&file, &text).unwrap();
            let answer = place.check(&place.shop, &[&place.shop]);
            assert_eq!(answer, Err(ErrorKind::FolderNotTrusted), "{text}");
        }
        std::fs::remove_file(&file).unwrap();
        place.trust(&[&place.shop]);
        let relative = check(
            &place.shop,
            std::slice::from_ref(&place.shop),
            &place.home,
            Path::new(".jack"),
        );
        assert_eq!(relative.unwrap_err().kind, ErrorKind::FolderNotTrusted);
    }
}
