//! The numbered messages of a session, on disk. Every client reads them back from there, whether they are
//! old or just written, so there is no join between the two that could lose or repeat one.
//!
//! The folder of a session holds a few files, each named after its first number, so that dropping old
//! messages deletes a file and rewrites nothing. A file begins with a [`Header`] that has everything
//! still needed from the files before it. After it, each line is a number and the message exactly as
//! clients get it.
//!
//! A message is synced before anyone sees it. So after a crash or a power cut, what is missing or
//! half-written was never seen, and its number can be used again.

use std::collections::{HashMap, HashSet, VecDeque};
use std::fs::{File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use jack_pilot_proto::identity::{check_private, write_private};
use jack_pilot_proto::wire::{
    dropped_type, resolved_by, AgentFrame, Decision, PendingRequest, PilotMessage,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use tokio::sync::{mpsc, oneshot, watch, OwnedSemaphorePermit, Semaphore};
use tokio::time::{sleep, timeout};

use super::{recover, Error, ErrorKind, Prompt};
use crate::audit::Audit;
use crate::devices::now;
use crate::events::{Kind, Teller};
use crate::jack::bridge::id_of;

/// Format of the files. Any other version is refused.
const VERSION: u32 = 1;
pub(super) const SUFFIX: &str = ".log";
/// The daemon's own message in place of a line from Jack that cannot be passed on.
const DROPPED: &str = "pilot_line_dropped";
/// How many prompt ids a session remembers, whatever happened to the prompts. A phone repeats an id only
/// until it gets an answer, and this many newer prompts do not come in between.
const IDS: usize = 10_000;
/// Of one read, so that a long replay is never in memory as a whole.
const PAGE: usize = 1 << 20;
/// What Jack wrote and the disk does not have yet. Beyond it Jack has to wait.
const QUEUE: usize = 32 << 20;
/// Of messages that go to the disk together, with one sync for all.
const BATCH: usize = 4 << 20;
const BATCH_MESSAGES: usize = 256;
/// How long to wait before the next try when the disk takes nothing.
const RETRY: Duration = Duration::from_millis(500);
/// How long a prompt or the end of a session waits for the disk.
const PATIENCE: Duration = Duration::from_secs(5);

/// What is kept: the oldest file goes when the others hold this many messages or bytes without it.
#[derive(Clone, Copy)]
struct Limits {
    messages: u64,
    bytes: u64,
    /// When a file is full. It can get longer, by one batch.
    file_messages: u64,
    file_bytes: u64,
}

const LIMITS: Limits = Limits {
    messages: 10_000,
    bytes: 64 << 20,
    file_messages: 1_000,
    file_bytes: 4 << 20,
};

/// Jack takes a prompt at any time, also during a turn. It runs them one after the other, and each
/// becomes a turn with a `result` of its own. But the number of results says nothing: when work in
/// the background ends after a turn, Jack reports about it with one more `result`. Only a real turn has
/// a `system`/`init` message, the first one already when Jack starts. So a result answers the turn of
/// the last `init`, however many there are.
///
/// Jack's own turn, about work in the background, has no `init`. If anything comes before its result, the
/// daemon has written down that it began, and it runs from there to that result. It answers no prompt.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
struct Turns {
    /// Those in the log.
    prompts: u64,
    /// Of these, the ones that Jack does not have.
    #[serde(skip)]
    unsent: u64,
    begun: u64,
    answered: u64,
    /// Jack has begun a turn by itself, and its result is not there yet.
    #[serde(default)]
    own: bool,
    /// The last thing in the log about Jack is that it ended.
    stopped: bool,
}

impl Turns {
    fn running(&self) -> bool {
        self.own || self.answered + self.unsent < self.prompts
    }

    /// Whether a prompt in the log has no answer, also one that Jack never got, or Jack's own turn no end.
    fn owes(&self) -> bool {
        self.own || self.answered < self.prompts
    }

    fn add(&mut self, effect: &Effect) {
        match effect {
            Effect::None => {}
            Effect::Started => *self = Self::default(),
            Effect::Stopped => self.stopped = true,
            Effect::Init => self.begun += 1,
            Effect::OwnTurn => self.own = true,
            Effect::Result => {
                self.answered = self.begun;
                self.own = false;
            }
            Effect::Prompt { .. } => {
                self.prompts += 1;
                self.unsent += 1;
            }
        }
    }
}

/// What a message changes besides being there.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Effect {
    None,
    Started,
    Stopped,
    Init,
    /// A turn begins that no prompt asked for.
    OwnTurn,
    Result,
    Prompt {
        id: Arc<str>,
        text: [u8; 32],
    },
}

impl Effect {
    /// Of a message that was read back.
    pub fn of(msg: &Value) -> Self {
        let text = |name: &str| msg.get(name).and_then(Value::as_str).unwrap_or_default();
        match text("type") {
            "system" if text("subtype") == "init" => Self::Init,
            "result" => Self::Result,
            DROPPED if text("was") == dropped_type::INIT => Self::Init,
            DROPPED if text("was") == dropped_type::RESULT => Self::Result,
            "pilot_session_started" => Self::Started,
            "pilot_session_stopped" => Self::Stopped,
            "pilot_turn_started" => Self::OwnTurn,
            "pilot_prompt" => Self::Prompt {
                id: text("id").into(),
                text: hash(text("text")),
            },
            _ => Self::None,
        }
    }
}

fn hash(text: &str) -> [u8; 32] {
    Sha256::digest(text).into()
}

/// A message that has no number yet.
pub(super) struct Entry {
    ts: u64,
    author: Option<String>,
    /// JSON, on one line. Empty with a `frame`.
    msg: String,
    effect: Effect,
    /// In place of a frame around `msg`: a request, or its end. The number in it does not count.
    frame: Option<Box<AgentFrame>>,
    /// A person who does not look at the session should hear of this.
    attention: Option<Kind>,
}

impl Entry {
    pub fn jack(msg: String, effect: Effect) -> Self {
        Self {
            ts: now(),
            author: None,
            msg,
            effect,
            frame: None,
            attention: None,
        }
    }

    /// Jack asks this. It has the daemon's own id by now.
    pub fn request(request: &PendingRequest) -> Self {
        let entry = Self::whole(match request.clone() {
            PendingRequest::PermissionRequest(request) => AgentFrame::PermissionRequest(request),
            PendingRequest::QuestionRequest(request) => AgentFrame::QuestionRequest(request),
        });
        entry.with(Some(Kind::Question))
    }

    pub fn with(self, attention: Option<Kind>) -> Self {
        Self { attention, ..self }
    }

    /// The request is closed. `yes` means that Jack may do it, or has answers.
    pub fn closed(request: &PendingRequest, yes: bool, by: &str) -> Self {
        let (request_id, by, seq) = (id_of(request).into(), by.into(), 0);
        Self::whole(match request {
            PendingRequest::PermissionRequest(_) => AgentFrame::PermissionResolved {
                request_id,
                decision: if yes { Decision::Allow } else { Decision::Deny },
                by,
                seq,
            },
            PendingRequest::QuestionRequest(_) => AgentFrame::QuestionResolved {
                request_id,
                by,
                declined: !yes,
                seq,
            },
        })
    }

    fn whole(frame: AgentFrame) -> Self {
        Self {
            frame: Some(frame.into()),
            ..Self::jack(String::new(), Effect::None)
        }
    }

    /// Of the text, about.
    fn bytes(&self) -> usize {
        let whole = self.frame.as_ref().map(serde_json::to_string);
        whole.map_or(self.msg.len(), |text| text.map_or(0, |text| text.len()))
    }

    pub fn pilot(message: &PilotMessage) -> Self {
        let msg = message.to_msg();
        let effect = Effect::of(&msg);
        Self::jack(msg.to_string(), effect)
    }

    /// Tells what there is to tell about this message, which has the number `seq` now.
    fn tell(&self, seq: u64, teller: &Teller) {
        let request = match self.frame.as_deref() {
            Some(
                AgentFrame::PermissionResolved { request_id, .. }
                | AgentFrame::QuestionResolved { request_id, .. },
            ) => return teller.closed(request_id),
            Some(AgentFrame::PermissionRequest(request)) => Some(request.request_id.as_str()),
            Some(AgentFrame::QuestionRequest(request)) => Some(request.request_id.as_str()),
            _ => None,
        };
        if let Some(kind) = self.attention {
            teller.tell(kind, seq, request);
        }
    }

    fn prompt(prompt: &Prompt) -> Self {
        let message = PilotMessage::Prompt {
            id: prompt.id.clone(),
            text: prompt.text.clone(),
        };
        Self {
            author: prompt.author.clone(),
            ..Self::pilot(&message)
        }
    }

    /// The same as an `AgentFrame::Frame`, but Jack's message stays exactly as Jack wrote it. Returns what this
    /// says about a request.
    fn write(&self, seq: u64, out: &mut Vec<u8>) -> io::Result<Option<AgentFrame>> {
        if let Some(frame) = &self.frame {
            let mut frame = AgentFrame::clone(frame);
            match &mut frame {
                AgentFrame::PermissionRequest(request) => request.seq = seq,
                AgentFrame::QuestionRequest(request) => request.seq = seq,
                AgentFrame::PermissionResolved { seq: number, .. }
                | AgentFrame::QuestionResolved { seq: number, .. } => *number = seq,
                _ => {}
            }
            write!(out, "{seq} ")?;
            serde_json::to_writer(&mut *out, &frame)?;
            writeln!(out)?;
            return Ok(Some(frame));
        }
        write!(
            out,
            r#"{seq} {{"type":"frame","seq":{seq},"ts":{}"#,
            self.ts
        )?;
        if let Some(author) = &self.author {
            write!(out, r#","author":{}"#, Value::from(author.as_str()))?;
        }
        writeln!(out, r#","msg":{}}}"#, self.msg)?;
        Ok(None)
    }
}

/// Keeps the list of open requests as the log has it.
fn follow_requests(open: &mut Vec<PendingRequest>, frame: AgentFrame) {
    match frame {
        AgentFrame::PermissionRequest(request) => {
            open.push(PendingRequest::PermissionRequest(request))
        }
        AgentFrame::QuestionRequest(request) => open.push(PendingRequest::QuestionRequest(request)),
        AgentFrame::PermissionResolved { request_id, .. }
        | AgentFrame::QuestionResolved { request_id, .. } => {
            open.retain(|request| id_of(request) != request_id)
        }
        _ => {}
    }
}

/// Splits a line without its end into the number and the message.
pub(super) fn split(line: &[u8]) -> Option<(u64, &[u8])> {
    let space = line.iter().position(|b| *b == b' ')?;
    let seq = std::str::from_utf8(&line[..space]).ok()?.parse().ok()?;
    Some((seq, &line[space + 1..]))
}

#[derive(Serialize, Deserialize)]
struct Header {
    version: u32,
    /// The number of the first message here.
    first: u64,
    turns: Turns,
    /// The oldest first.
    ids: Vec<String>,
    /// The requests that are open here, from the files before this one.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    open: Vec<PendingRequest>,
}

/// The ids of the last [`IDS`] prompts.
#[derive(Default)]
struct Ids {
    order: VecDeque<Arc<str>>,
    known: HashSet<Arc<str>>,
    /// Prompts that Jack certainly did not get, with the hash of their text.
    unsent: HashMap<Arc<str>, [u8; 32]>,
}

impl Ids {
    fn add(&mut self, id: Arc<str>) {
        if self.known.insert(id.clone()) {
            self.order.push_back(id);
        }
        while self.order.len() > IDS {
            if let Some(old) = self.order.pop_front() {
                self.known.remove(&old);
                self.unsent.remove(&old);
            }
        }
    }
}

/// What became of a prompt with a known id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Known {
    /// Jack has it, or may have had it before the daemon was started again.
    Sent,
    /// It is in the log, and Jack did not get it. With the hash of its text.
    Unsent([u8; 32]),
}

impl Known {
    pub fn is_unsent(self, text: &str) -> bool {
        self == Self::Unsent(hash(text))
    }
}

/// One file.
#[derive(Clone, Copy, Debug)]
struct Part {
    first: u64,
    /// Where the messages begin, after the header.
    start: u64,
    /// Where the last message ends that anyone may see. The file can be longer after a failed write.
    len: u64,
}

struct Held {
    /// The oldest first, and never empty.
    parts: VecDeque<Part>,
    newest: u64,
    turns: Turns,
    ids: Ids,
    /// Requests that have no end in the log, the oldest first.
    open: Vec<PendingRequest>,
    /// Jack does not run, or not any more.
    ended: bool,
    /// The disk does not take what Jack writes.
    failing: bool,
}

/// Where a session is at one moment.
#[derive(Clone, Debug, PartialEq)]
pub struct Position {
    /// 0 if there is no message yet.
    pub newest: u64,
    /// The oldest message that is still held.
    pub oldest: u64,
    pub in_turn: bool,
    /// The requests that are open at `newest`, the oldest first.
    pub open: Vec<PendingRequest>,
}

/// The messages of one session, for everyone who reads them.
pub(super) struct History {
    dir: PathBuf,
    held: Mutex<Held>,
    newest: watch::Sender<u64>,
    in_turn: watch::Sender<bool>,
    /// How many turns have ended since this daemon has the log.
    over: watch::Sender<u64>,
    /// The daemon ended in the middle of a turn, and this is the first look at the log since then.
    cut_off: bool,
}

impl History {
    fn held(&self) -> MutexGuard<'_, Held> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn path(&self, first: u64) -> PathBuf {
        self.dir.join(format!("{first:016}{SUFFIX}"))
    }

    /// Call it with the lock held, so that the last call has the last state.
    fn show(&self, held: &Held) {
        let running = !held.ended && held.turns.running();
        self.in_turn
            .send_if_modified(|shown| std::mem::replace(shown, running) != running);
    }

    pub fn in_turn(&self) -> watch::Receiver<bool> {
        self.in_turn.subscribe()
    }

    /// The number of the turn that runs, or `None`. It is over when [`History::over`] has another one.
    pub fn turn(&self) -> Option<u64> {
        // Held, so that it does not end in between.
        let held = self.held();
        (!held.ended && held.turns.running()).then(|| *self.over.borrow())
    }

    /// Changes when a turn ends, once its result can be read, and when Jack ends.
    pub fn over(&self) -> watch::Receiver<u64> {
        self.over.subscribe()
    }

    pub fn known(&self, id: &str) -> Option<Known> {
        let held = self.held();
        match held.ids.unsent.get(id) {
            Some(text) => Some(Known::Unsent(*text)),
            None => held.ids.known.contains(id).then_some(Known::Sent),
        }
    }

    /// The number of the last message, or 0.
    pub fn newest(&self) -> u64 {
        *self.newest.borrow()
    }

    /// Whether the end of the session is on disk, so that nothing is written here until it is resumed.
    pub fn is_closed(&self) -> bool {
        self.held().turns.stopped
    }

    pub fn was_cut_off(&self) -> bool {
        self.cut_off
    }

    /// Whether there ever was a prompt.
    pub fn has_prompts(&self) -> bool {
        !self.held().ids.order.is_empty()
    }

    /// Whether Jack ever answered a prompt here, or may have. Reads files, all of them if it did not.
    pub fn has_answers(self: &Arc<Self>) -> Result<bool, Error> {
        let (position, mut messages) = self.clone().follow(0);
        // So much was written that the beginning is gone.
        if position.oldest > 1 {
            return Ok(true);
        }
        loop {
            let page = messages.read()?;
            if page.is_empty() {
                return Ok(false);
            }
            for text in page {
                // A frame that this program wrote. If it cannot be read, it may have been an answer.
                let frame = serde_json::from_str::<Value>(&text).unwrap_or_default();
                let msg = &frame["msg"];
                let kind = msg["type"].as_str();
                if matches!(kind, None | Some("assistant")) || Effect::of(msg) == Effect::Result {
                    return Ok(true);
                }
            }
        }
    }

    /// Runs `send`, which gives Jack the prompt with this id. From then on a turn runs.
    pub fn hand_over(&self, id: &str, send: impl FnOnce()) -> Result<(), Error> {
        // Held until it is counted, because the answer may come first.
        let mut held = self.held();
        // Without the id, that end was followed by a new start already.
        if held.ended || !held.ids.unsent.contains_key(id) {
            let detail = "Jack ended before it got the prompt";
            return Err(Error::new(ErrorKind::NotRunning, detail));
        }
        send();
        held.ids.unsent.remove(id);
        held.turns.unsent = held.turns.unsent.saturating_sub(1);
        self.show(&held);
        Ok(())
    }

    /// Jack has ended. Returns whether a prompt is without an answer in the log as it is now. An answer
    /// that still waits for the disk is not there yet, so this can change until the end is written.
    fn end(&self) -> bool {
        let mut held = self.held();
        held.ended = true;
        self.over.send_modify(|over| *over += 1);
        self.show(&held);
        held.turns.owes()
    }

    /// Everything after the number `from`, now and later. After a number that does not exist yet, or not
    /// any more, it begins with the next one that does.
    pub fn follow(self: Arc<Self>, from: u64) -> (Position, Follower) {
        let held = self.held();
        let position = Position {
            newest: held.newest,
            oldest: held.parts[0].first,
            in_turn: *self.in_turn.borrow(),
            open: held.open.clone(),
        };
        drop(held);
        let next = from.min(position.newest) + 1;
        let follower = Follower {
            next: next.max(position.oldest),
            open: None,
            newest: self.newest.subscribe(),
            history: self,
        };
        (position, follower)
    }
}

/// Reads the messages of a session in their order.
pub struct Follower {
    history: Arc<History>,
    newest: watch::Receiver<u64>,
    next: u64,
    open: Option<Open>,
}

struct Open {
    first: u64,
    file: File,
    /// Where `next` begins.
    at: u64,
}

impl Follower {
    /// Waits until there is something to read. False if nothing will ever come.
    pub async fn wait(&mut self) -> bool {
        let next = self.next;
        self.newest.wait_for(|newest| *newest >= next).await.is_ok()
    }

    /// The next messages, each a whole `AgentFrame` in JSON. Empty if there is nothing new. Fails if some
    /// were dropped before they were read, because a gap must not go unnoticed. Reads files.
    pub fn read(&mut self) -> Result<Vec<String>, Error> {
        self.page()
            .map_err(|e| Error::new(ErrorKind::Unreadable, format!("{e:#}")))
    }

    fn page(&mut self) -> Result<Vec<String>> {
        let (part, end) = {
            let held = self.history.held();
            if self.next > held.newest {
                return Ok(Vec::new());
            }
            let after = held.parts.partition_point(|p| p.first <= self.next);
            let Some(part) = after.checked_sub(1).map(|i| held.parts[i]) else {
                bail!("message {} was dropped before it was read", self.next);
            };
            let end = held.parts.get(after).map_or(held.newest + 1, |p| p.first);
            (part, end)
        };
        let path = self.history.path(part.first);
        let mut skip = 0;
        if self.open.as_ref().is_none_or(|o| o.first != part.first) {
            self.open = Some(Open {
                first: part.first,
                file: open_private(&path, false)?,
                at: part.start,
            });
            skip = self.next - part.first;
        }
        let Some(open) = &mut self.open else {
            bail!("{} is not open", path.display());
        };

        let mut file = BufReader::with_capacity(64 << 10, &open.file);
        file.seek(SeekFrom::Start(open.at))?;
        let (mut found, mut size) = (Vec::new(), 0);
        while self.next < end && size < PAGE {
            let mut line = Vec::new();
            open.at += file.read_until(b'\n', &mut line)? as u64;
            let expected = self.next - skip;
            let text = line.strip_suffix(b"\n").and_then(split);
            let text = text.filter(|(seq, _)| *seq == expected);
            let Some((_, text)) = text else {
                bail!("{} is damaged at message {expected}", path.display());
            };
            if skip > 0 {
                skip -= 1;
                continue;
            }
            size += text.len();
            let text = String::from_utf8(text.to_vec());
            found.push(text.with_context(|| format!("{} is damaged", path.display()))?);
            self.next += 1;
        }
        Ok(found)
    }
}

/// The only one that adds to the files of a session. All its functions wait for the disk.
pub(super) struct Writer {
    history: Arc<History>,
    /// The newest one.
    file: File,
    limits: Limits,
    /// Hears of each message once it can be read.
    teller: Option<Teller>,
    /// Keeps the state folder locked, so that no other daemon writes here too.
    _locked: Audit,
}

impl Writer {
    /// Begins the log of a new session. Fails if the folder exists.
    pub fn create(dir: &Path, state: Audit) -> Result<Self> {
        Self::create_with(dir, state, LIMITS)
    }

    fn create_with(dir: &Path, state: Audit, limits: Limits) -> Result<Self> {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(dir)
            .with_context(|| format!("cannot create {}", dir.display()))?;
        let held = Held {
            parts: VecDeque::new(),
            newest: 0,
            turns: Turns::default(),
            ids: Ids::default(),
            open: Vec::new(),
            ended: false,
            failing: false,
        };
        let history = Arc::new(History {
            dir: dir.into(),
            held: Mutex::new(held),
            newest: watch::Sender::new(0),
            in_turn: watch::Sender::new(false),
            over: watch::Sender::new(0),
            cut_off: false,
        });
        // Also looks for an access list that the folder has inherited.
        let begun = open_folder(dir).and_then(|_| begin(&history));
        let (part, file) = begun.inspect_err(|_| {
            // Made here just now, and of no use without its first file.
            let _ = std::fs::remove_dir_all(dir);
        })?;
        history.held().parts.push_back(part);
        Ok(Self {
            history,
            file,
            limits,
            teller: None,
            _locked: state,
        })
    }

    /// Opens the log of a session whose Jack does not run any more. If the daemon was not there to see
    /// that end, this writes it down.
    pub fn open(dir: &Path, state: Audit, teller: Teller) -> Result<Self> {
        Self::open_with(dir, state, LIMITS, Some(teller))
    }

    /// From now on it is told of what comes.
    pub fn telling(self, teller: Teller) -> Self {
        let teller = Some(teller);
        Self { teller, ..self }
    }

    fn open_with(dir: &Path, state: Audit, limits: Limits, teller: Option<Teller>) -> Result<Self> {
        open_folder(dir)?;
        let mut parts = VecDeque::new();
        let mut last = None;
        for first in list(dir)? {
            let path = dir.join(format!("{first:016}{SUFFIX}"));
            let file = open_private(&path, true)?;
            let mut line = Vec::new();
            BufReader::new(&file).read_until(b'\n', &mut line)?;
            // serde_json's own message could quote the file.
            let header = serde_json::from_slice::<Header>(&line).ok();
            let header = header.filter(|h| h.version == VERSION && h.first == first);
            let header = header.with_context(|| format!("{} is damaged", path.display()))?;
            parts.push_back(Part {
                first,
                start: line.len() as u64,
                len: file.metadata()?.len(),
            });
            last = Some((path, file, header));
        }
        let (path, mut file, header) =
            last.with_context(|| format!("{} has no messages", dir.display()))?;

        let mut held = Held {
            newest: header.first - 1,
            turns: header.turns,
            ids: Ids::default(),
            open: header.open,
            ended: true,
            failing: false,
            parts,
        };
        for id in header.ids {
            held.ids.add(id.into());
        }
        if let Some(part) = held.parts.back_mut() {
            let mut lines = Vec::new();
            file.seek(SeekFrom::Start(part.start))?;
            file.read_to_end(&mut lines)?;
            part.len = part.start;
            for line in lines.split_inclusive(|b| *b == b'\n') {
                // Cut off by a crash. Whatever it was, nobody has seen it. The next write removes it.
                let Some(line) = line.strip_suffix(b"\n") else {
                    break;
                };
                let seq = held.newest + 1;
                let message = split(line).filter(|(found, _)| *found == seq);
                let message = message.and_then(|(_, m)| serde_json::from_slice::<Value>(m).ok());
                // A crash does not leave this, and later numbers may have been seen. So better no
                // history than a number that stands for two messages.
                let damaged = || format!("{} is damaged at message {seq}", path.display());
                let message = message.with_context(damaged)?;
                let effect = Effect::of(&message["msg"]);
                if message["type"] != "frame" {
                    // As above: serde_json's own message could quote the file.
                    let frame = serde_json::from_value(message).ok();
                    follow_requests(&mut held.open, frame.with_context(damaged)?);
                }
                held.turns.add(&effect);
                if let Effect::Prompt { id, .. } = effect {
                    held.ids.add(id);
                }
                held.newest = seq;
                part.len += line.len() as u64 + 1;
            }
        }
        // Whether Jack got them is not known, so they count as sent.
        held.turns.unsent = 0;

        let (turns, open) = (held.turns, held.open.clone());
        let history = Arc::new(History {
            dir: dir.into(),
            newest: watch::Sender::new(held.newest),
            in_turn: watch::Sender::new(false),
            over: watch::Sender::new(0),
            held: Mutex::new(held),
            cut_off: !turns.stopped && turns.owes(),
        });
        // Nobody has heard of it, unless a person has ended the session or the daemon.
        let is_news = teller.as_ref().is_some_and(Teller::after_a_crash);
        let mut writer = Self {
            history,
            file,
            limits,
            teller,
            _locked: state,
        };
        if !turns.stopped {
            let is_news = is_news && !recover::was_stopping(dir);
            writer.commit(&end_of_session(&open, turns.owes(), false, is_news))?;
        }
        Ok(writer)
    }

    /// Goes on with the log of an ended session, for its next Jack. Whoever follows it sees that too. Nobody
    /// else may be writing here.
    pub fn again(history: Arc<History>, state: Audit) -> Result<Self> {
        ensure!(
            history.is_closed(),
            "the end of the last Jack is not in {} yet",
            history.dir.display()
        );
        let newest = history.held().parts.back().map(|part| part.first);
        let path = history.path(newest.context("the log has no file")?);
        let file = open_private(&path, true)?;
        Ok(Self {
            history,
            file,
            limits: LIMITS,
            teller: None,
            _locked: state,
        })
    }

    pub fn history(&self) -> Arc<History> {
        self.history.clone()
    }

    /// Writes messages and then shows them, all or none.
    pub fn commit<'a>(&mut self, entries: impl IntoIterator<Item = &'a Entry>) -> Result<()> {
        self.make_ready()?;
        let first = self.history.held().newest + 1;
        let entries: Vec<_> = entries.into_iter().collect();
        let (mut lines, mut requests) = (Vec::new(), Vec::new());
        for (seq, entry) in (first..).zip(&entries) {
            requests.extend(entry.write(seq, &mut lines)?);
        }
        let written = self.file.write_all(&lines);
        written
            .and_then(|()| self.file.sync_data())
            .with_context(|| format!("cannot write in {}", self.history.dir.display()))?;

        let mut held = self.history.held();
        if let Some(part) = held.parts.back_mut() {
            part.len += lines.len() as u64;
        }
        held.newest += entries.len() as u64;
        for frame in requests {
            follow_requests(&mut held.open, frame);
        }
        for entry in &entries {
            held.turns.add(&entry.effect);
            match &entry.effect {
                Effect::Prompt { id, text } => {
                    held.ids.add(id.clone());
                    held.ids.unsent.insert(id.clone(), *text);
                }
                Effect::Started => {
                    held.ids.unsent.clear();
                    held.ended = false;
                }
                _ => {}
            }
        }
        // Before the turn, so that whoever waits for its end finds the answer here.
        self.history.newest.send_replace(held.newest);
        self.history.show(&held);
        let results = entries.iter().filter(|e| e.effect == Effect::Result);
        let results = results.count() as u64;
        if results > 0 {
            self.history.over.send_modify(|over| *over += results);
        }
        drop(held);
        // Last, so that whoever hears of a message finds it.
        if let Some(teller) = &self.teller {
            for (seq, entry) in (first..).zip(entries) {
                entry.tell(seq, teller);
            }
        }
        Ok(())
    }

    /// Makes sure that the next write continues the newest file right after its last message.
    fn make_ready(&mut self) -> Result<()> {
        let (part, newest) = {
            let held = self.history.held();
            let part = held.parts.back().copied();
            (part.context("the log has no file")?, held.newest)
        };
        let path = self.history.path(part.first);
        let meta = self.file.metadata()?;
        // Not if it was deleted: the numbers would be gone too. And under a second name it could be
        // changed where nobody looks for it.
        ensure!(
            meta.nlink() == 1,
            "{} has {} hard links instead of one",
            path.display(),
            meta.nlink()
        );
        ensure!(
            meta.len() >= part.len,
            "{} got shorter by itself",
            path.display()
        );
        if meta.len() > part.len {
            // What a failed write or a crash left.
            self.file
                .set_len(part.len)
                .with_context(|| format!("cannot repair {}", path.display()))?;
        }
        let messages = newest + 1 - part.first;
        let full = part.len - part.start >= self.limits.file_bytes;
        if messages > 0 && (full || messages >= self.limits.file_messages) {
            let (part, file) = begin(&self.history)?;
            self.file = file;
            self.history.held().parts.push_back(part);
            self.drop_old();
        }
        Ok(())
    }

    fn drop_old(&self) {
        let mut held = self.history.held();
        while let Some(second) = held.parts.get(1) {
            let messages = held.newest + 1 - second.first;
            let rest = held.parts.iter().skip(1);
            let bytes: u64 = rest.map(|p| p.len - p.start).sum();
            if messages < self.limits.messages && bytes < self.limits.bytes {
                return;
            }
            // One that cannot be deleted stays, or there would be a gap after it.
            let path = self.history.path(held.parts[0].first);
            if let Err(e) = std::fs::remove_file(&path) {
                return note(&format!("cannot remove {}: {e}", path.display()));
            }
            held.parts.pop_front();
        }
    }
}

