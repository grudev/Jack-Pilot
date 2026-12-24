//! A device's key pair, and the fingerprint other devices know it by.

use std::fmt;
use std::fs::File;
use std::io::{ErrorKind, Read, Write};
use std::path::{Path, PathBuf};
use std::str::FromStr;

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use rustls::pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer};
use sha2::{Digest, Sha256};

/// SHA-256 of a public key (its SPKI). This, not a name or an address, is what gets trusted.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct Fingerprint(pub [u8; 32]);

impl Fingerprint {
    pub fn of_cert(cert: &CertificateDer<'_>) -> Result<Self, rustls::Error> {
        let parsed = rustls::server::ParsedCertificate::try_from(cert)?;
        Ok(Self(
            Sha256::digest(parsed.subject_public_key_info()).into(),
        ))
    }

    /// The form people compare by eye: the first 8 bytes, in groups.
    pub fn short(&self) -> String {
        self.0[..8]
            .chunks(2)
            .map(|c| format!("{:02X}{:02X}", c[0], c[1]))
            .collect::<Vec<_>>()
            .join("-")
    }
}

impl fmt::Display for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&URL_SAFE_NO_PAD.encode(self.0))
    }
}

impl fmt::Debug for Fingerprint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Fingerprint({})", self.short())
    }
}

impl FromStr for Fingerprint {
    type Err = anyhow::Error;
    fn from_str(s: &str) -> Result<Self> {
        let bytes = URL_SAFE_NO_PAD
            .decode(s)
            .context("fingerprint is not base64url")?;
        match <[u8; 32]>::try_from(bytes) {
            Ok(b) => Ok(Self(b)),
            Err(_) => bail!("fingerprint has the wrong length"),
        }
    }
}

impl serde::Serialize for Fingerprint {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        s.collect_str(self)
    }
}

impl<'de> serde::Deserialize<'de> for Fingerprint {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        String::deserialize(d)?
            .parse()
            .map_err(serde::de::Error::custom)
    }
}

pub struct Identity {
    pub cert: CertificateDer<'static>,
    key: PrivatePkcs8KeyDer<'static>,
    pub fingerprint: Fingerprint,
}

impl Identity {
    pub fn generate() -> Result<Self> {
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)?;
        let cert =
            rcgen::CertificateParams::new(vec!["jack-pilot".to_string()])?.self_signed(&key)?;
        Self::from_der(cert.der().to_vec(), key.serialize_der())
    }

    fn from_der(cert: Vec<u8>, key: Vec<u8>) -> Result<Self> {
        let cert = CertificateDer::from(cert);
        let fingerprint = Fingerprint::of_cert(&cert).context("stored certificate is damaged")?;
        Ok(Self {
            cert,
            key: key.into(),
            fingerprint,
        })
    }

    pub fn key(&self) -> PrivateKeyDer<'static> {
        PrivateKeyDer::Pkcs8(self.key.clone_key())
    }

    /// Load the identity in `dir`, creating it on first use.
    pub fn load_or_create(dir: &Path) -> Result<Self> {
        // Without a trailing slash: with one, the system follows a symlink before we can see it.
        let dir = &dir.components().collect::<PathBuf>();
        let (cert_path, key_path) = (dir.join("identity.crt"), dir.join("identity.key"));
        if is_symlink(dir)? {
            bail!("{} is a symlink, which is not allowed here", dir.display());
        }
        match (is_present(&cert_path)?, is_present(&key_path)?) {
            (true, true) => {
                let (cert, key) = (read_private(&cert_path)?, read_private(&key_path)?);
                Self::from_der(cert, key)
            }
            (false, false) => {
                create_private_dir(dir)?;
                let id = Self::generate()?;
                write_private(&key_path, id.key.secret_pkcs8_der())?;
                write_private(&cert_path, &id.cert)?;
                Ok(id)
            }
            // Half an identity must not be replaced silently: every paired device would break.
            _ => bail!(
                "identity in {} is incomplete; restore it or remove both files",
                dir.display()
            ),
        }
    }
}

