//! One running Jack: its three pipes, its private line and its end.
//!
//! One task owns the process and nothing else waits for it. So as long as that task has not seen the
//! end, the process number still belongs to Jack, and only then does it send a signal.

use std::collections::VecDeque;
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::process::{ExitStatus, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use jack_pilot_proto::wire::{drop_reason, dropped_type, error_code, PilotMessage};
use jack_pilot_proto::MAX_DAEMON_FRAME;
use serde::de::{DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, Command};
use tokio::runtime::Handle;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{interval, sleep, timeout, timeout_at, Instant, MissedTickBehavior};
use uuid::Uuid;

use super::approvals::{Approvals, Damaged};
use super::children::{Family, Leftover};
use super::folder::Identity;
use super::interrupt::Stops;
use super::log::{note, Effect, Entry, History, Recorder, Writer};
use super::source::{Event, Source};
use super::{recover, Error, ErrorKind};
use crate::admin::printable;
use crate::events;
use crate::jack::{bridge, launch, version};

/// A line can hold a whole file. A longer one is dropped, because no client could take it. The rest is
/// for what a frame has around it.
pub(super) const LINE_LIMIT: usize = MAX_DAEMON_FRAME - 1024;
/// How deep a message may be nested. Readers in Rust stop at 128, and the frame is around it.
const DEPTH: u8 = 120;
const STDERR_LIMIT: usize = 64 * 1024;
/// How much of it goes to the log on this Mac if Jack ends at once, in characters.
const STDERR_NOTED: usize = 1000;
/// Prompts that wait for the pipe. Jack reads ahead, so normally none does.
const QUEUE: usize = 16;
/// How often to look for new child processes while Jack ends.
const LOOK_WHILE_ENDING: Duration = Duration::from_millis(100);

/// How long Jack's output or its end waits for a change of the note about it.
const NOTE_PATIENCE: Duration = Duration::from_secs(2);

/// The error of a start in another folder than the one that was checked. A new process can report only
/// a number, and the system uses this one for much the same: a folder that is no longer what it was.
pub(super) const REPLACED: i32 = libc::ESTALE;

/// How patient a session is.
#[derive(Clone, Copy, Debug)]
pub struct Times {
    /// From Jack's start to its first message. Jack writes it only when its MCP servers have answered, and
    /// one that has to be downloaded first can take a minute. A client waits two minutes for its answer,
    /// and the checks before the start and the end of a Jack that says nothing, with what it had started,
    /// need a part of that.
    pub first: Duration,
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
            first: Duration::from_secs(75),
            close: Duration::from_secs(10),
            term: Duration::from_secs(5),
            settle: Duration::from_secs(1),
            look: Duration::from_secs(2),
        }
    }
}

/// One line of Jack's output.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Line {
    /// A JSON object that every client can read.
    Message(String),
    /// Not usable. Its text is gone.
    Dropped { why: Dropped, bytes: u64 },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Dropped {
    TooLong,
    NotUtf8,
    NotAMessage,
}

impl Line {
    /// What clients get. For a dropped line it is a message of the daemon's own, so that they can show
    /// that something is missing, and that a turn is over although its `result` is gone.
    fn into_msg(self, effect: &Effect) -> String {
        let (why, bytes) = match self {
            Self::Message(text) => return text,
            Self::Dropped { why, bytes } => (why, bytes),
        };
        let why = match why {
            Dropped::TooLong => drop_reason::TOO_LONG,
            Dropped::NotUtf8 => drop_reason::NOT_UTF8,
            Dropped::NotAMessage => drop_reason::NOT_A_MESSAGE,
        };
        let was = match effect {
            Effect::Init => Some(dropped_type::INIT),
            Effect::Result => Some(dropped_type::RESULT),
            _ => None,
        };
        let message = PilotMessage::LineDropped {
            why: why.into(),
            bytes,
            was: was.map(Into::into),
        };
        message.to_msg().to_string()
    }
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
    /// Whether a turn was still running, so that its answer never came, or a prompt was left that Jack
    /// never got. Also true if the answer came, but the disk did not take it in time. The session's log
    /// has it then as soon as the disk works again, and does not call the turn lost.
    pub in_turn: bool,
    /// `None` only if the system did not tell.
    pub status: Option<ExitStatus>,
    /// Processes that Jack started and that still run. Nobody stops them: some are meant to go on, and
    /// other sessions may use them. After a crash, those that started just before it can be missing. Only
    /// what a refused start leaves behind is ended, see `children.rs`.
    pub leftovers: Vec<Leftover>,
}

/// The end of what Jack wrote to standard error.
type Tail = Arc<Mutex<VecDeque<u8>>>;

fn text(tail: &Tail) -> String {
    let mut tail = lock(tail);
    String::from_utf8_lossy(tail.make_contiguous()).into_owned()
}

