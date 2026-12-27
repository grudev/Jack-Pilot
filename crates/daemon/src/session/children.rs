//! The processes that Jack started. Each shell command gets a process group of its own, so a signal to
//! Jack's group does not reach it, and once Jack is gone nothing says any more whose child it was.
//! That is why they are looked up while Jack still runs.

use std::collections::HashMap;
use std::ffi::c_char;
use std::io;
use std::thread::sleep;
use std::time::{Duration, Instant};

use crate::admin::printable;

/// How often to look whether a process is gone.
const LOOK: Duration = Duration::from_millis(50);
/// How long a process may take to go after SIGKILL.
pub(super) const KILLED: Duration = Duration::from_secs(1);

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

/// What has become of a process that was seen earlier.
pub(super) enum Now {
    /// Number, start time and program are the same. Only then may it get a signal.
    Same,
    /// No process has the number, or one with another start time, which is somebody else.
    Gone,
    /// As old as the one that was seen, but it is this program now.
    Another(String),
    /// The system did not tell.
    Unknown(io::Error),
}

/// Looks the number up again. Nothing keeps it from being given to another process, so do this right before
/// each signal.
pub(super) fn now(pid: u32, started: (u64, u64), program: &str) -> Now {
    compare(find(pid), started, program)
}

fn compare(found: io::Result<Option<Process>>, started: (u64, u64), program: &str) -> Now {
    match found {
        Err(e) => Now::Unknown(e),
        Ok(Some(p)) if p.started == started && p.program == program => Now::Same,
        Ok(Some(p)) if p.started == started => Now::Another(p.program),
        Ok(_) => Now::Gone,
    }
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

    /// Looks at the known ones and their children, and not at Jack's number, which may belong to another
    /// process now.
    pub fn look_without_jack(&mut self) {
        self.update(|_| false);
    }

    /// Those that still run.
    pub fn left(&mut self) -> Vec<Leftover> {
        self.look_without_jack();
        let left = self.known.values().map(|p| Leftover {
            pid: p.pid,
            program: p.program.clone(),
        });
        let mut left: Vec<_> = left.collect();
        left.sort_by_key(|p| p.pid);
        left
    }

    /// Ends all that were there at the last look: SIGTERM, and after `patience` SIGKILL. Only for a Jack that
    /// never got a prompt, because then nobody has asked for what it started. A signal goes to one process
    /// and never to a group, which can have others in it, and only to one that is certainly the same.
    ///
    /// Returns what the log on this Mac should say. Waits, so not for an async task.
    pub fn end(self, patience: Duration) -> Vec<String> {
        let mut left: Vec<Process> = self.known.into_values().collect();
        left.sort_by_key(|p| p.pid);
        let (mut ended, mut said) = (Vec::new(), Vec::new());
        let mut is_same = |p: &Process, had_signal: bool| {
            let (pid, program) = (p.pid, printable(&p.program));
            match now(pid, p.started, &p.program) {
                Now::Same => return true,
                Now::Gone if had_signal => ended.push(format!("{program} ({pid})")),
                Now::Gone => {}
                Now::Another(other) => said.push(format!(
                    "process {pid} was left alone, because it was {program} and is {} now",
                    printable(&other)
                )),
                Now::Unknown(e) => said.push(format!(
                    "process {pid} was left alone, because it is not certain that it is still {program}: {e}"
                )),
            }
            false
        };
        for (signal, patience) in [(libc::SIGTERM, patience), (libc::SIGKILL, KILLED)] {
            left.retain(|p| {
                let same = is_same(p, signal == libc::SIGKILL);
                if let (true, Ok(pid @ 1..)) = (same, i32::try_from(p.pid)) {
                    // SAFETY: only sends a signal.
                    unsafe { libc::kill(pid, signal) };
                }
                same
            });
            let deadline = Instant::now() + patience;
            while !left.is_empty() && Instant::now() < deadline {
                sleep(LOOK.min(patience));
                left.retain(|p| is_same(p, true));
            }
        }
        for p in left {
            said.push(format!(
                "process {} does not end: {}",
                p.pid,
                printable(&p.program)
            ));
        }
        if !ended.is_empty() {
            said.push(format!("ended {}", ended.join(", ")));
        }
        said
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

#[cfg(test)]
mod tests {
    use std::io::Write;
    use std::os::unix::process::CommandExt;
    use std::process::{Child, Command, Stdio};

    use super::*;

    /// A process of a test, which ends with it.
    struct Ends(Child);

    impl Drop for Ends {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    impl Ends {
        /// Becomes `sleep` when its input gets a line. Not `/bin/sh`, which soon becomes `bash` by itself.
        fn shell() -> Self {
            let mut command = Command::new("/bin/bash");
            command.args(["-c", "read line; exec /bin/sleep 120"]);
            Self(command.stdin(Stdio::piped()).spawn().unwrap())
        }

        fn pid(&self) -> u32 {
            self.0.id()
        }

        /// Waits until it is this program.
        fn is(&self, program: &str) -> Process {
            let deadline = Instant::now() + Duration::from_secs(60);
            loop {
                let process = find(self.pid()).unwrap().expect("it has ended");
                if process.program == program {
                    return process;
                }
                assert!(Instant::now() < deadline, "it is {}", process.program);
                sleep(Duration::from_millis(5));
            }
        }

        fn runs(&mut self) -> bool {
            self.0.try_wait().unwrap().is_none()
        }
    }

    /// As if a Jack had started them.
    fn family(known: impl IntoIterator<Item = Process>) -> Family {
        let known = known.into_iter().map(|p| (p.pid, p)).collect();
        Family { jack: 0, known }
    }

    #[test]
    fn a_process_that_is_not_certain_is_only_named() {
        let mut child = Ends::shell();
        let seen = child.is("bash");
        let pid = child.pid();
        // The same number and start time, and another program.
        child.0.stdin.take().unwrap().write_all(b"go\n").unwrap();
        child.is("sleep");
        let said = family([seen]).end(Duration::from_millis(200));
        let expected =
            format!("process {pid} was left alone, because it was bash and is sleep now");
        assert_eq!(said, [expected]);
        assert!(child.runs());

        // The number of a process that is gone, which another one has now. There is nothing to say.
        let mut later = child.is("sleep");
        later.started.1 += 1;
        let said = family([later]).end(Duration::from_millis(200));
        assert!(said.is_empty(), "{said:?}");
        assert!(child.runs());

        // One that is certain, so that the two above say something.
        let said = family([child.is("sleep")]).end(Duration::from_secs(30));
        assert_eq!(said, [format!("ended sleep ({pid})")]);
        assert!(!child.runs());
    }

    #[test]
    fn a_signal_goes_to_one_process_and_not_to_its_group() {
        let asleep = |group: u32| {
            let mut command = Command::new("/bin/sleep");
            command.arg("120").process_group(group as i32);
            Ends(command.spawn().unwrap())
        };
        let mut leader = asleep(0);
        let mut member = asleep(leader.pid());
        let seen = leader.is("sleep");
        assert_eq!(member.is("sleep").group, leader.pid());
        let said = family([seen]).end(Duration::from_secs(30));
        assert_eq!(said, [format!("ended sleep ({})", leader.pid())]);
        assert!(!leader.runs());
        assert!(member.runs());
    }

    #[test]
    fn a_process_is_the_same_only_if_the_system_says_so() {
        let own = || find(std::process::id()).unwrap().unwrap();
        let Process {
            started, program, ..
        } = own();
        let same = |found| matches!(compare(found, started, &program), Now::Same);
        assert!(same(Ok(Some(own()))));
        assert!(!same(Ok(None)));
        let silent = compare(Err(io::Error::other("no answer")), started, &program);
        assert!(matches!(silent, Now::Unknown(_)));
        let another = compare(Ok(Some(own())), started, "jack");
        assert!(matches!(another, Now::Another(now) if now == program));
        let later = (started.0, started.1 + 1);
        assert!(matches!(
            compare(Ok(Some(own())), later, &program),
            Now::Gone
        ));
    }
}
