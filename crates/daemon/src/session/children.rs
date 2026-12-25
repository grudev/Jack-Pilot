//! The processes that Jack started. Each shell command gets a process group of its own, so a signal to
//! Jack's group does not reach it, and once Jack is gone nothing says any more whose child it was.
//! That is why they are looked up while Jack still runs.

use std::collections::HashMap;
use std::ffi::c_char;
use std::io;

/// A process that a session started and that is still there after its Jack ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leftover {
    pub pid: u32,
    pub program: String,
}

pub(super) struct Process {
    pid: u32,
    parent: u32,
    group: u32,
    /// With the number, this tells a process from a later one that got the same number. In seconds and
    /// microseconds, and it stays the same when the process becomes another program.
    pub started: (u64, u64),
    pub program: String,
}

pub(super) struct Family {
    jack: u32,
    known: HashMap<u32, Process>,
}

impl Family {
    pub fn new(jack: u32) -> Self {
        let known = HashMap::new();
        Self { jack, known }
    }

    /// Call this while Jack runs, and once right after it ended, for what is left in its group.
    pub fn look(&mut self) {
        let jack = self.jack;
        self.update(|p| p.parent == jack || p.group == jack);
    }

    /// Those that still run. Does not look at Jack's number, which may belong to another process now.
    pub fn left(&mut self) -> Vec<Leftover> {
        self.update(|_| false);
        let left = self.known.values().map(|p| Leftover {
            pid: p.pid,
            program: p.program.clone(),
        });
        let mut left: Vec<_> = left.collect();
        left.sort_by_key(|p| p.pid);
        left
    }

    /// Drops those that ended, and adds the `direct` ones and all children of known ones.
    fn update(&mut self, direct: impl Fn(&Process) -> bool) {
        let mut others = running();
        others.remove(&self.jack);
        let mut known = HashMap::new();
        for (pid, old) in self.known.drain() {
            if others.get(&pid).is_some_and(|p| p.started == old.started) {
                known.extend(others.remove_entry(&pid));
            }
        }
        loop {
            let new: Vec<u32> = others
                .values()
                .filter(|p| direct(p) || known.contains_key(&p.parent))
                .map(|p| p.pid)
                .collect();
            if new.is_empty() {
                break;
            }
            known.extend(new.iter().filter_map(|pid| others.remove_entry(pid)));
        }
        self.known = known;
    }
}

/// All processes that this user may ask about.
fn running() -> HashMap<u32, Process> {
    // SAFETY: without a buffer it only returns how many there are.
    let count = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
    // Some may start in between.
    let mut pids = vec![0i32; usize::try_from(count).unwrap_or(0) + 256];
    let size = std::mem::size_of_val(&pids[..]) as i32;
    // SAFETY: the buffer is valid for `size` bytes, and any bytes in it are valid numbers.
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    pids.truncate(usize::try_from(count).unwrap_or(0));
    let found = pids.into_iter().filter_map(process);
    found.map(|p| (p.pid, p)).collect()
}

fn process(pid: i32) -> Option<Process> {
    look_up(pid).ok().flatten()
}

/// The process that has this number now. `None` if there is none, or only one that has ended or belongs to
/// another user. An error means that the system did not tell.
pub(super) fn find(pid: u32) -> io::Result<Option<Process>> {
    match i32::try_from(pid) {
        Ok(pid) if pid > 0 => look_up(pid),
        _ => Err(io::Error::other("not the number of a process")),
    }
}

fn look_up(pid: i32) -> io::Result<Option<Process>> {
    // SAFETY: the struct has only numbers, for which zero is valid.
    let mut info: libc::proc_bsdinfo = unsafe { std::mem::zeroed() };
    let size = std::mem::size_of_val(&info) as i32;
    let buffer = (&raw mut info).cast();
    // SAFETY: the buffer is valid for `size` bytes.
    let filled = unsafe { libc::proc_pidinfo(pid, libc::PROC_PIDTBSDINFO, 0, buffer, size) };
    if filled != size {
        let e = io::Error::last_os_error();
        return match e.raw_os_error() {
            Some(libc::ESRCH | libc::EPERM) => Ok(None),
            _ => Err(e),
        };
    }
    if info.pbi_status == libc::SZOMB {
        return Ok(None);
    }
    let text = |name: &[c_char]| {
        let bytes: Vec<u8> = name.iter().map(|c| *c as u8).collect();
        let end = bytes.iter().position(|b| *b == 0).unwrap_or(bytes.len());
        String::from_utf8_lossy(&bytes[..end]).into_owned()
    };
    let mut program = text(&info.pbi_name);
    if program.is_empty() {
        program = text(&info.pbi_comm);
    }
    Ok(Some(Process {
        pid: info.pbi_pid,
        parent: info.pbi_ppid,
        group: info.pbi_pgid,
        started: (info.pbi_start_tvsec, info.pbi_start_tvusec),
        program,
    }))
}