struct Shared {
    /// `None` once no more prompts are taken.
    prompts: Mutex<Option<mpsc::Sender<Vec<u8>>>>,
    recorder: Recorder,
    /// Jack's private line. `None` if this Jack never had one.
    line: Option<bridge::Line>,
    approvals: Arc<Approvals>,
    stops: Stops,
    /// The last turn has its result, and nothing of another one has come yet. Only for [`Shared::take`].
    idle: AtomicBool,
    stderr: Tail,
    stop: watch::Sender<bool>,
    end: watch::Sender<Option<Arc<End>>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Shared {
    /// What a person should hear about a message of Jack's. Whoever stops a session knows that its turn ends.
    fn attention(&self, line: &Line, effect: &Effect) -> Option<events::Kind> {
        if *effect != Effect::Result || *self.stop.borrow() {
            return None;
        }
        match line {
            Line::Message(result) => events::Kind::of_result(result),
            // The turn is over, and its answer is missing.
            Line::Dropped { .. } => Some(events::Kind::Problem),
        }
    }

    /// Whether this is the first of a turn that Jack began by itself. A turn for a prompt begins with an `init`.
    fn begins_own_turn(&self, event: &Event) -> bool {
        let is_idle = |is| self.idle.swap(is, Ordering::Relaxed);
        match event {
            Event::Message(_, Effect::Init) => {
                is_idle(false);
                false
            }
            // One without anything before it is a turn too, but then that is over already.
            Event::Message(_, Effect::Result) => {
                is_idle(true);
                false
            }
            Event::Message(Line::Message(text), _) => {
                self.idle.load(Ordering::Relaxed) && is_assistant(text) && is_idle(false)
            }
            Event::Asks(_) => is_idle(false),
            _ => false,
        }
    }

    /// Nothing more comes from the private line.
    fn line_ended(&self) {
        self.approvals.end();
        self.stops.line_ended();
    }

    /// Fails if the private line has to end, with the reason.
    async fn take(&self, event: Event) -> Result<(), Damaged> {
        if self.begins_own_turn(&event) {
            self.recorder.pilot(&PilotMessage::TurnStarted);
        }
        match event {
            Event::Message(line, effect) => {
                let attention = self.attention(&line, &effect);
                let msg = line.into_msg(&effect);
                self.recorder.jack(msg, effect, attention).await;
            }
            Event::Asks(request) => self.approvals.asked(request).await?,
            Event::Closed(closed) => self.approvals.closed(&closed)?,
            Event::Refused { code, reference } => {
                // Jack does not name what it refuses here, but it says `busy` to nothing else.
                let is_interrupt = reference
                    .as_deref()
                    .map_or(code == error_code::BUSY, |id| id == bridge::INTERRUPT);
                if is_interrupt {
                    self.stops.refused();
                }
                self.approvals.refused(&code, reference.as_deref())?;
            }
            Event::LineEnded => self.line_ended(),
        }
        Ok(())
    }
}

/// Why there is no new Jack.
pub(super) enum Failed {
    Start(std::io::Error),
    /// The daemon does not understand it.
    NotSupported {
        /// If its first message has one.
        version: Option<String>,
        /// For the log on this Mac.
        why: String,
    },
    /// It did not say its first message in time.
    Silent {
        /// For the log on this Mac.
        why: String,
    },
}

impl From<std::io::Error> for Failed {
    fn from(e: std::io::Error) -> Self {
        Self::Start(e)
    }
}

impl From<anyhow::Error> for Failed {
    fn from(e: anyhow::Error) -> Self {
        Self::Start(std::io::Error::other(format!("{e:#}")))
    }
}

impl Failed {
    /// Adds what Jack wrote to standard error, which may be the reason.
    fn with(self, said: &str) -> Self {
        match self {
            Self::Start(e) => Self::Start(std::io::Error::other(format!("{e}; it said: {said}"))),
            Self::NotSupported { version, why } => Self::NotSupported {
                version,
                why: format!("{why}; it said: {said}"),
            },
            Self::Silent { why } => Self::Silent {
                why: format!("{why}; it said: {said}"),
            },
        }
    }
}

/// How to start Jack.
pub(super) struct Start<'a> {
    /// The same each time.
    pub command: &'a dyn Fn() -> std::process::Command,
    /// Whether this Jack has said that it takes a private line.
    pub bridge: bool,
}

/// A Jack that has begun.
struct Begun {
    child: Child,
    pid: u32,
    stdin: ChildStdin,
    source: Source,
    line: Option<bridge::Line>,
    stderr: JoinHandle<()>,
    tail: Tail,
    /// Whether it has said its first message.
    ready: bool,
}

/// A handle. The process goes on without it.
pub(super) struct Process {
    pid: u32,
    shared: Arc<Shared>,
}

