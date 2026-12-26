//! The limit of the daemon's log file.
//!
//! Under launchd, standard output and error of `run` go to a file in the state folder that launchd never
//! limits, so the daemon cuts it itself. It looks once per interval, so the file can be larger than the
//! limit for up to one interval.

use std::fs::{File, Metadata, OpenOptions, Permissions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::fd::{AsRawFd, BorrowedFd, RawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::thread;
use std::time::Duration;

use anyhow::{ensure, Context, Result};

use crate::service::launchd::LOG;

/// Beside the log, what was last in it before it was emptied.
pub(crate) const OLD: &str = "daemon.log.1";
/// How often `run` looks at the size.
pub const EVERY: Duration = Duration::from_secs(60);

#[derive(Clone, Copy, Debug)]
pub struct Limits {
    /// A larger file is cut.
    pub most: u64,
    /// So much of its end is kept.
    pub keep: u64,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            most: 2 << 20,
            keep: 1 << 20,
        }
    }
}

/// Looks once whether `file`, the log in `dir`, is larger than allowed. If so, its last lines go to
/// `daemon.log.1`, it is emptied, and the answer is `true`.
pub fn trim(file: &File, dir: &Path, limits: Limits) -> Result<bool> {
    let here = file.metadata().context("cannot look at the log")?;
    if here.len() <= limits.most {
        return Ok(false);
    }
    let path = dir.join(LOG);
    let failed = || format!("cannot read {}", path.display());
    // `file` is only open to write, as launchd leaves it.
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let mut log = options.open(&path).with_context(failed)?;
    let there = log.metadata().with_context(failed)?;
    ensure!(
        same(&here, &there),
        "{} is another file than the one that is written to",
        path.display()
    );

    let old = dir.join(OLD);
    let fresh = dir.join(format!("{OLD}.tmp{}", std::process::id()));
    let failed = || format!("cannot write {}", old.display());
    // Only an earlier process with the same number can have left this name. What others left is removed when
    // the state is opened.
    let _ = std::fs::remove_file(&fresh);
    let mut options = OpenOptions::new();
    options.write(true).create_new(true).mode(0o600);
    let mut copy = options.open(&fresh).with_context(failed)?;

    let written = (|| -> io::Result<()> {
        // Whatever the umask is.
        copy.set_permissions(Permissions::from_mode(0o600))?;
        // Lines that are written from here until the file is empty may get lost. So nothing slow comes
        // in between, not even a sync.
        let len = log.metadata()?.len();
        // One byte more, which tells whether the first one kept begins a line.
        let from = len.saturating_sub(limits.keep.saturating_add(1));
        log.seek(SeekFrom::Start(from))?;
        let mut end = Vec::new();
        (&mut log).take(len - from).read_to_end(&mut end)?;
        let start = match end.iter().position(|b| *b == b'\n') {
            _ if len <= limits.keep => 0,
            Some(newline) => newline + 1,
            None => end.len(),
        };
        copy.write_all(&end[start..])?;
        // A rename replaces a symlink and does not follow it.
        std::fs::rename(&fresh, &old)
    })();
    if written.is_err() {
        let _ = std::fs::remove_file(&fresh);
    }
    written.with_context(failed)?;
    file.set_len(0).context("cannot empty the log")?;
    Ok(true)
}

/// If standard output or error is the log in `dir`, keeps it within `limits`: now, and then each `every`
/// for as long as this process runs. It does nothing for a terminal, a pipe or another file.
pub fn watch(dir: &Path, limits: Limits, every: Duration) {
    let Ok(log) = std::fs::symlink_metadata(dir.join(LOG)) else {
        return;
    };
    let mut file = None;
    let mut failed = None;
    for fd in [libc::STDOUT_FILENO, libc::STDERR_FILENO] {
        match take_if(fd, &log) {
            Ok(Some(taken)) => file = Some(taken),
            Ok(None) => {}
            Err(e) => failed = Some(e),
        }
    }
    let mut said = false;
    let mut say_once = move |e: anyhow::Error| {
        if !said {
            said = true;
            // Not `eprintln`, which panics when nobody reads it any more.
            let _ = writeln!(
                io::stderr(),
                "error: cannot limit the size of the log: {e:#}"
            );
        }
    };
    if let Some(e) = failed {
        say_once(e.into());
    }
    let Some(file) = file else {
        return;
    };
    if let Err(e) = trim(&file, dir, limits) {
        say_once(e);
    }
    // A full path is not needed: the daemon never changes its current folder.
    let dir = dir.to_path_buf();
    let started = thread::Builder::new().spawn(move || loop {
        thread::sleep(every);
        if let Err(e) = trim(&file, &dir, limits) {
            say_once(e);
        }
    });
    if let Err(e) = started {
        let _ = writeln!(io::stderr(), "error: cannot limit the size of the log: {e}");
    }
}

/// The descriptor `fd` as a file of its own, if it is the file `log`. From then on it writes to the end:
/// otherwise it would go on at its old place after the file was emptied, and leave a hole of zero bytes.
fn take_if(fd: RawFd, log: &Metadata) -> io::Result<Option<File>> {
    // SAFETY: the standard descriptors stay open for as long as the process runs. If one is closed all the
    // same, the call fails and does no harm.
    let borrowed = unsafe { BorrowedFd::borrow_raw(fd) };
    let Ok(owned) = borrowed.try_clone_to_owned() else {
        return Ok(None);
    };
    let file = File::from(owned);
    if !same(&file.metadata()?, log) {
        return Ok(None);
    }
    // SAFETY: the descriptor is open, and these calls only take numbers.
    let flags = unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETFL) };
    // SAFETY: as above.
    if flags < 0
        || unsafe { libc::fcntl(file.as_raw_fd(), libc::F_SETFL, flags | libc::O_APPEND) } < 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(Some(file))
}

/// By device and inode, because a path says nothing about what is open.
fn same(a: &Metadata, b: &Metadata) -> bool {
    a.is_file() && (a.dev(), a.ino()) == (b.dev(), b.ino())
}
