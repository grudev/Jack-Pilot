use std::fs::OpenOptions;
use std::io::ErrorKind;
use std::net::TcpStream;
use std::os::unix::fs::OpenOptionsExt;
use std::path::Path;

use super::{About, Check};
use crate::doctor::Setup;

#[derive(Clone, Copy)]
enum File {
    Missing,
    There,
    /// Only an administrator can read it.
    Closed,
    Unknown,
}

pub(crate) fn remote_login(setup: &Setup) -> Check {
    let about = About("remote_login", "Remote Login");
    // Closed again at once.
    let answers = TcpStream::connect_timeout(&setup.ssh, setup.limit).is_ok();
    let off =
        "Turn on Remote Login in System Settings > General > Sharing (needs administrator rights).";
    match (answers, look(&setup.ssh_file)) {
        (_, File::Unknown) => {
            about.unknown("See what is in /etc/ssh/sshd_config.d (needs administrator rights).")
        }
        (true, File::There) => {
            about.ok("Remote Login answers and Jack Pilot's SSH file is there; its content was not checked.")
        }
        (true, File::Closed) => about.ok(
            "Remote Login answers and Jack Pilot's SSH file is there, but reading it needs administrator \
             rights.",
        ),
        (true, File::Missing) => about.attention(
            "Remote Login is on without Jack Pilot's SSH file, so it may accept passwords.",
            "Run `jack-pilot setup` in a terminal, which can limit SSH to your keys, or turn Remote Login off \
             if you do not use it (both need administrator rights).",
        ),
        (false, File::There | File::Closed) => about.attention(
            "Jack Pilot's SSH file is there, but nothing answers on port 22.",
            off,
        ),
        (false, File::Missing) => about.not_needed(
            "Remote Login is off, and it is only needed to reach this Mac over SSH.",
        ),
    }
}

fn look(path: &Path) -> File {
    let mut options = OpenOptions::new();
    // A pipe in its place must not hold up the report.
    options.read(true).custom_flags(libc::O_NONBLOCK);
    match options.open(path) {
        Ok(_) => File::There,
        Err(e) if e.kind() == ErrorKind::NotFound => File::Missing,
        Err(e) if e.kind() == ErrorKind::PermissionDenied && path.symlink_metadata().is_ok() => {
            File::Closed
        }
        Err(_) => File::Unknown,
    }
}