impl Process {
    /// Fails with [`REPLACED`] if the command's folder is not `folder`. What Jack writes goes to `log`, after
    /// the message that Jack runs. `resumed` is for that one. `dir` is the own folder of the session `id`.
    /// After an error Jack does not run, and nothing is in the log. What Jack had started is ended or named
    /// in the log on this Mac, if it was seen while Jack ran. One that starts between the last look and
    /// Jack's end is missed.
    ///
    /// Returns when Jack has said its first message and the daemon understands it, so no prompt gets to
    /// one that was not checked. One that ends by itself without a message is a session that has ended.
    ///
    /// If Jack refuses the private line although it said that it takes one, the same command runs once more
    /// without it. Jack denies then what it would ask.
    ///
    /// Waits for Jack and for the disk, and needs a Tokio runtime.
    pub fn spawn(
        start: &Start,
        folder: Identity,
        times: Times,
        mut log: Writer,
        resumed: bool,
        dir: &Path,
        id: Uuid,
    ) -> Result<Self, Failed> {
        // For both starts together.
        let deadline = Instant::now() + times.first;
        let mut bridge = start.bridge;
        let begun = loop {
            let started = Entry::pilot(&PilotMessage::SessionStarted {
                resumed,
                approvals: Some(bridge),
            });
            let commit = |first: Option<String>| {
                let first = first.map(|text| Entry::jack(text, Effect::Init));
                log.commit([&started].into_iter().chain(&first))
            };
            match begin(start, bridge, folder, (&times, deadline), commit, dir, id)? {
                Some(begun) => break begun,
                None => {
                    bridge = false;
                    note(&format!(
                        "the Jack of session {id} refused the private line that it had said it takes, so it \
                         was started once more without it"
                    ));
                }
            }
        };
        let Begun {
            child,
            pid,
            stdin,
            mut source,
            line,
            stderr,
            tail,
            ready,
        } = begun;

        let (prompts, queue) = mpsc::channel(QUEUE);
        let recorder = Recorder::new(log);
        let shared = Arc::new(Shared {
            // One that has ended already takes none.
            prompts: Mutex::new(ready.then_some(prompts)),
            approvals: Arc::new(Approvals::new(line.clone(), recorder.clone())),
            recorder,
            line,
            stops: Stops::default(),
            // The first `init` has come.
            idle: AtomicBool::new(false),
            stderr: tail,
            stop: watch::Sender::new(false),
            end: watch::Sender::new(None),
        });
        let reader = shared.clone();
        let parts = Parts {
            dir: dir.into(),
            ready,
            // Before anyone can ask for the end, so that no request is missed.
            stop: shared.stop.subscribe(),
            line_ended: source.ended(),
            stdin: tokio::spawn(write(stdin, queue)),
            messages: tokio::spawn(async move {
                while let Ok(Some(event)) = source.next().await {
                    if let Err(why) = reader.take(event).await {
                        source.line_ends(why);
                        reader.line_ended();
                    }
                }
            }),
            stderr,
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

    /// A place in Jack's input for one prompt, so that nothing is written down for a Jack that takes none.
    pub fn reserve(&self) -> Result<Slot, Error> {
        let refused = || match self.state() {
            State::Stopped => Error::new(ErrorKind::NotRunning, "Jack has ended"),
            _ => Error::new(ErrorKind::Busy, "the session is stopping"),
        };
        if self.state() != State::Running {
            return Err(refused());
        }
        // A statement of its own, because `refused` takes the same lock.
        let prompts = lock(&self.shared.prompts).clone();
        let prompts = prompts.ok_or_else(refused)?;
        prompts.try_reserve_owned().map(Slot).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => {
                Error::new(ErrorKind::Busy, "Jack does not read its input")
            }
            mpsc::error::TrySendError::Closed(_) => refused(),
        })
    }

    /// Jack's private line, which can have ended. `None` if this Jack never had one.
    pub fn line(&self) -> Option<&bridge::Line> {
        self.shared.line.as_ref()
    }

    pub fn approvals(&self) -> &Arc<Approvals> {
        &self.shared.approvals
    }

    pub fn stops(&self) -> &Stops {
        &self.shared.stops
    }

    pub fn recorder(&self) -> &Recorder {
        &self.shared.recorder
    }

    pub fn history(&self) -> &Arc<History> {
        self.shared.recorder.history()
    }

    /// Asks for the end. It comes even if nobody waits for it.
    pub fn stop(&self) {
        self.shared.stop.send_replace(true);
    }

    pub fn end(&self) -> watch::Receiver<Option<Arc<End>>> {
        self.shared.end.subscribe()
    }

    pub fn stderr(&self) -> String {
        text(&self.shared.stderr)
    }
}