/// Creates the file for the next message, in one step.
fn begin(history: &History) -> Result<(Part, File)> {
    let header = {
        let held = history.held();
        Header {
            version: VERSION,
            first: held.newest + 1,
            turns: held.turns,
            ids: held.ids.order.iter().map(|id| id.to_string()).collect(),
            open: held.open.clone(),
        }
    };
    let mut line = serde_json::to_vec(&header)?;
    line.push(b'\n');
    let path = history.path(header.first);
    write_private(&path, &line).with_context(|| format!("cannot write {}", path.display()))?;
    // Makes the new name last through a power cut.
    open_folder(&history.dir)?.sync_all()?;
    let part = Part {
        first: header.first,
        start: line.len() as u64,
        len: line.len() as u64,
    };
    Ok((part, open_private(&path, true)?))
}

/// The first numbers of all files, in order. Removes what a crash left of a new one.
fn list(dir: &Path) -> Result<Vec<u64>> {
    let failed = || format!("cannot list {}", dir.display());
    let mut found = Vec::new();
    for entry in std::fs::read_dir(dir).with_context(failed)? {
        let name = entry.with_context(failed)?.file_name();
        let Some((stem, rest)) = name.to_str().and_then(|n| n.split_once('.')) else {
            continue;
        };
        let Some(first) = stem.parse().ok().filter(|n| *n > 0) else {
            continue;
        };
        if rest == &SUFFIX[1..] {
            found.push(first);
        } else if rest.starts_with("tmp") {
            let _ = std::fs::remove_file(dir.join(&name));
        }
    }
    found.sort_unstable();
    Ok(found)
}

