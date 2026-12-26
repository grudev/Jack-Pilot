//! The daemon's identity. Only what the system says about the files: the key is never opened.

use std::fs::{File, Metadata};
use std::io::ErrorKind;
use std::os::unix::fs::MetadataExt;
use std::path::Path;

use jack_pilot_proto::identity::check_private;

use super::{About, Check};

pub(crate) fn key(state: &Path) -> Check {
    let about = About("key", "Key store");
    let folder = match std::fs::symlink_metadata(state) {
        Ok(folder) => folder,
        Err(e) if e.kind() == ErrorKind::NotFound => {
            return about.attention(
                "There is no state folder yet, so this Mac has no key.",
                "Run `jack-pilot run` once, which creates the folder and the key.",
            );
        }
        Err(_) => return about.unknown("Look at the state folder with `ls -ld`."),
    };
    // The access list counts too.
    let private = folder.is_dir()
        && is_ours(&folder, 0o700)
        && File::open(state).is_ok_and(|open| check_private(&open, state).is_ok());
    if !private {
        return about.attention(
            "The state folder is not a folder of yours that only you can use.",
            "Make it a folder of your own, not a link, with `chmod 700` and no access list.",
        );
    }
    for name in ["identity.key", "identity.crt"] {
        match std::fs::symlink_metadata(state.join(name)) {
            Ok(file) if file.is_file() && is_ours(&file, 0o600) => {}
            Ok(_) => {
                return about.attention(
                    format!("{name} is not a file of yours that only you can use."),
                    format!("Make {name} a file of your own, not a link, with `chmod 600`."),
                );
            }
            Err(e) if e.kind() == ErrorKind::NotFound => {
                return about.attention(
                    format!("There is no {name} yet."),
                    "Run `jack-pilot run` once, which creates it.",
                );
            }
            Err(_) => return about.unknown("Look at the state folder with `ls -l`."),
        }
    }
    about.ok("The key and its certificate are there, and only you can use them.")
}

fn is_ours(meta: &Metadata, mode: u32) -> bool {
    // SAFETY: geteuid takes no arguments, touches no memory and cannot fail.
    let user = unsafe { libc::geteuid() };
    meta.uid() == user && meta.mode() & 0o777 == mode
}