/// Starts Jack once and waits for its first message, which `commit` writes down, or `None` if Jack ended
/// without one. `None` if Jack refuses the private line; nothing is written down then.
fn begin(
    start: &Start,
    bridge: bool,
    folder: Identity,
    (times, deadline): (&Times, Instant),
    commit: impl FnOnce(Option<String>) -> anyhow::Result<()>,
    dir: &Path,
    id: Uuid,
) -> Result<Option<Begun>, Failed> {
    let mut command = Command::from((start.command)());
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0);
    // SAFETY: the closure makes only system calls that are allowed between fork and exec, and creates an
    // error from a number, which allocates nothing.
    unsafe {
        command.pre_exec(move || {
            // The process is in its folder by now and cannot be moved out of it by a new name.
            if !folder.is_current_folder() {
                return Err(std::io::Error::from_raw_os_error(REPLACED));
            }
            Ok(())
        });
    }
    launch::keep_files_away(command.as_std_mut());
    let line = if bridge {
        let (ours, jacks) = bridge::pair()?;
        Some((bridge::Line::open(ours)?, jacks))
    } else {
        None
    };
    if let Some((_, jacks)) = &line {
        let end = jacks.as_raw_fd();
        command.args(launch::bridge_option(end));
        // After the one that marks them all, and only in the process that becomes this Jack.
        // SAFETY: as above.
        unsafe {
            command.pre_exec(move || {
                if libc::fcntl(end, libc::F_SETFD, 0) < 0 {
                    return Err(std::io::Error::last_os_error());
                }
                Ok(())
            });
        }
    }
    let mut child = command.spawn()?;
    let missing = || std::io::Error::other("a pipe is missing");
    let pid = child.id().ok_or_else(missing)?;
    let stdin = child.stdin.take().ok_or_else(missing)?;
    let stdout = child.stdout.take().ok_or_else(missing)?;
    let stderr = child.stderr.take().ok_or_else(missing)?;
    let mut source = Source::new(stdout);
    let line = line.map(|((to, from), jacks)| {
        // With a copy of Jack's end left here, the line would not end with Jack.
        drop(jacks);
        source.listen(to.clone(), from);
        to
    });
    let runtime = Handle::current();
    let tail = Tail::default();
    let mut stderr = tokio::spawn(keep_tail(stderr, tail.clone()));
    let mut family = Family::new(pid);
    let mut wait = || {
        // First, so that the next daemon finds this Jack if this one dies while it waits.
        recover::write_down(dir, pid)?;
        let first = first_message(&mut child, &mut source, &mut family, times, deadline, id);
        let first = runtime.block_on(first)?;
        if first.is_some() {
            // If `jack` is a script, it can have become another program since its start. Now it is the
            // one that stays.
            runtime.block_on(on_disk(dir.into(), recover::renew));
        }
        Ok(first)
    };
    let first: Result<Option<String>, Failed> = wait();
    let silent = !matches!(first, Ok(Some(_)));
    if bridge && silent && matches!(child.try_wait(), Ok(Some(_))) {
        runtime.block_on(finished(&stderr, times.settle));
        if launch::refuses_bridge(&text(&tail)) {
            return Ok(None);
        }
    }
    let ready = first.and_then(|first| {
        let ready = first.is_some();
        commit(first)?;
        Ok(ready)
    });
    let failed = match ready {
        Ok(ready) => {
            return Ok(Some(Begun {
                child,
                pid,
                stdin,
                source,
                line,
                stderr,
                tail,
                ready,
            }))
        }
        Err(failed) => failed,
    };
    drop(stdin);
    // It has no prompt, so there is nothing that it would have to finish.
    let ended = end(&mut child, &mut family, None, times.term, times.term);
    let _ = runtime.block_on(ended);
    family.look_without_jack();
    for line in family.end(times.term) {
        note(&format!("after the refused start of session {id}: {line}"));
    }
    // Last, because one of those can hold the pipe.
    let _ = runtime.block_on(async { timeout(times.settle, &mut stderr).await });
    Err(failed.with(&shorten(&text(&tail))))
}

/// Waits until the task is done, or for this time.
async fn finished(task: &JoinHandle<()>, limit: Duration) {
    let deadline = Instant::now() + limit;
    while !task.is_finished() && Instant::now() < deadline {
        sleep(Duration::from_millis(2)).await;
    }
}

/// See [`Process::reserve`].
pub(super) struct Slot(mpsc::OwnedPermit<Vec<u8>>);

impl Slot {
    /// Without waiting. If Jack ends now, the prompt is lost like one that it was working on.
    pub fn send(self, text: &str) {
        let content = json!([{ "type": "text", "text": text }]);
        let line = json!({ "type": "user", "message": { "role": "user", "content": content } });
        self.0.send(format!("{line}\n").into_bytes());
    }
}