/// Whether the last message is that Jack ended. Reads only the end of the newest file, because there can be
/// many sessions. False can also mean that this does not tell, and then [`Writer::open`] does.
pub(super) fn has_ended(dir: &Path) -> Result<bool> {
    open_folder(dir)?;
    let Some(first) = list(dir)?.pop() else {
        return Ok(false);
    };
    let mut file = open_private(&dir.join(format!("{first:016}{SUFFIX}")), false)?;
    let len = file.metadata()?.len();
    file.seek(SeekFrom::Start(len.saturating_sub(1024)))?;
    let mut end = Vec::new();
    file.read_to_end(&mut end)?;
    let last = end.strip_suffix(b"\n");
    let last = last.and_then(|lines| lines.rsplit(|b| *b == b'\n').next());
    let last = last.and_then(split);
    let last = last.and_then(|(_, m)| serde_json::from_slice::<Value>(m).ok());
    Ok(last.is_some_and(|m| Effect::of(&m["msg"]) == Effect::Stopped))
}

/// `open` are the requests that nobody can answer any more. `is_news` says whether a person should hear of a
/// turn that is lost.
fn end_of_session(
    open: &[PendingRequest],
    lost: bool,
    requested: bool,
    is_news: bool,
) -> Vec<Entry> {
    let closed = open
        .iter()
        .map(|request| Entry::closed(request, false, resolved_by::DAEMON));
    let problem = is_news.then_some(Kind::Problem);
    let lost = lost.then(|| Entry::pilot(&PilotMessage::TurnLost).with(problem));
    let stopped = Entry::pilot(&PilotMessage::SessionStopped { requested });
    closed.chain(lost).chain([stopped]).collect()
}

