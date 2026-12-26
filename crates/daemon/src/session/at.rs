//! Files by their name in a folder that is open already. Whatever takes the place of that folder's path
//! meanwhile, these work in the folder that was looked at. None of them follows a link.

use std::ffi::{CStr, CString, OsStr, OsString};
use std::fs::File;
use std::io::{Error, Result};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::ffi::OsStrExt;

/// Opens a file or folder to read it, or creates it with the right `flags`.
pub(super) fn open(dir: &File, name: &str, flags: i32) -> Result<File> {
    let name = CString::new(name)?;
    // Non-blocking, because opening a named pipe would wait for its other end.
    let flags = flags | libc::O_NOFOLLOW | libc::O_NONBLOCK | libc::O_CLOEXEC;
    let mode: libc::c_uint = 0o600;
    // SAFETY: the folder is open and the name ends with a zero byte, both until the call returns.
    let fd = unsafe { libc::openat(dir.as_raw_fd(), name.as_ptr(), flags, mode) };
    if fd < 0 {
        return Err(Error::last_os_error());
    }
    // SAFETY: the descriptor was just opened, and nothing else owns it.
    Ok(unsafe { File::from_raw_fd(fd) })
}

/// Of a link, what the link itself is.
pub(super) fn stat(dir: &File, name: &OsStr) -> Result<libc::stat> {
    let name = CString::new(name.as_bytes())?;
    // SAFETY: the struct has only numbers, for which zero is valid.
    let mut found: libc::stat = unsafe { std::mem::zeroed() };
    let flags = libc::AT_SYMLINK_NOFOLLOW;
    // SAFETY: the folder is open, the name ends with a zero byte and the struct is a valid place, all
    // until the call returns.
    done(unsafe { libc::fstatat(dir.as_raw_fd(), name.as_ptr(), &mut found, flags) })?;
    Ok(found)
}

/// Fails if there is something with the new name.
pub(super) fn rename(dir: &File, from: &str, to: &str) -> Result<()> {
    let (from, to) = (CString::new(from)?, CString::new(to)?);
    let fd = dir.as_raw_fd();
    // SAFETY: the folder is open and both names end with a zero byte, until the call returns.
    done(unsafe { libc::renameatx_np(fd, from.as_ptr(), fd, to.as_ptr(), libc::RENAME_EXCL) })
}

pub(super) fn remove_file(dir: &File, name: &str) -> Result<()> {
    unlink(dir, name, 0)
}

/// Fails if something is in it.
pub(super) fn remove_folder(dir: &File, name: &str) -> Result<()> {
    unlink(dir, name, libc::AT_REMOVEDIR)
}

fn unlink(dir: &File, name: &str, flags: i32) -> Result<()> {
    let name = CString::new(name)?;
    // SAFETY: the folder is open and the name ends with a zero byte, both until the call returns.
    done(unsafe { libc::unlinkat(dir.as_raw_fd(), name.as_ptr(), flags) })
}

fn done(code: i32) -> Result<()> {
    match code {
        0 => Ok(()),
        _ => Err(Error::last_os_error()),
    }
}

/// The names of all that is in the folder.
pub(super) fn names(dir: &File) -> Result<Vec<OsString>> {
    struct List(*mut libc::DIR);
    impl Drop for List {
        fn drop(&mut self) {
            // SAFETY: the list came from fdopendir, is not null, and only this closes it, once.
            unsafe { libc::closedir(self.0) };
        }
    }

    // Opened again and not copied: copies share the place up to which the folder was read.
    let fd = open(dir, ".", libc::O_DIRECTORY)?.into_raw_fd();
    // SAFETY: the descriptor is open, and from here on the list owns it.
    let list = unsafe { libc::fdopendir(fd) };
    if list.is_null() {
        let error = Error::last_os_error();
        // SAFETY: without a list, nothing else owns the descriptor.
        drop(unsafe { File::from_raw_fd(fd) });
        return Err(error);
    }
    let list = List(list);
    let mut names = Vec::new();
    loop {
        // At the end it returns null like after an error, but leaves the error number alone.
        // SAFETY: the place belongs to this thread.
        unsafe { *libc::__error() = 0 };
        // SAFETY: the list is valid until it is dropped, and only this thread uses it.
        let entry = unsafe { libc::readdir(list.0) };
        if entry.is_null() {
            let error = Error::last_os_error();
            return match error.raw_os_error() {
                Some(0) => Ok(names),
                _ => Err(error),
            };
        }
        // SAFETY: the entry is valid until the next call, and its name ends with a zero byte.
        let name = unsafe { CStr::from_ptr((&raw const (*entry).d_name).cast()) };
        if ![c".", c".."].contains(&name) {
            names.push(OsStr::from_bytes(name.to_bytes()).to_owned());
        }
    }
}