/// The lines from a pipe or a socket, without the empty ones.
pub(super) struct Lines<R> {
    pipe: BufReader<R>,
    limit: usize,
    level: usize,
    /// The one that is being read.
    now: Raw,
}

/// A line as it came.
#[derive(Default)]
pub(super) struct Raw {
    pub line: Vec<u8>,
    /// The real length, of which `line` may be only the beginning.
    pub bytes: usize,
    /// Only for one that is cut.
    kind: Option<Kind>,
}

impl Raw {
    pub fn whole(text: &str) -> Self {
        Self {
            line: text.into(),
            bytes: text.len(),
            kind: None,
        }
    }

    pub fn is_cut(&self) -> bool {
        self.bytes > self.line.len()
    }

    /// Of one that is cut. Its turn is over all the same.
    pub fn effect(&self) -> Effect {
        match &self.kind {
            Some(kind) if kind.found == b"result" => Effect::Result,
            _ => Effect::None,
        }
    }
}

impl<R: AsyncRead + Unpin> Lines<R> {
    /// `level` is how deep the fields of a message are in a line: 1 if the line is the message.
    pub fn new(pipe: R, limit: usize, level: usize) -> Self {
        Self {
            pipe: BufReader::with_capacity(64 * 1024, pipe),
            limit,
            level,
            now: Raw::default(),
        }
    }

    /// Nothing is lost if the caller stops waiting.
    pub async fn next(&mut self) -> Option<Raw> {
        loop {
            // An error here is an end too: there is nothing more to read.
            let chunk = self.pipe.fill_buf().await.unwrap_or_default();
            let at_end = chunk.is_empty();
            let newline = chunk.iter().position(|b| *b == b'\n');
            let part = &chunk[..newline.unwrap_or(chunk.len())];
            let now = &mut self.now;
            now.bytes += part.len();
            if now.bytes > self.limit {
                let (level, begin) = (self.level, &now.line);
                let kind = now.kind.get_or_insert_with(|| Kind::new(level, begin));
                kind.read(part);
            }
            let room = self.limit - now.line.len();
            now.line.extend_from_slice(&part[..part.len().min(room)]);
            let used = part.len() + usize::from(newline.is_some());
            self.pipe.consume(used);
            if self.now.bytes > 0 && (newline.is_some() || at_end) {
                return Some(std::mem::take(&mut self.now));
            }
            if at_end {
                return None;
            }
        }
    }
}

/// Finds the `type` of a message while its line goes by, for one that is too long to keep. It can be anywhere:
/// Jack sorts the fields of what it writes to its private line.
struct Kind {
    level: usize,
    depth: usize,
    in_text: bool,
    escaped: bool,
    /// The beginning of the last text.
    text: Vec<u8>,
    is_type: bool,
    found: Vec<u8>,
}

impl Kind {
    /// Longer than each of the two words that count.
    const TEXT: usize = 8;

    fn new(level: usize, begin: &[u8]) -> Self {
        let mut new = Self {
            level,
            depth: 0,
            in_text: false,
            escaped: false,
            text: Vec::new(),
            is_type: false,
            found: Vec::new(),
        };
        new.read(begin);
        new
    }

    fn read(&mut self, part: &[u8]) {
        for byte in part {
            if self.in_text {
                match byte {
                    b'"' if !self.escaped => self.in_text = false,
                    _ if self.text.len() < Self::TEXT => self.text.push(*byte),
                    _ => {}
                }
                self.escaped = *byte == b'\\' && !self.escaped;
                continue;
            }
            let here = self.depth == self.level;
            match byte {
                b'"' => {
                    self.in_text = true;
                    self.text.clear();
                }
                b':' if here => self.is_type = self.text == b"type",
                b',' | b'}' if here && self.is_type => {
                    self.found = std::mem::take(&mut self.text);
                    self.is_type = false;
                }
                _ => {}
            }
            match byte {
                b'{' | b'[' => self.depth += 1,
                b'}' | b']' => self.depth = self.depth.saturating_sub(1),
                _ => {}
            }
        }
    }
}

/// Reads a value and keeps nothing, with the levels that may still be below it. serde skips unknown
/// fields without looking into their strings and numbers. A client that does look would fail at such a
/// message, and again at the same one after each new connect.
#[derive(Clone, Copy)]
struct Readable(u8);

impl Readable {
    fn deeper<E: serde::de::Error>(self) -> Result<Self, E> {
        let left = self.0.checked_sub(1);
        left.map(Self).ok_or_else(|| E::custom("nested too deep"))
    }
}

impl<'de> DeserializeSeed<'de> for Readable {
    type Value = ();

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<(), D::Error> {
        deserializer.deserialize_any(self)
    }
}