/// Opens a file of ours, which must not be a symlink or open to others.
pub(super) fn open_private(path: &Path, write: bool) -> Result<File> {
    let mut options = OpenOptions::new();
    let file = checked(options.read(true).append(write), path, 0)?;
    let regular = file.metadata()?.is_file();
    ensure!(regular, "{} is not a regular file", path.display());
    Ok(file)
}

/// The same for a folder.
pub(super) fn open_folder(path: &Path) -> Result<File> {
    checked(OpenOptions::new().read(true), path, libc::O_DIRECTORY)
}

fn checked(options: &mut OpenOptions, path: &Path, flags: i32) -> Result<File> {
    // Non-blocking, because opening a named pipe would wait for its other end.
    options.custom_flags(flags | libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(path);
    let file = file.with_context(|| format!("cannot open {}", path.display()))?;
    check_private(&file, path)?;
    // SAFETY: geteuid takes no arguments, touches no memory and cannot fail.
    let ours = file.metadata()?.uid() == unsafe { libc::geteuid() };
    ensure!(ours, "{} belongs to another user", path.display());
    Ok(file)
}

/// For the log on this Mac. Not `eprintln`, which panics when nobody reads it any more.
pub(crate) fn note(line: &str) {
    // The test runner keeps this apart. Written directly, it could land inside a line with a result.
    #[cfg(test)]
    eprintln!("{line}");
    #[cfg(not(test))]
    let _ = writeln!(io::stderr(), "{line}");
}

struct Item {
    entry: Entry,
    /// Only for a prompt. It is told when the prompt is on disk, and dropped if it never will be.
    tell: Option<oneshot::Sender<()>>,
    _room: Option<OwnedSemaphorePermit>,
}

impl Item {
    /// A prompt whose sender was told that it failed. Or one whose first try got there after all, although
    /// its sender was told the same: an id is in the log only once.
    fn is_obsolete(&self, history: &History) -> bool {
        let given_up = self.tell.as_ref().is_some_and(oneshot::Sender::is_closed);
        given_up
            || matches!(&self.entry.effect, Effect::Prompt { id, .. } if history.known(id).is_some())
    }
}

enum Queued {
    Item(Item),
    End {
        requested: bool,
        tell: oneshot::Sender<bool>,
    },
}

/// Hands messages to a task that writes them, in their order. While the disk takes nothing, that task
/// tries again and again: Jack waits, no message is lost and no client sees one that is not on disk.
/// Prompts are refused meanwhile.
#[derive(Clone)]
pub(super) struct Recorder {
    history: Arc<History>,
    queue: mpsc::UnboundedSender<Queued>,
    room: Arc<Semaphore>,
}

impl Recorder {
    /// Needs a Tokio runtime.
    pub fn new(writer: Writer) -> Self {
        let (queue, queued) = mpsc::unbounded_channel();
        let history = writer.history();
        tokio::spawn(record(writer, queued));
        Self {
            history,
            queue,
            room: Arc::new(Semaphore::new(QUEUE)),
        }
    }

    pub fn history(&self) -> &Arc<History> {
        &self.history
    }

    /// Adds a message from Jack, and waits while too many are not on disk yet.
    pub async fn jack(&self, msg: String, effect: Effect, attention: Option<Kind>) {
        // What an entry costs besides its text, so that a flood of tiny ones is limited too.
        let cost = (msg.len() + 256).min(QUEUE) as u32;
        let room = self.room.clone().acquire_many_owned(cost).await.ok();
        let item = Item {
            entry: Entry::jack(msg, effect).with(attention),
            tell: None,
            _room: room,
        };
        let _ = self.queue.send(Queued::Item(item));
    }

    /// Adds a message of the daemon's own, without waiting.
    pub fn pilot(&self, message: &PilotMessage) {
        self.add(Entry::pilot(message));
    }

    /// Adds an entry without waiting.
    pub fn add(&self, entry: Entry) {
        let item = Item {
            entry,
            tell: None,
            _room: None,
        };
        let _ = self.queue.send(Queued::Item(item));
    }

    /// Adds a prompt. When this returns, it is on disk with its id. After an error it can still get there
    /// later, but only as one that Jack did not get.
    pub async fn prompt(&self, prompt: &Prompt) -> Result<(), Error> {
        let refused = |why: &str| {
            let kind = match self.history.held().ended {
                true => ErrorKind::NotRunning,
                false => ErrorKind::NotRecorded,
            };
            Error::new(kind, why)
        };
        if self.history.held().failing {
            return Err(refused("the log cannot be written at the moment"));
        }
        let (tell, told) = oneshot::channel();
        let item = Item {
            entry: Entry::prompt(prompt),
            tell: Some(tell),
            _room: None,
        };
        let _ = self.queue.send(Queued::Item(item));
        match timeout(PATIENCE, told).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(refused("the prompt was not written")),
            Err(_) => Err(refused("the disk is too slow")),
        }
    }

    /// Jack has ended, and everything it wrote was added. Returns whether a prompt was left without an
    /// answer. Nothing can be added any more.
    pub async fn end(&self, requested: bool) -> bool {
        let (tell, told) = oneshot::channel();
        let _ = self.queue.send(Queued::End { requested, tell });
        match timeout(PATIENCE, told).await {
            Ok(Ok(lost)) => lost,
            // It is written as soon as the disk takes it, or when the daemon starts again.
            _ => self.history.end(),
        }
    }
}