pub fn create_private_dir(dir: &Path) -> Result<()> {
    use std::os::unix::fs::{DirBuilderExt, PermissionsExt};
    std::fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(dir)
        .with_context(|| format!("cannot create {}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    // The mode does not undo an access list that a new folder inherits from the one around it.
    check_private(&File::open(dir)?, dir)
}

/// Write a file only its owner can read, replacing any old one in a single step.
pub fn write_private(path: &Path, bytes: &[u8]) -> Result<()> {
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension(format!("tmp{}", std::process::id()));
    let _ = std::fs::remove_file(&tmp);
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    std::fs::rename(&tmp, path).with_context(|| format!("cannot write {}", path.display()))
}

/// Refuse an open file or folder that anyone but its owner can use, or that `path` reaches through a
/// symlink. It looks at what was opened, so nothing can be swapped between this check and the read.
pub fn check_private(file: &File, path: &Path) -> Result<()> {
    use std::os::unix::fs::PermissionsExt;
    refuse_symlink(file, path)?;
    let meta = file.metadata()?;
    let mode = meta.permissions().mode() & 0o777;
    if mode & 0o077 != 0 {
        let private = if meta.is_dir() { "700" } else { "600" };
        bail!(
            "{} is open to others (mode {mode:o}); run: chmod {private} {0}",
            path.display()
        );
    }
    // An access list lets others in whatever the mode says.
    if access_list_allows(file)
        .with_context(|| format!("cannot read the access list of {}", path.display()))?
    {
        bail!(
            "{} is open to others through its access list; run: chmod -N {0}",
            path.display()
        );
    }
    Ok(())
}

/// Whether the access list of an open file has an entry that allows anything, to anyone. Entries that
/// only deny are harmless, and macOS puts some on folders of its own.
#[cfg(target_os = "macos")]
fn access_list_allows(file: &File) -> std::io::Result<bool> {
    use std::ffi::{c_int, c_uint, c_void};
    use std::io::Error;
    use std::os::fd::AsRawFd;

    // From <sys/acl.h> and <sys/errno.h>.
    const ACL_TYPE_EXTENDED: c_uint = 0x100;
    const ACL_FIRST_ENTRY: c_int = 0;
    const ACL_NEXT_ENTRY: c_int = -1;
    const ACL_EXTENDED_DENY: c_uint = 2;
    const ENOENT: i32 = 2;
    const EINVAL: i32 = 22;
    unsafe extern "C" {
        fn acl_get_fd_np(fd: c_int, kind: c_uint) -> *mut c_void;
        fn acl_get_entry(acl: *mut c_void, which: c_int, entry: *mut *mut c_void) -> c_int;
        fn acl_get_tag_type(entry: *mut c_void, tag: *mut c_uint) -> c_int;
        fn acl_free(acl: *mut c_void) -> c_int;
    }

    struct List(*mut c_void);
    impl Drop for List {
        fn drop(&mut self) {
            // SAFETY: the list came from acl_get_fd_np, is not null, and only this frees it, once.
            unsafe { acl_free(self.0) };
        }
    }

    // SAFETY: `file` keeps the descriptor open during the call.
    let list = unsafe { acl_get_fd_np(file.as_raw_fd(), ACL_TYPE_EXTENDED) };
    if list.is_null() {
        let error = Error::last_os_error();
        // The file is open, so this can only mean that it has no list.
        return match error.raw_os_error() {
            Some(ENOENT) => Ok(false),
            _ => Err(error),
        };
    }
    let list = List(list);
    let mut which = ACL_FIRST_ENTRY;
    loop {
        let (mut entry, mut tag) = (std::ptr::null_mut(), 0);
        // SAFETY: the list is valid until it is dropped, and `entry` is a place for one pointer.
        if unsafe { acl_get_entry(list.0, which, &mut entry) } != 0 {
            let error = Error::last_os_error();
            // How it says that there are no more entries.
            return match error.raw_os_error() {
                Some(EINVAL) => Ok(false),
                _ => Err(error),
            };
        }
        // SAFETY: `entry` was just set and points into the list, which is still there.
        if unsafe { acl_get_tag_type(entry, &mut tag) } != 0 {
            return Err(Error::last_os_error());
        }
        if tag != ACL_EXTENDED_DENY {
            return Ok(true);
        }
        which = ACL_NEXT_ENTRY;
    }
}

/// On Linux the group bits of the mode show what an access list allows.
#[cfg(not(target_os = "macos"))]
fn access_list_allows(_: &File) -> std::io::Result<bool> {
    Ok(false)
}

/// `path` itself must be the open file. If it is a symlink, or was swapped since, it is another one.
fn refuse_symlink(file: &File, path: &Path) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    let named = std::fs::symlink_metadata(path)
        .with_context(|| format!("cannot check {}", path.display()))?;
    if named.is_symlink() {
        bail!("{} is a symlink, which is not allowed here", path.display());
    }
    let opened = file.metadata()?;
    if (named.dev(), named.ino()) != (opened.dev(), opened.ino()) {
        bail!("{} was replaced while it was being opened", path.display());
    }
    Ok(())
}

fn read_private(path: &Path) -> Result<Vec<u8>> {
    let mut file = File::open(path).with_context(|| format!("cannot open {}", path.display()))?;
    check_private(&file, path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)
        .with_context(|| format!("cannot read {}", path.display()))?;
    Ok(bytes)
}

/// Unlike `Path::exists`, true for a dangling symlink, and an error when it cannot tell. Otherwise a
/// new identity could replace one that is only out of reach.
fn is_present(path: &Path) -> Result<bool> {
    Ok(lstat(path)?.is_some())
}

fn is_symlink(path: &Path) -> Result<bool> {
    Ok(lstat(path)?.is_some_and(|m| m.is_symlink()))
}

fn lstat(path: &Path) -> Result<Option<std::fs::Metadata>> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) => Ok(Some(meta)),
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e).with_context(|| format!("cannot check {}", path.display())),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identity_is_stable_and_private() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("pilot");
        let a = Identity::load_or_create(&home).unwrap();
        let b = Identity::load_or_create(&home).unwrap();
        assert_eq!(a.fingerprint, b.fingerprint);

        use std::os::unix::fs::PermissionsExt;
        let key = home.join("identity.key");
        assert_eq!(
            std::fs::metadata(&key).unwrap().permissions().mode() & 0o777,
            0o600
        );
        std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o644)).unwrap();
        assert!(
            Identity::load_or_create(&home).is_err(),
            "a readable key must be refused"
        );
    }

    #[test]
    fn half_an_identity_is_not_replaced() {
        let dir = tempfile::tempdir().unwrap();
        Identity::load_or_create(dir.path()).unwrap();
        std::fs::remove_file(dir.path().join("identity.crt")).unwrap();
        assert!(Identity::load_or_create(dir.path()).is_err());
    }

    #[test]
    fn symlinks_are_refused() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path().join("pilot");
        Identity::load_or_create(&home).unwrap();
        let refusal = |home: &Path| match Identity::load_or_create(home) {
            Ok(_) => panic!("{} was followed", home.display()),
            Err(e) => format!("{e:#}"),
        };

        let link = dir.path().join("link");
        symlink(&home, &link).unwrap();
        for path in [link.clone(), link.join("")] {
            assert!(refusal(&path).contains(&format!("{} is a symlink", link.display())));
        }

        for name in ["identity.key", "identity.crt"] {
            let (file, moved) = (home.join(name), dir.path().join(name));
            std::fs::rename(&file, &moved).unwrap();
            symlink(&moved, &file).unwrap();
            assert!(refusal(&home).contains(&format!("{} is a symlink", file.display())));
            std::fs::remove_file(&file).unwrap();
            std::fs::rename(&moved, &file).unwrap();
        }
        Identity::load_or_create(&home).unwrap();
    }

    #[test]
    fn dangling_symlinks_are_not_a_missing_identity() {
        let dir = tempfile::tempdir().unwrap();
        for name in ["identity.key", "identity.crt"] {
            std::os::unix::fs::symlink("nowhere", dir.path().join(name)).unwrap();
        }
        assert!(Identity::load_or_create(dir.path()).is_err());
        assert!(dir.path().join("identity.key").is_symlink());
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn access_lists_that_allow_anything_are_refused() {
        let dir = tempfile::tempdir().unwrap();
        let chmod = |change: &[&str], path: &Path| {
            let done = std::process::Command::new("/bin/chmod")
                .args(change)
                .arg(path)
                .status();
            assert!(done.unwrap().success());
        };
        let refusal = |home: &Path| match Identity::load_or_create(home) {
            Ok(_) => panic!("{} was accepted", home.display()),
            Err(e) => format!("{e:#}"),
        };

        let home = dir.path().join("pilot");
        Identity::load_or_create(&home).unwrap();
        for name in ["identity.key", "identity.crt"] {
            let file = home.join(name);
            chmod(&["+a", "everyone deny writeextattr"], &file);
            Identity::load_or_create(&home).unwrap();
            chmod(&["+a", "everyone allow read"], &file);
            let error = refusal(&home);
            assert!(
                error.contains(&format!("chmod -N {}", file.display())),
                "{error}"
            );
            chmod(&["-N"], &file);
            Identity::load_or_create(&home).unwrap();
        }

        // A new folder takes this over from the one around it, and so would the key in it.
        let inherited = "everyone allow read,file_inherit,directory_inherit";
        chmod(&["+a", inherited], dir.path());
        let new = dir.path().join("new");
        let error = refusal(&new);
        assert!(
            error.contains(&format!("chmod -N {}", new.display())),
            "{error}"
        );
        assert_eq!(std::fs::read_dir(&new).unwrap().count(), 0);
    }
}