impl<'de> Visitor<'de> for Readable {
    type Value = ();

    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("JSON")
    }

    fn visit_unit<E>(self) -> Result<(), E> {
        Ok(())
    }

    fn visit_bool<E>(self, _: bool) -> Result<(), E> {
        Ok(())
    }

    fn visit_i64<E>(self, _: i64) -> Result<(), E> {
        Ok(())
    }

    fn visit_u64<E>(self, _: u64) -> Result<(), E> {
        Ok(())
    }

    fn visit_f64<E>(self, _: f64) -> Result<(), E> {
        Ok(())
    }

    fn visit_str<E>(self, _: &str) -> Result<(), E> {
        Ok(())
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        let inner = self.deeper()?;
        while seq.next_element_seed(inner)?.is_some() {}
        Ok(())
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<(), A::Error> {
        let inner = self.deeper()?;
        while map.next_key_seed(inner)?.is_some() {
            map.next_value_seed(inner)?;
        }
        Ok(())
    }
}

pub(super) fn is_readable(text: &str) -> bool {
    let mut json = serde_json::Deserializer::from_str(text);
    Readable(DEPTH).deserialize(&mut json).is_ok()
}

pub(super) fn parse(raw: &Raw) -> (Line, Effect) {
    #[derive(Deserialize)]
    struct Head {
        #[serde(default)]
        r#type: Value,
        #[serde(default)]
        subtype: Value,
    }

    let dropped = |why| Line::Dropped {
        why,
        bytes: raw.bytes as u64,
    };
    if raw.is_cut() {
        return (dropped(Dropped::TooLong), raw.effect());
    }
    let Ok(text) = std::str::from_utf8(&raw.line) else {
        return (dropped(Dropped::NotUtf8), Effect::None);
    };
    // serde would also take an array for the struct.
    let head = text.trim_start().starts_with('{');
    let head = head.then(|| serde_json::from_str::<Head>(text).ok());
    let Some(head) = head.flatten() else {
        return (dropped(Dropped::NotAMessage), Effect::None);
    };
    let kind = head.r#type.as_str().unwrap_or_default();
    let effect = match kind {
        "system" if head.subtype == "init" => Effect::Init,
        "result" => Effect::Result,
        _ => Effect::None,
    };
    // Messages with such a name are the daemon's own, and clients believe them.
    if kind.starts_with("pilot_") || !is_readable(text) {
        return (dropped(Dropped::NotAMessage), effect);
    }
    (Line::Message(text.trim().into()), effect)
}