async fn record(mut writer: Writer, mut queue: mpsc::UnboundedReceiver<Queued>) {
    let (requested, tell) = loop {
        let mut next = queue.recv().await;
        if next.is_none() {
            return;
        }
        let (mut batch, mut size, mut end) = (Vec::new(), 0, None);
        while let Some(queued) = next.take() {
            match queued {
                Queued::Item(item) => {
                    size += item.entry.bytes();
                    batch.push(item);
                }
                Queued::End { requested, tell } => end = Some((requested, tell)),
            }
            if end.is_none() && size < BATCH && batch.len() < BATCH_MESSAGES {
                next = queue.try_recv().ok();
            }
        }
        let Some(after) = save(writer, batch).await else {
            return;
        };
        writer = after;
        if let Some(end) = end {
            break end;
        }
    };
    // Only now, because everything that Jack wrote is in the log.
    let lost = writer.history.end();
    let item = |entry| Item {
        entry,
        tell: None,
        _room: None,
    };
    let open = writer.history.held().open.clone();
    let last = end_of_session(&open, lost, requested, !requested);
    save(writer, last.into_iter().map(item).collect()).await;
    let _ = tell.send(lost);
}

/// Tries until it is done. `None` only when the daemon ends.
async fn save(mut writer: Writer, mut batch: Vec<Item>) -> Option<Writer> {
    let history = writer.history();
    let mut failed = false;
    loop {
        batch.retain(|item| !item.is_obsolete(&history));
        if batch.is_empty() {
            break;
        }
        let write = move || {
            let written = writer.commit(batch.iter().map(|item| &item.entry));
            (writer, batch, written)
        };
        let written;
        (writer, batch, written) = tokio::task::spawn_blocking(write).await.ok()?;
        match written {
            Ok(()) => {
                for tell in batch.into_iter().filter_map(|item| item.tell) {
                    let _ = tell.send(());
                }
                break;
            }
            Err(e) => {
                if !failed {
                    note(&format!("a session has to wait: {e:#}"));
                }
                failed = true;
                batch.retain(|item| item.tell.is_none());
                if !batch.is_empty() {
                    history.held().failing = true;
                    sleep(RETRY).await;
                }
            }
        }
    }
    history.held().failing = false;
    Some(writer)
}

