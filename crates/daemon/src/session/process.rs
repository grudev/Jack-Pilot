//! One running Jack: its three pipes, its turns and its end.
//!
//! One task owns the process and nothing else waits for it. So as long as that task has not seen the
//! end, the process number still belongs to Jack, and only then does it send a signal.

use std::collections::VecDeque;
use std::process::{ExitStatus, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{interval, sleep, timeout, Instant, MissedTickBehavior};

use super::children::{Family, Leftover};
use super::folder::Identity;
use super::{Error, ErrorKind};

/// A line can hold a whole file. A longer one is dropped.
const LINE_LIMIT: usize = 16 * 1024 * 1024;
/// Of all lines that a session keeps.
const LOG_LIMIT: usize = 32 * 1024 * 1024;
/// What a line costs besides its text, so that a flood of tiny lines is limited too.
const LINE_COST: usize = 64;
const STDERR_LIMIT: usize = 64 * 1024;
/// Prompts that wait for the pipe. Jack reads ahead, so normally none does.
const QUEUE: usize = 16;
/// How often to look for new child processes while Jack ends.
const LOOK_WHILE_ENDING: Duration = Duration::from_millis(100);

/// The error of a start in another folder than the one that was checked. A new process can report only
/// a number, and the system uses this one for much the same: a folder that is no longer what it was.
pub(super) const REPLACED: i32 = libc::ESTALE;

/// How patient a session is.
#[derive(Clone, Copy, Debug)]
pub struct Times {
    /// From closing standard input to SIGTERM.
    pub close: Duration,
    /// From SIGTERM to SIGKILL.
    pub term: Duration,
    /// After Jack's end, for what is still in its pipes and for child processes that are just ending.
    pub settle: Duration,
    /// How often to look for child processes during a turn. After a crash it is too late to ask.
    pub look: Duration,
}

impl Default for Times {
    fn default() -> Self {
        Self {
            close: Duration::from_secs(10),
            term: Duration::from_secs(5),
            settle: Duration::from_secs(1),
            look: Duration::from_secs(2),
        }
    }
}

/// One line of Jack's output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Line {
    /// A JSON object.
    Message(Arc<str>),
    /// Not usable. Its text is gone.
    Dropped { why: Dropped, bytes: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dropped {
    TooLong,
    NotUtf8,
    NotAMessage,
}

/// A piece of the log.
#[derive(Clone, Debug)]
pub struct Page {
    pub lines: Vec<Line>,
    /// How many lines before these are gone, because the log is limited.
    pub missed: u64,
    /// Where the next page starts.
    pub next: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Running,
    Stopping,
    Stopped,
}

/// How a session ended.
#[derive(Clone, Debug)]
pub struct End {
    /// False if Jack ended by itself, in a crash for example.
    pub asked: bool,
    /// Whether a turn was still running, so that its answer never came.
    pub in_turn: bool,
    /// `None` only if the system did not tell.
    pub status: Option<ExitStatus>,
    /// Processes that Jack started and that still run. Nobody stops them: some are meant to go on, and
    /// other sessions may use them. After a crash, those that started just before it can be missing.
    pub leftovers: Vec<Leftover>,
}

/// Jack takes a prompt at any time, also during a turn. It runs them one after the other, and each
/// becomes a turn with a `result` of its own. But the number of results says nothing: when work in
/// the background ends after a turn, Jack reports about it with one more `result`. Only a real turn has
/// a `system`/`init` message, the first one already when Jack starts. So a result answers the turn of
/// the last `init`, however many there are.
#[derive(Default)]
struct Turns {
    prompts: u64,
    begun: u64,
    answered: u64,
}

impl Turns {
    fn running(&self) -> bool {
        self.answered < self.prompts
    }
}

#[derive(Default)]
struct Log {
    lines: VecDeque<Line>,
    /// The position of the first line that is still here.
    first: u64,
    size: usize,
}

impl Log {
    fn cost(line: &Line) -> usize {
        match line {
            Line::Message(text) => text.len() + LINE_COST,
            Line::Dropped { .. } => LINE_COST,
        }
    }

    fn push(&mut self, line: Line, limit: usize) {
        self.size += Self::cost(&line);
        self.lines.push_back(line);
        while self.size > limit {
            let Some(old) = self.lines.pop_front() else {
                break;
            };
            self.size -= Self::cost(&old);
            self.first += 1;
        }
    }

    fn next(&self) -> u64 {
        self.first + self.lines.len() as u64
    }
}

struct Shared {
    /// `None` once no more prompts are taken.
    prompts: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    turns: Mutex<Turns>,
    log: Mutex<Log>,
    stderr: Mutex<VecDeque<u8>>,
    /// The same as `turns`, for those who wait.
    in_turn: watch::Sender<bool>,
    /// Where the log ends.
    logged: watch::Sender<u64>,
    stop: watch::Sender<bool>,
    end: watch::Sender<Option<Arc<End>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A handle. The process goes on without it.
pub(super) struct Process {
    pid: u32,
    shared: Arc<Shared>,
}

impl Process {
    /// Fails with [`REPLACED`] if the command's folder is not `folder`. Needs a Tokio runtime.
    pub fn spawn(
        command: std::process::Command,
        folder: Identity,
        times: Times,
    ) -> std::io::Result<Self> {
        let mut command = Command::from(command);
        command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0);
        // macOS cannot open a pipe or accept a connection and mark it close-on-exec in one step. In
        // between, another thread may start a process. Jack would get a phone's connection, or keep
        // another session's input open.
        // SAFETY: the closure makes only system calls that are allowed between fork and exec, and
        // creates an error from a number, which allocates nothing.
        unsafe {
            command.pre_exec(move || {
                // The process is in its folder by now and cannot be moved out of it by a new name.
                if !folder.is_current_folder() {
                    return Err(std::io::Error::from_raw_os_error(REPLACED));
                }
                for fd in 3..libc::getdtablesize() {
                    libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                }
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        let missing = || std::io::Error::other("a pipe is missing");
        let pid = child.id().ok_or_else(missing)?;
        let stdin = child.stdin.take().ok_or_else(missing)?;
        let stdout = child.stdout.take().ok_or_else(missing)?;
        let stderr = child.stderr.take().ok_or_else(missing)?;

        let (prompts, queue) = mpsc::channel(QUEUE);
        let shared = Arc::new(Shared {
            prompts: Mutex::new(Some(prompts)),
            turns: Mutex::default(),
            log: Mutex::default(),
            stderr: Mutex::default(),
            in_turn: watch::Sender::new(false),
            logged: watch::Sender::new(0),
            stop: watch::Sender::new(false),
            end: watch::Sender::new(None),
        });
        let reader = shared.clone();
        let parts = Parts {
            // Before anyone can ask for the end, so that no request is missed.
            stop: shared.stop.subscribe(),
            stdin: tokio::spawn(write(stdin, queue)),
            stdout: tokio::spawn(async move {
                read_lines(stdout, LINE_LIMIT, |line, kind| reader.add(line, kind)).await;
            }),
            stderr: tokio::spawn(keep_tail(stderr, shared.clone())),
        };
        tokio::spawn(own(child, pid, parts, shared.clone(), times));
        Ok(Self { pid, shared })
    }

    pub fn pid(&self) -> u32 {
        self.pid
    }

    pub fn state(&self) -> State {
        if self.shared.end.borrow().is_some() {
            State::Stopped
        } else if *self.shared.stop.borrow() || lock(&self.shared.prompts).is_none() {
            State::Stopping
        } else {
            State::Running
        }
    }

    /// Returns at once. From then on a turn runs.
    pub fn prompt(&self, text: &str) -> Result<(), Error> {
        if text.trim().is_empty() {
            return Err(Error::new(ErrorKind::EmptyPrompt, "no text"));
        }
        let content = json!([{ "type": "text", "text": text }]);
        let line = json!({ "type": "user", "message": { "role": "user", "content": content } });
        let line = format!("{line}\n").into_bytes();

        let refused = || match self.state() {
            State::Stopped => Error::new(ErrorKind::NotRunning, "Jack has ended"),
            _ => Error::new(ErrorKind::Busy, "the session is stopping"),
        };
        // A statement of its own, because `refused` takes the same lock.
        let prompts = lock(&self.shared.prompts).clone();
        let prompts = prompts.ok_or_else(refused)?;
        // Held until it is counted, because the answer may come first.
        let mut turns = lock(&self.shared.turns);
        prompts.try_send(line).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => {
                Error::new(ErrorKind::Busy, "Jack does not read its input")
            }
            mpsc::error::TrySendError::Closed(_) => refused(),
        })?;
        turns.prompts += 1;
        self.shared.show(&turns);
        Ok(())
    }

    /// Asks for the end. It comes even if nobody waits for it.
    pub fn stop(&self) {
        self.shared.stop.send_replace(true);
    }

    pub fn end(&self) -> watch::Receiver<Option<Arc<End>>> {
        self.shared.end.subscribe()
    }

    pub fn in_turn(&self) -> watch::Receiver<bool> {
        self.shared.in_turn.subscribe()
    }

    pub fn logged(&self) -> watch::Receiver<u64> {
        self.shared.logged.subscribe()
    }

    pub fn log(&self, from: u64) -> Page {
        let log = lock(&self.shared.log);
        let start = from.clamp(log.first, log.next());
        let skip = (start - log.first) as usize;
        Page {
            lines: log.lines.iter().skip(skip).cloned().collect(),
            missed: start.saturating_sub(from),
            next: log.next(),
        }
    }

    pub fn stderr(&self) -> String {
        let mut tail = lock(&self.shared.stderr);
        String::from_utf8_lossy(tail.make_contiguous()).into_owned()
    }
}

impl Shared {
    /// Call it with the lock held, so that the last call has the last state.
    fn show(&self, turns: &Turns) {
        let running = turns.running();
        self.in_turn
            .send_if_modified(|shown| std::mem::replace(shown, running) != running);
    }

    fn add(&self, line: Line, kind: Kind) {
        let next = {
            let mut log = lock(&self.log);
            log.push(line, LOG_LIMIT);
            log.next()
        };
        self.logged.send_replace(next);
        // After the log, so that whoever waits for the end of a turn finds the answer there.
        let mut turns = lock(&self.turns);
        match kind {
            Kind::Init => turns.begun += 1,
            Kind::Result => turns.answered = turns.begun,
            Kind::Other => {}
        }
        self.show(&turns);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Kind {
    Init,
    Result,
    Other,
}

/// Never waits for anyone but Jack: a full pipe would stop Jack in the middle of its work.
async fn read_lines(pipe: impl AsyncRead + Unpin, limit: usize, mut found: impl FnMut(Line, Kind)) {
    let mut pipe = BufReader::with_capacity(64 * 1024, pipe);
    let mut line = Vec::new();
    let mut bytes = 0;
    loop {
        // An error here is an end too: there is nothing more to read.
        let chunk = pipe.fill_buf().await.unwrap_or_default();
        let at_end = chunk.is_empty();
        let newline = chunk.iter().position(|b| *b == b'\n');
        let part = &chunk[..newline.unwrap_or(chunk.len())];
        bytes += part.len();
        line.extend_from_slice(&part[..part.len().min(limit - line.len())]);
        let used = part.len() + usize::from(newline.is_some());
        pipe.consume(used);
        if newline.is_some() || at_end {
            if bytes > 0 {
                let (line, kind) = parse(std::mem::take(&mut line), bytes);
                found(line, kind);
            }
            bytes = 0;
        }
        if at_end {
            return;
        }
    }
}

/// `bytes` is the real length, of which `line` may be only the beginning.
fn parse(line: Vec<u8>, bytes: usize) -> (Line, Kind) {
    #[derive(Deserialize)]
    struct Head {
        #[serde(default)]
        r#type: Value,
        #[serde(default)]
        subtype: Value,
    }

    let dropped = |why| Line::Dropped {
        why,
        bytes: bytes as u64,
    };
    if bytes > line.len() {
        // The turn is over all the same. Jack writes the type first.
        let result = line.starts_with(br#"{"type":"result""#);
        let kind = if result { Kind::Result } else { Kind::Other };
        return (dropped(Dropped::TooLong), kind);
    }
    let Ok(text) = String::from_utf8(line) else {
        return (dropped(Dropped::NotUtf8), Kind::Other);
    };
    // serde would also take an array for the struct.
    let head = text.trim_start().starts_with('{');
    let head = head.then(|| serde_json::from_str::<Head>(&text).ok());
    let Some(head) = head.flatten() else {
        return (dropped(Dropped::NotAMessage), Kind::Other);
    };
    let kind = match head.r#type.as_str() {
        Some("system") if head.subtype == "init" => Kind::Init,
        Some("result") => Kind::Result,
        _ => Kind::Other,
    };
    (Line::Message(text.into()), kind)
}

async fn keep_tail(mut pipe: impl AsyncRead + Unpin, shared: Arc<Shared>) {
    let mut chunk = vec![0; 8 * 1024];
    while let Ok(count @ 1..) = pipe.read(&mut chunk).await {
        let mut tail = lock(&shared.stderr);
        tail.extend(&chunk[..count]);
        let extra = tail.len().saturating_sub(STDERR_LIMIT);
        tail.drain(..extra);
    }
}

/// Ends when nobody can send any more, or when Jack closed its input.
async fn write(mut stdin: ChildStdin, mut queue: mpsc::Receiver<Vec<u8>>) {
    while let Some(line) = queue.recv().await {
        if stdin.write_all(&line).await.is_err() {
            return;
        }
    }
}

struct Parts {
    stop: watch::Receiver<bool>,
    stdin: JoinHandle<()>,
    stdout: JoinHandle<()>,
    stderr: JoinHandle<()>,
}

async fn own(mut child: Child, pid: u32, mut parts: Parts, shared: Arc<Shared>, times: Times) {
    let mut family = Family::new(pid);
    let mut in_turn = shared.in_turn.subscribe();
    let mut look = interval(times.look);
    look.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let mut status = loop {
        let turn = *in_turn.borrow_and_update();
        tokio::select! {
            status = child.wait() => break Some(status),
            _ = parts.stop.changed() => break None,
            // A Jack that takes no input can do nothing more for anyone.
            _ = &mut parts.stdin => break None,
            _ = look.tick(), if turn => family.look(),
            // A command that goes on in the background is there at the end of its turn.
            _ = in_turn.changed() => family.look(),
        }
    };
    let asked = *shared.stop.borrow();

    // Without the sender and the writer, Jack's standard input is closed. The writer may be stuck in
    // the middle of a line; Jack skips a line that it cannot read.
    lock(&shared.prompts).take();
    if !parts.stdin.is_finished() {
        parts.stdin.abort();
        let _ = (&mut parts.stdin).await;
    }
    for (patience, signal) in [(times.close, libc::SIGTERM), (times.term, libc::SIGKILL)] {
        if status.is_none() {
            status = wait(&mut child, &mut family, patience).await;
        }
        // No number means that the process is gone, and then the number may be another one's.
        if let (None, Some(pid)) = (&status, child.id()) {
            // SAFETY: only sends a signal.
            unsafe { libc::kill(-(pid as i32), signal) };
        }
    }
    let status = match status {
        Some(status) => status,
        None => child.wait().await,
    };
    family.look();

    // Another process may still hold the other end of a pipe, so this cannot wait for its end.
    let deadline = Instant::now() + times.settle;
    for pipe in [&mut parts.stdout, &mut parts.stderr] {
        if tokio::time::timeout_at(deadline, &mut *pipe).await.is_err() {
            pipe.abort();
            let _ = pipe.await;
        }
    }
    let mut leftovers = family.left();
    while !leftovers.is_empty() && Instant::now() < deadline {
        sleep(LOOK_WHILE_ENDING.min(times.settle)).await;
        leftovers = family.left();
    }

    let in_turn = {
        let mut turns = lock(&shared.turns);
        let running = turns.running();
        turns.answered = turns.prompts;
        shared.show(&turns);
        running
    };
    shared.end.send_replace(Some(Arc::new(End {
        asked,
        in_turn,
        status: status.ok(),
        leftovers,
    })));
}

/// `None` if Jack still runs after this time.
async fn wait(
    child: &mut Child,
    family: &mut Family,
    patience: Duration,
) -> Option<std::io::Result<ExitStatus>> {
    let deadline = Instant::now() + patience;
    loop {
        family.look();
        let left = deadline.saturating_duration_since(Instant::now());
        match timeout(left.min(LOOK_WHILE_ENDING), child.wait()).await {
            Ok(status) => return Some(status),
            Err(_) if left.is_zero() => return None,
            Err(_) => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn read(input: &[u8], limit: usize) -> Vec<(Line, Kind)> {
        let mut found = Vec::new();
        read_lines(input, limit, |line, kind| found.push((line, kind))).await;
        found
    }

    fn dropped(why: Dropped, bytes: u64) -> Line {
        Line::Dropped { why, bytes }
    }

    #[tokio::test]
    async fn a_session_reads_on_after_a_bad_line() {
        let long = format!("{{\"type\":\"user\",\"x\":\"{}\"}}", "x".repeat(200_000));
        let last = r#"{"type":"result","subtype":"success"}"#;
        let input = [
            long.as_bytes(),
            b"\n\nnot json\n{\"type\":\"a\xff\"}\n[\"system\",\"init\"]\n7\n",
            b"{\"type\":\"system\",\"subtype\":\"init\"}\r\n{}\n{\"type\":\"resu\n",
            last.as_bytes(),
        ]
        .concat();
        let found = read(&input, 1000).await;
        let kinds: Vec<Kind> = found.iter().map(|(_, kind)| *kind).collect();
        let lines: Vec<Line> = found.into_iter().map(|(line, _)| line).collect();
        assert_eq!(lines[0], dropped(Dropped::TooLong, long.len() as u64));
        assert_eq!(lines[1], dropped(Dropped::NotAMessage, 8));
        assert_eq!(lines[2], dropped(Dropped::NotUtf8, 13));
        assert_eq!(lines[3], dropped(Dropped::NotAMessage, 17));
        assert_eq!(lines[4], dropped(Dropped::NotAMessage, 1));
        assert!(matches!(lines[5], Line::Message(_)));
        assert_eq!(lines[6], Line::Message("{}".into()));
        assert_eq!(lines[7], dropped(Dropped::NotAMessage, 13));
        assert_eq!(lines[8], Line::Message(last.into()));
        assert_eq!(lines.len(), 9);
        assert_eq!(kinds[5], Kind::Init);
        assert_eq!(kinds[8], Kind::Result);
        assert_eq!(kinds.iter().filter(|k| **k != Kind::Other).count(), 2);
    }

    #[tokio::test]
    async fn a_session_line_may_be_as_long_as_the_limit() {
        let line = r#"{"type":"result"}"#;
        let input = format!("{line}\n{line}");
        let whole = read(input.as_bytes(), line.len()).await;
        assert_eq!(whole, vec![(Line::Message(line.into()), Kind::Result); 2]);
        // One that is too long still ends the turn.
        let cut = read(input.as_bytes(), line.len() - 1).await;
        let expected = dropped(Dropped::TooLong, line.len() as u64);
        assert_eq!(cut, vec![(expected, Kind::Result); 2]);
    }

    #[test]
    fn a_session_log_forgets_the_oldest_lines() {
        let line = |text: &str| Line::Message(text.into());
        let mut log = Log::default();
        for text in ["a", "b", "c"] {
            log.push(line(text), 2 * (LINE_COST + 1));
        }
        assert_eq!((log.first, log.next()), (1, 3));
        assert_eq!(log.lines, [line("b"), line("c")]);
        log.push(line(&"x".repeat(1000)), 200);
        assert_eq!((log.first, log.next(), log.size), (4, 4, 0));
    }
}