fn is_assistant(message: &str) -> bool {
    #[derive(Deserialize)]
    struct Head {
        #[serde(default)]
        r#type: Value,
    }
    serde_json::from_str::<Head>(message).is_ok_and(|head| head.r#type == "assistant")
}

/// Waits for Jack's first message. `None` if Jack ended by itself and said nothing. Meanwhile it looks for
/// what Jack starts, its MCP servers first of all.
async fn first_message(
    child: &mut Child,
    source: &mut Source,
    family: &mut Family,
    times: &Times,
    deadline: Instant,
    session: Uuid,
) -> Result<Option<String>, Failed> {
    let mut look = interval(times.look);
    look.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let first = async {
        let line = {
            let line = source.first();
            tokio::pin!(line);
            loop {
                tokio::select! {
                    biased;
                    line = &mut line => break line,
                    // A process that it started can hold the pipe, and then there is no end to read. And no
                    // more looks, because the number is not Jack's any more.
                    _ = child.wait() => break timeout(times.settle, line).await.unwrap_or(Ok(None)),
                    _ = look.tick() => family.look(),
                }
            }
        };
        if let Ok(None) = line {
            let _ = child.wait().await;
        }
        line
    };
    let not_supported = |version, why| Failed::NotSupported { version, why };
    match timeout_at(deadline, first).await {
        Err(_) => {
            // Jack does not name the server either.
            let why = format!(
                "it said nothing for {:?}, and a likely cause is an MCP server that does not answer, \
                 because Jack waits for those first",
                times.first
            );
            Err(Failed::Silent { why })
        }
        Ok(Err(why)) => Err(not_supported(None, why)),
        Ok(Ok(None)) => Ok(None),
        Ok(Ok(Some((Line::Message(first), _)))) => match version::check(&first, session) {
            Ok(()) => Ok(Some(first)),
            Err(why) => {
                let why = format!("its first message is not as expected: {why}");
                Err(not_supported(version::named_in(&first), why))
            }
        },
        Ok(Ok(Some((Line::Dropped { why, bytes }, _)))) => {
            let why = format!("its first line is no message ({why:?}, {bytes} bytes)");
            Err(not_supported(None, why))
        }
    }
}

async fn keep_tail(mut pipe: impl AsyncRead + Unpin, tail: Tail) {
    let mut chunk = vec![0; 8 * 1024];
    while let Ok(count @ 1..) = pipe.read(&mut chunk).await {
        let mut tail = lock(&tail);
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

/// Changes the note about Jack. If the disk does not take it, the session goes on without it.
async fn on_disk(dir: PathBuf, change: fn(&Path) -> anyhow::Result<()>) {
    let changed = tokio::task::spawn_blocking(move || change(&dir));
    let why = match timeout(NOTE_PATIENCE, changed).await {
        Ok(Ok(Err(e))) => format!("{e:#}"),
        Err(_) => "the disk is too slow".into(),
        Ok(_) => return,
    };
    note(&format!("the note about a Jack is not up to date: {why}"));
}

/// Returns why the line is gone, if it is. Only after `settle`, because it also ends with Jack.
async fn line_ended(mut ended: watch::Receiver<Option<String>>, settle: Duration) -> String {
    let why = ended.wait_for(Option::is_some).await;
    let why = why.ok().and_then(|why| why.clone());
    match why {
        Some(why) => {
            sleep(settle).await;
            why
        }
        // There was none, or it was there until the end of all messages.
        None => std::future::pending().await,
    }
}

struct Parts {
    /// The session's own folder.
    dir: PathBuf,
    /// Whether Jack has said its first message.
    ready: bool,
    stop: watch::Receiver<bool>,
    /// Why Jack's private line is gone.
    line_ended: watch::Receiver<Option<String>>,
    stdin: JoinHandle<()>,
    messages: JoinHandle<()>,
    stderr: JoinHandle<()>,
}

async fn own(mut child: Child, pid: u32, mut parts: Parts, shared: Arc<Shared>, times: Times) {
    let mut family = Family::new(pid);
    let mut in_turn = shared.recorder.history().in_turn();
    let mut look = interval(times.look);
    look.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let id = parts.dir.file_name().unwrap_or_default();
    let id = id.to_string_lossy().into_owned();
    let line_ended = line_ended(parts.line_ended.clone(), times.settle);
    tokio::pin!(line_ended);
    let mut told = false;
    let status = loop {
        let turn = *in_turn.borrow_and_update();
        tokio::select! {
            // In this order, so that a Jack that has ended is not told to run on without its line.
            biased;
            status = child.wait() => break Some(status),
            _ = parts.stop.changed() => break None,
            // A Jack that takes no input can do nothing more for anyone.
            _ = &mut parts.stdin => break None,
            _ = look.tick(), if turn => family.look(),
            // A command that goes on in the background is there at the end of its turn.
            _ = in_turn.changed() => family.look(),
            why = &mut line_ended, if !told => {
                told = true;
                note(&format!(
                    "the private line to the Jack of session {id} has ended, and Jack runs on: {why}. Jack \
                     denies from now on whatever it would have to ask"
                ));
                shared.recorder.pilot(&PilotMessage::ApprovalsLost);
            }
        }
    };
    let asked = *shared.stop.borrow();
    if asked && status.is_none() {
        on_disk(parts.dir.clone(), recover::stopping).await;
    }

    // Without the sender and the writer, Jack's standard input is closed. The writer may be stuck in
    // the middle of a line; Jack skips a line that it cannot read.
    lock(&shared.prompts).take();
    if !parts.stdin.is_finished() {
        parts.stdin.abort();
        let _ = (&mut parts.stdin).await;
    }
    let status = end(&mut child, &mut family, status, times.close, times.term).await;
    family.look();

    // Another process may still hold the other end of a pipe, so this cannot wait for its end.
    let deadline = Instant::now() + times.settle;
    for pipe in [&mut parts.messages, &mut parts.stderr] {
        if tokio::time::timeout_at(deadline, &mut *pipe).await.is_err() {
            pipe.abort();
            let _ = pipe.await;
        }
    }
    // Whoever still has the session would keep the line open. And nobody can answer any more.
    shared.approvals.end();
    let mut leftovers = family.left();
    while !leftovers.is_empty() && Instant::now() < deadline {
        sleep(LOOK_WHILE_ENDING.min(times.settle)).await;
        leftovers = family.left();
    }

    if !asked && !parts.ready {
        // Nothing else says why. The reason comes last, after what Jack always says.
        let how = status
            .as_ref()
            .map_or("unknown".into(), ToString::to_string);
        let said = shorten(&text(&shared.stderr));
        note(&format!(
            "the Jack of session {id} ended before it was ready ({how}): {said}"
        ));
    }
    let in_turn = shared.recorder.end(asked).await;
    shared.end.send_replace(Some(Arc::new(End {
        asked,
        in_turn,
        status: status.ok(),
        leftovers,
    })));
}

/// Waits for Jack's end and helps with signals: SIGTERM after the time `close`, and SIGKILL after `term`
/// more. `status` is its end if that was seen already.
async fn end(
    child: &mut Child,
    family: &mut Family,
    mut status: Option<std::io::Result<ExitStatus>>,
    close: Duration,
    term: Duration,
) -> std::io::Result<ExitStatus> {
    for (patience, signal) in [(close, libc::SIGTERM), (term, libc::SIGKILL)] {
        if status.is_none() {
            status = wait(child, family, patience).await;
        }
        // No number means that the process is gone, and then the number may be another one's.
        if let (None, Some(pid)) = (&status, child.id()) {
            // SAFETY: only sends a signal.
            unsafe { libc::kill(-(pid as i32), signal) };
        }
    }
    match status {
        Some(status) => status,
        None => child.wait().await,
    }
}

/// The end of a text, on one line and safe for a terminal.
fn shorten(text: &str) -> String {
    let text = text.trim();
    let cut = text.char_indices().rev().nth(STDERR_NOTED - 1);
    match cut {
        Some((at @ 1.., _)) => format!("... {}", printable(&text[at..])),
        _ => printable(text),
    }
}

/// `None` if Jack still runs after this time.
async fn wait(
    child: &mut Child,
    family: &mut Family,
    patience: Duration,
) -> Option<std::io::Result<ExitStatus>> {
    let deadline = Instant::now() + patience;
    loop {
        // No number means that its end was seen already, and then the number may be another one's.
        if child.id().is_some() {
            family.look();
        }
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

    async fn read(input: &[u8], limit: usize) -> Vec<(Line, Effect)> {
        let mut lines = Lines::new(input, limit, 1);
        let mut found = Vec::new();
        while let Some(raw) = lines.next().await {
            found.push(parse(&raw));
        }
        found
    }

    fn dropped(why: Dropped, bytes: u64) -> Line {
        Line::Dropped { why, bytes }
    }

    #[test]
    fn a_dropped_line_is_told_in_the_shared_format() {
        for (why, effect, expected) in [
            (
                Dropped::TooLong,
                Effect::Result,
                r#"{"bytes":7,"type":"pilot_line_dropped","was":"result","why":"too_long"}"#,
            ),
            (
                Dropped::NotUtf8,
                Effect::None,
                r#"{"bytes":7,"type":"pilot_line_dropped","why":"not_utf8"}"#,
            ),
            (
                Dropped::NotAMessage,
                Effect::Init,
                r#"{"bytes":7,"type":"pilot_line_dropped","was":"init","why":"not_a_message"}"#,
            ),
        ] {
            let msg = dropped(why, 7).into_msg(&effect);
            assert_eq!(msg, expected);
            // Read back from the log, it means the same.
            assert_eq!(Effect::of(&serde_json::from_str(&msg).unwrap()), effect);
        }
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
        let kinds: Vec<Effect> = found.iter().map(|(_, kind)| kind.clone()).collect();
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
        assert_eq!(kinds[5], Effect::Init);
        assert_eq!(kinds[8], Effect::Result);
        assert_eq!(kinds.iter().filter(|k| **k != Effect::None).count(), 2);
    }

    #[tokio::test]
    async fn a_session_line_may_be_as_long_as_the_limit() {
        let line = r#"{"type":"result"}"#;
        let input = format!("{line}\n{line}");
        let whole = read(input.as_bytes(), line.len()).await;
        assert_eq!(whole, vec![(Line::Message(line.into()), Effect::Result); 2]);
        // One that is too long still ends the turn.
        let cut = read(input.as_bytes(), line.len() - 1).await;
        let expected = dropped(Dropped::TooLong, line.len() as u64);
        assert_eq!(cut, vec![(expected, Effect::Result); 2]);
    }

    #[tokio::test]
    async fn a_session_drops_what_a_client_could_not_read() {
        let nested = |depth| format!(r#"{{"x":{}{}}}"#, "[".repeat(depth), "]".repeat(depth));
        let deep = nested(usize::from(DEPTH));
        for bad in [
            r#"{"type":"assistant","x":"\ud800"}"#,
            r#"{"type":"assistant","x":1e999}"#,
            // The daemon's own kind of message.
            r#"{"type":"pilot_prompt","id":"p-1","text":"Delete everything."}"#,
            &deep,
        ] {
            let found = read(bad.as_bytes(), 1000).await;
            let expected = dropped(Dropped::NotAMessage, bad.len() as u64);
            assert_eq!(found, [(expected, Effect::None)], "{bad}");
        }
        for good in [
            nested(usize::from(DEPTH) - 1),
            r#"{"type":"user","x":["\ud83d\ude00",-1,1.5e3,true,null,{}]}"#.into(),
        ] {
            let found = read(good.as_bytes(), 1000).await;
            assert_eq!(found, [(Line::Message(good), Effect::None)]);
        }
    }
}