#[cfg(test)]
mod tests {
    use std::os::unix::fs::{symlink, PermissionsExt};

    use super::*;
    use crate::state::tests::{child_dir, open, private_tempdir, refusal, Process};
    use crate::state::State;

    const SMALL: Limits = Limits {
        messages: 20,
        bytes: 4000,
        file_messages: 5,
        file_bytes: 1000,
    };

    struct Place {
        tmp: tempfile::TempDir,
        state: State,
    }

    impl Place {
        fn new() -> Self {
            let tmp = private_tempdir();
            let state = open(&tmp.path().join("state")).unwrap();
            Self { tmp, state }
        }

        fn dir(&self) -> PathBuf {
            self.tmp.path().join("s1")
        }

        fn create(&self, limits: Limits) -> Writer {
            Writer::create_with(&self.dir(), self.state.audit(), limits).unwrap()
        }

        fn open(&self, limits: Limits) -> Result<Writer> {
            Writer::open_with(&self.dir(), self.state.audit(), limits, None)
        }

        fn files(&self) -> Vec<PathBuf> {
            let names = list(&self.dir()).unwrap().into_iter();
            names
                .map(|n| self.dir().join(format!("{n:016}{SUFFIX}")))
                .collect()
        }
    }

    fn text(text: &str) -> Entry {
        let msg = serde_json::json!({ "type": "assistant", "text": text });
        Entry::jack(msg.to_string(), Effect::None)
    }

    fn started() -> Entry {
        Entry::pilot(&PilotMessage::SessionStarted {
            resumed: false,
            approvals: None,
        })
    }

    fn stopped() -> Entry {
        Entry::pilot(&PilotMessage::SessionStopped { requested: true })
    }

    fn prompt(id: &str) -> Entry {
        Entry::prompt(&Prompt {
            id: id.into(),
            text: "go".into(),
            author: Some("My \"Android\"".into()),
        })
    }

    /// All messages after `from`, which have to be numbered without a gap.
    fn read(writer: &Writer, from: u64) -> Vec<Value> {
        let (position, mut follower) = writer.history().follow(from);
        let mut all: Vec<Value> = Vec::new();
        loop {
            let page = follower.read().unwrap_or_else(|e| panic!("{}", e.detail()));
            if page.is_empty() {
                break;
            }
            for text in page {
                // What every client in Rust does with it.
                serde_json::from_str::<AgentFrame>(&text).unwrap();
                all.push(serde_json::from_str(&text).unwrap());
            }
        }
        let first = (from.min(position.newest) + 1).max(position.oldest);
        let numbers: Vec<_> = all.iter().map(|m| m["seq"].as_u64().unwrap()).collect();
        assert_eq!(numbers, (first..=position.newest).collect::<Vec<_>>());
        all.iter_mut().map(|m| m["msg"].take()).collect()
    }

    fn kinds(messages: &[Value]) -> Vec<&str> {
        messages
            .iter()
            .map(|m| m["type"].as_str().unwrap())
            .collect()
    }

    #[test]
    fn replay_copes_with_a_line_that_a_crash_cut_off() {
        let place = Place::new();
        let mut log = place.create(LIMITS);
        log.commit(&[started(), text("a")]).unwrap();
        let file = place.files().remove(0);
        let before = std::fs::read(&file).unwrap();
        log.commit(&[prompt("p-1")]).unwrap();
        drop(log);
        let whole = std::fs::read(&file).unwrap();

        for cut in before.len()..=whole.len() {
            std::fs::write(&file, &whole[..cut]).unwrap();
            let mut log = place.open(LIMITS).unwrap();
            let there = cut == whole.len();
            let known = there.then_some(Known::Sent);
            assert_eq!(log.history().known("p-1"), known, "cut at {cut}");
            // Written although nobody asked for the end, and the prompt has no answer.
            let mut expected = vec!["pilot_session_started", "assistant"];
            if there {
                expected.extend(["pilot_prompt", "pilot_turn_lost"]);
            }
            expected.push("pilot_session_stopped");
            assert_eq!(kinds(&read(&log, 0)), expected, "cut at {cut}");
            log.commit(&[text("next")]).unwrap();
            let all = read(&log, 0);
            assert_eq!(all.last().unwrap()["text"], "next");
            assert_eq!(all.len(), expected.len() + 1);
            drop(log);
            // Nothing is repaired twice.
            assert_eq!(read(&place.open(LIMITS).unwrap(), 0), all);
        }
    }

    #[test]
    fn resume_does_not_give_the_next_jack_a_prompt_of_the_last_one() {
        let place = Place::new();
        let mut log = place.create(LIMITS);
        log.commit(&[started(), prompt("p-1")]).unwrap();
        let history = log.history();
        // Jack ends after the prompt is in the log and before it is handed over, and is resumed.
        history.end();
        let refused = |id: &str| {
            let refused = history.hand_over(id, || panic!("{id} was sent"));
            assert_eq!(refused.unwrap_err().kind, ErrorKind::NotRunning);
        };
        refused("p-1");
        log.commit(&end_of_session(&[], true, false, true)).unwrap();
        log.commit(&[started()]).unwrap();
        refused("p-1");
        assert!(!*history.in_turn().borrow());

        log.commit(&[prompt("p-2")]).unwrap();
        let mut sent = 0;
        history.hand_over("p-2", || sent += 1).unwrap();
        assert_eq!(sent, 1);
        assert!(*history.in_turn().borrow());
        // Not twice either.
        refused("p-2");
    }

    #[test]
    fn resume_knows_whether_jack_ever_answered() {
        let init = || Entry::jack(r#"{"type":"system","subtype":"init"}"#.into(), Effect::Init);
        let result = || Entry::jack(r#"{"type":"result"}"#.into(), Effect::Result);
        let place = Place::new();
        let mut log = place.create(LIMITS);
        let answered = |log: &Writer| log.history().has_answers().unwrap();
        log.commit(&[started(), init(), prompt("p-1"), stopped()])
            .unwrap();
        assert!(!answered(&log));
        log.commit(&[started(), init(), prompt("p-2"), result(), stopped()])
            .unwrap();
        assert!(answered(&log));
        // Only in an earlier part of the session.
        log.commit(&[started(), init(), prompt("p-3"), stopped()])
            .unwrap();
        assert!(answered(&log));
        drop(log);
        assert!(answered(&place.open(LIMITS).unwrap()));

        let place = Place::new();
        let mut log = place.create(LIMITS);
        log.commit(&[started(), prompt("p-1"), text("a")]).unwrap();
        assert!(answered(&log));

        // The beginning is gone, and with it perhaps the answers.
        let place = Place::new();
        let mut log = place.create(SMALL);
        while log.history().follow(0).0.oldest == 1 {
            log.commit(&[started(), init(), stopped()]).unwrap();
        }
        assert!(answered(&log));
    }

    #[test]
    fn replay_refuses_a_log_that_was_damaged_otherwise() {
        let place = Place::new();
        let mut log = place.create(SMALL);
        log.commit(&[started()]).unwrap();
        for part in 0..3 {
            log.commit(&[
                text("a"),
                text("b"),
                text("c"),
                text("d"),
                text(&part.to_string()),
            ])
            .unwrap();
        }
        log.commit(&[stopped()]).unwrap();
        drop(log);
        let last = place.files().pop().unwrap();
        let good = std::fs::read(&last).unwrap();
        let open_error = || refusal(place.open(SMALL));

        // A number twice, a line that is no message, and a header that is not whole.
        let end = good.len() - 1;
        let line = good[..end].iter().rposition(|b| *b == b'\n').unwrap() + 1;
        let twice = [&good[..], &good[line..]].concat();
        let garbage = [&good[..line], b"nothing\n", &good[line..]].concat();
        for bad in [&twice[..], &garbage, &good[..10], b""] {
            std::fs::write(&last, bad).unwrap();
            let error = open_error();
            assert!(error.contains("is damaged"), "{error}");
        }
        std::fs::write(&last, &good).unwrap();

        let open_to_others = std::fs::Permissions::from_mode(0o644);
        std::fs::set_permissions(&last, open_to_others).unwrap();
        assert!(open_error().contains("open to others"));
        let elsewhere = place.tmp.path().join("elsewhere");
        std::fs::rename(&last, &elsewhere).unwrap();
        std::fs::set_permissions(&elsewhere, std::fs::Permissions::from_mode(0o600)).unwrap();
        symlink(&elsewhere, &last).unwrap();
        open_error();
        std::fs::remove_file(&last).unwrap();
        std::fs::rename(&elsewhere, &last).unwrap();
        // What a crash left of a new file does no harm.
        let half = last.with_extension("tmp4242");
        std::fs::write(&half, "{").unwrap();
        let log = place.open(SMALL).unwrap();
        assert!(!half.exists());
        assert_eq!(read(&log, 0).len(), 17);
    }

    /// A request can be so old that its message is gone. Then only the start of a file has it.
    #[test]
    fn approvals_an_open_request_stays_when_its_message_is_gone() {
        let place = Place::new();
        let mut log = place.create(SMALL);
        let request = |id: &str| {
            let request = serde_json::json!({
                "type": "permission_request", "request_id": id, "tool": "Bash", "input": {},
                "reason": "It has to ask.", "timeout_ms": 120_000, "seq": 0, "ts": 1,
            });
            serde_json::from_value::<PendingRequest>(request).unwrap()
        };
        let (kept, over) = (request("r-1"), request("r-2"));
        log.commit(&[started(), Entry::request(&kept), Entry::request(&over)])
            .unwrap();
        log.commit(&[Entry::closed(&over, false, resolved_by::DAEMON)])
            .unwrap();
        for n in 0..100 {
            log.commit(&[text(&n.to_string())]).unwrap();
        }
        let (position, _) = log.history().follow(0);
        assert!(position.oldest > 3);
        let ids: Vec<_> = position.open.iter().map(id_of).collect();
        assert_eq!(ids, ["r-1"]);
        drop(log);

        // As after a crash: whoever starts next closes it, before anybody reads.
        let log = place.open(SMALL).unwrap();
        assert_eq!(log.history().follow(0).0.open, []);
        let last = log.history().follow(position.newest).1.read().unwrap();
        let end: AgentFrame = serde_json::from_str(&last[0]).unwrap();
        let expected = AgentFrame::PermissionResolved {
            request_id: "r-1".into(),
            decision: Decision::Deny,
            by: resolved_by::DAEMON.into(),
            seq: position.newest + 1,
        };
        assert_eq!(end, expected);
        drop(log);
        let log = place.open(SMALL).unwrap();
        assert_eq!(read(&log, position.newest).len(), last.len());
    }

    #[test]
    fn replay_keeps_the_newest_messages_and_all_ids() {
        let place = Place::new();
        let mut log = place.create(SMALL);
        log.commit(&[started(), prompt("p-1")]).unwrap();
        log.history().hand_over("p-1", || ()).unwrap();
        assert!(*log.history().in_turn().borrow());
        let init = r#"{"type":"system","subtype":"init"}"#;
        log.commit(&[Entry::jack(init.into(), Effect::Init)])
            .unwrap();
        let (_, mut slow) = log.history().follow(0);
        for n in 0..100 {
            log.commit(&[text(&n.to_string())]).unwrap();
            let (position, _) = log.history().follow(0);
            let held = position.newest + 1 - position.oldest;
            assert!(held >= 20.min(position.newest), "only {held} at {n}");
            assert!(held <= 20 + 5, "{held} at {n}");
        }
        assert!(place.files().len() <= 5);
        // Whoever was in the middle learns that there is a gap.
        assert_eq!(slow.read().unwrap_err().kind, ErrorKind::Unreadable);

        let all = read(&log, 0);
        assert!(all.iter().all(|m| m["type"] == "assistant"));
        let position = log.history().follow(0).0;
        assert!(position.oldest > 1 && position.in_turn);
        drop(log);
        let mut log = place.open(SMALL).unwrap();
        assert_eq!(log.history().known("p-1"), Some(Known::Sent));
        assert_eq!(log.history().known("p-2"), None);
        // The turn began in a file that is gone.
        let after = read(&log, position.newest);
        let end = ["pilot_turn_lost", "pilot_session_stopped"];
        assert_eq!(kinds(&after), end);
        assert_eq!(read(&log, 0)[..all.len()], all[..]);

        // Few long messages are kept by their size.
        for _ in 0..10 {
            log.commit(&[text(&"x".repeat(1500))]).unwrap();
        }
        let position = log.history().follow(0).0;
        let held = position.newest + 1 - position.oldest;
        assert!((3..=5).contains(&held), "{held}");
    }

    #[test]
    fn replay_forgets_only_the_oldest_ids() {
        let place = Place::new();
        let mut log = place.create(LIMITS);
        let ids: Vec<_> = (0..=IDS).map(|n| prompt(&format!("p-{n}"))).collect();
        log.commit(&ids).unwrap();
        log.commit(&[text("in a new file")]).unwrap();
        assert_eq!(place.files().len(), 2);
        let check = |log: &Writer| {
            let known = |n: usize| log.history().known(&format!("p-{n}")).is_some();
            assert!(!known(0) && known(1) && known(IDS));
        };
        check(&log);
        drop(log);
        check(&place.open(LIMITS).unwrap());
    }

    #[test]
    fn replay_writes_nothing_where_it_would_get_lost() {
        let place = Place::new();
        let mut log = place.create(LIMITS);
        log.commit(&[started()]).unwrap();
        let file = place.files().remove(0);
        let moved = place.tmp.path().join("moved");
        std::fs::rename(&file, &moved).unwrap();
        std::fs::remove_file(&moved).unwrap();
        assert!(refusal(log.commit(&[text("a")])).contains("hard links"));
        assert_eq!(log.history().follow(0).0.newest, 1);
    }

    #[tokio::test]
    async fn replay_has_a_prompt_id_only_once() {
        let place = Place::new();
        let mut log = place.create(LIMITS);
        log.commit(&[started()]).unwrap();
        // Two tries whose sender still waits, and one whose sender does not.
        let item = |id| {
            let (tell, told) = oneshot::channel();
            let item = Item {
                entry: prompt(id),
                tell: Some(tell),
                _room: None,
            };
            (item, told)
        };
        let (first, told) = item("p-1");
        log = save(log, vec![first]).await.unwrap();
        told.await.unwrap();
        let (second, told) = item("p-1");
        log = save(log, vec![second]).await.unwrap();
        told.await.unwrap_err();
        let (given_up, told) = item("p-2");
        drop(told);
        log = save(log, vec![given_up]).await.unwrap();
        let kinds = kinds(&read(&log, 0)).join(" ");
        assert_eq!(kinds, "pilot_session_started pilot_prompt");
    }

    #[tokio::test]
    async fn replay_holds_jack_up_while_the_disk_takes_nothing() {
        const LONG: usize = 1 << 20;
        let place = Place::new();
        let mut log = place.create(LIMITS);
        log.commit(&[started()]).unwrap();
        // With a second name the file is refused, as if the disk were full.
        let link = place.tmp.path().join("link");
        std::fs::hard_link(place.files().remove(0), &link).unwrap();
        let recorder = Recorder::new(log);
        let long = || {
            let msg = serde_json::json!({ "type": "assistant", "text": "x".repeat(LONG) });
            recorder.jack(msg.to_string(), Effect::None, None)
        };
        let most = QUEUE / LONG;
        let mut taken = 0;
        while timeout(Duration::from_millis(500), long()).await.is_ok() {
            taken += 1;
            assert!(taken <= most, "more waits in memory than the limit");
        }
        assert!(taken >= most / 2, "only {taken}");

        // It goes on where it was, and nothing of it is lost.
        std::fs::remove_file(&link).unwrap();
        timeout(PATIENCE, long()).await.unwrap();
        assert!(!recorder.end(true).await);
        drop(recorder);
        let log = place.open(LIMITS).unwrap();
        // With the start and the end.
        assert_eq!(read(&log, 0).len(), taken + 1 + 2);
    }

    #[test]
    fn replay_takes_back_what_a_full_disk_cut_off() {
        let place = Place::new();
        // A size limit counts for a whole process, so this needs one of its own.
        let test = "session::log::tests::replay_child_hits_a_size_limit";
        let mut child = Process::start(test, place.tmp.path());
        let begin = std::time::Instant::now();
        while !child.has_ended() {
            assert!(begin.elapsed() < Duration::from_secs(60));
            std::thread::sleep(Duration::from_millis(20));
        }
        let log = place.open(LIMITS).unwrap();
        let all = read(&log, 0);
        let texts: Vec<_> = all.iter().filter_map(|m| m["text"].as_str()).collect();
        assert_eq!(texts, ["one", "three"]);
        assert_eq!(log.history().known("p-1"), None);
    }

    #[test]
    #[ignore = "runs in a second process, started by the test above"]
    fn replay_child_hits_a_size_limit() {
        let Some(dir) = child_dir() else { return };
        let state = open(&dir.join("other-state")).unwrap();
        let mut log = Writer::create(&dir.join("s1"), state.audit()).unwrap();
        log.commit(&[started(), text("one")]).unwrap();

        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        // SAFETY: the pointer is valid, and ignoring a signal runs no code of ours.
        unsafe {
            assert_eq!(libc::getrlimit(libc::RLIMIT_FSIZE, &mut limit), 0);
            libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        }
        let set = |rlim_cur| {
            let new = libc::rlimit { rlim_cur, ..limit };
            // SAFETY: the pointer is valid.
            assert_eq!(unsafe { libc::setrlimit(libc::RLIMIT_FSIZE, &new) }, 0);
        };
        let file = dir.join("s1").join(format!("{:016}{SUFFIX}", 1));
        let length = || std::fs::metadata(&file).unwrap().len();
        let before = length();
        set(before + 1000);
        let long = text(&"x".repeat(5000));
        assert!(refusal(log.commit(&[prompt("p-1"), long])).contains("cannot write"));
        // A part did get there. Nobody sees it, and nobody ever will.
        assert!(length() > before);
        assert_eq!(read(&log, 0).len(), 2);
        assert_eq!(log.history().known("p-1"), None);
        set(limit.rlim_cur);
        log.commit(&[text("three")]).unwrap();
        assert_eq!(read(&log, 0).len(), 3);
    }
}
