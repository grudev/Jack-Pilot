//! What Jack asks, and who may answer it: a paired device, once for each request.
//!
//! **Without an answer it is a no.** A request waits for as long as its Jack does, and no time limit ends that.
//! It is over with an answer, or when Jack says that its turn is, or with Jack or the private line. Then the
//! daemon tells every client `deny` or declined. Nothing here turns an error or an end into a yes.
//!
//! **The order of an answer:** it is checked, written to the audit log with the whole command, given to Jack,
//! and told to every client once Jack has confirmed it. What Jack did not take does not count: then the audit
//! log gets one more entry that says so. The next answer to the same request waits until all of that is done,
//! so it finds out what became of the first one, and only one is ever on its way.
//!
//! **Jack's own numbers never leave the daemon.** Each Jack begins them anew, and a late answer could allow
//! another command than the one that a person saw. So each request gets an id that is never used again.
//!
//! **After an interrupt that had no effect** the daemon says no to what was open when it came, for the device
//! that sent it. That is an answer like any other, so it never takes the place of one that was given.
//!
//! What Jack has to ask for is not decided here but at its start, see `jack/launch.rs`. The guard refuses
//! before Jack asks, and then there is no request.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use std::time::Duration;

use jack_pilot_proto::wire::{
    error_code, resolved_by, Decision, PendingRequest, PermissionRequest, Question,
};
use jack_pilot_proto::MAX_DAEMON_FRAME;
use serde_json::{json, Value};
use tokio::sync::oneshot;
use tokio::time::timeout;
use uuid::Uuid;

use super::log::{note, Entry, Recorder};
use super::manager::blocking;
use super::process::is_readable;
use super::{Error, ErrorKind};
use crate::admin::printable;
use crate::audit::{self, Action, Audit, Recorded, Who};
use crate::devices::Device;
use crate::jack::bridge::{self, id_of, Answer, Author, Closed};

/// Jack refuses a line above 1 MiB, and an answer has to stay clearly below that.
const MAX_ANSWER: usize = 512 << 10;
/// All open requests have to fit in one `ready`, with what is around them.
pub(super) const MAX_OPEN: usize = MAX_DAEMON_FRAME - (64 << 10);
/// How long to look where a file lies. A folder of another machine may never answer.
const LOOK: Duration = Duration::from_secs(2);
/// How long an interrupt waits for its no to what was open. The no gets there all the same, if it can.
const PATIENCE: Duration = Duration::from_secs(2);
/// In the audit log, beside a no that nobody gave by hand.
const AFTER_STOP: &str = "Jack was asked to stop and did not end its turn";

const OF_GIT: &str = "The target belongs to git, which can run commands from there without asking.";
const MAYBE_OF_GIT: &str = "It could not be checked whether the target belongs to git.";

/// What a person says to a request.
#[derive(Clone, Debug)]
pub(super) enum Reply {
    Decision(Decision),
    /// From the id of each question to what was chosen.
    Chosen(BTreeMap<String, Vec<String>>),
    Declined,
}

/// Who answers, and where that is written down.
pub(super) struct By {
    /// As its key says, not its message.
    pub device: Device,
    /// The id and the name of the session.
    pub session: (String, String),
    pub audit: Audit,
    /// Whether the device is still trusted.
    pub is_paired: Box<dyn Fn() -> bool + Send + Sync>,
    /// Whether this is the no after an interrupt without effect.
    pub after_stop: bool,
}

/// The open requests of one Jack.
pub(super) struct Approvals {
    /// `None` if this Jack never had one. Then it asks nothing.
    line: Option<bridge::Line>,
    recorder: Recorder,
    /// The oldest first.
    open: Mutex<Vec<Open>>,
}

struct Open {
    /// With the daemon's own id.
    request: Arc<PendingRequest>,
    /// Jack's id of it.
    jacks: String,
    bytes: usize,
    /// Held by an answer from its check until everybody knows what became of it.
    turn: Arc<tokio::sync::Mutex<()>>,
    /// The answer that Jack was given and has not confirmed yet.
    given: Option<Given>,
    end: End,
}

/// Whether Jack got a yes, once the request is closed.
type End = Arc<OnceLock<bool>>;

/// A request that was open when an interrupt came.
pub(super) struct Asked {
    request: Arc<PendingRequest>,
    end: End,
}

/// What became of one of those.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AfterStop {
    Denied,
    /// Somebody has said yes, or their yes is on its way.
    Allowed,
    /// The same for a question: it has an answer.
    Answered,
    /// It was closed without a yes, and not by this.
    Closed,
    /// The no could not be written down, or Jack has not confirmed it.
    Unclear,
}

struct Given {
    yes: bool,
    by: String,
    /// Dropped if nobody will ever know.
    tell: oneshot::Sender<Fate>,
}

/// What became of an answer.
enum Fate {
    Taken,
    /// Jack still waits.
    Refused,
    /// The request was over first.
    TooLate,
}

/// The line to Jack cannot be trusted any more, for this reason.
pub(super) type Damaged = &'static str;

impl Approvals {
    pub fn new(line: Option<bridge::Line>, recorder: Recorder) -> Self {
        Self {
            line,
            recorder,
            open: Mutex::default(),
        }
    }

    fn open(&self) -> MutexGuard<'_, Vec<Open>> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Jack asks this now, and waits.
    pub async fn asked(&self, mut request: PendingRequest) -> Result<(), Damaged> {
        let jacks = id_of(&request).to_string();
        let id = Uuid::new_v4().to_string();
        match &mut request {
            PendingRequest::PermissionRequest(request) => {
                request.request_id = id;
                if let Some(about) = about_target(request).await {
                    request.reason = format!("{about} {}", request.reason);
                }
            }
            PendingRequest::QuestionRequest(request) => request.request_id = id,
        }
        let Some(line) = &self.line else {
            return Ok(());
        };

        let mut open = self.open();
        let waiting = open.iter().map(|other| other.bytes).sum();
        let (bytes, refused) = check(&request, waiting);
        if let Some(why) = refused {
            note(&format!("a request of Jack's was denied: {why}"));
            leave_out(&mut request, why, bytes);
        }
        let again = open.iter().any(|other| other.jacks == jacks);
        // The line can have ended since Jack wrote this.
        let is_over = !line.is_open(&jacks);
        let nobody_can_answer = again || is_over || refused.is_some();
        let entry = Entry::request(&request);
        self.recorder.add(if nobody_can_answer {
            entry.with(None)
        } else {
            entry
        });
        if nobody_can_answer {
            self.recorder
                .add(Entry::closed(&request, false, resolved_by::DAEMON));
        }
        if again {
            // Whoever answers one of them could mean the other one.
            return Err("two open requests in it have the same number");
        }
        if is_over || refused.is_some() {
            line.answer(&jacks, Answer::Deny, Author::Daemon);
            return Ok(());
        }
        open.push(Open {
            request: request.into(),
            jacks,
            bytes,
            turn: Arc::default(),
            given: None,
            end: Arc::default(),
        });
        Ok(())
    }

    /// Jack does not wait for this any more. Only now everybody hears about an answer.
    pub fn closed(&self, closed: &Closed) -> Result<(), Damaged> {
        let mut open = self.open();
        // The daemon has denied and told the others already.
        let Some(at) = open.iter().position(|open| open.jacks == closed.id) else {
            return Ok(());
        };
        let Open {
            request,
            given,
            end,
            ..
        } = open.remove(at);
        let _ = end.set(closed.yes);
        let ours = given
            .as_ref()
            .filter(|given| given.yes == closed.yes && !closed.cancelled);
        let by = match ours {
            Some(given) => &given.by,
            // It happens, so nobody may read here that it was denied.
            None if closed.yes => resolved_by::MAC,
            None => resolved_by::DAEMON,
        };
        self.recorder.add(Entry::closed(&request, closed.yes, by));
        let is_strange = ours.is_none() && closed.yes;
        let fate = if ours.is_some() {
            Fate::Taken
        } else {
            Fate::TooLate
        };
        if let Some(given) = given {
            let _ = given.tell.send(fate);
        }
        if is_strange {
            return Err("Jack took a yes in it that the daemon did not give");
        }
        Ok(())
    }

    /// Jack did not do what the daemon asked for. `reference` is Jack's id of the request, if this was an
    /// answer and Jack could read it.
    pub fn refused(&self, code: &str, reference: Option<&str>) -> Result<(), Damaged> {
        let is_late = code == error_code::NOT_PENDING;
        // An interrupt after the end of its turn, or an answer after the end of its request.
        let is_harmless = is_late || code == error_code::BUSY;
        if !is_harmless {
            let code = printable(code);
            note(&format!(
                "Jack refused something on its private line: {code}"
            ));
        }
        let Some(line) = &self.line else {
            return Ok(());
        };
        let mut open = self.open();
        let is_it = |open: &Open| {
            // Without a reference, it has to be the only answer that Jack has not confirmed. One of the daemon's
            // own counts too.
            let named = reference.map_or(!is_harmless && line.unconfirmed() == 1, |id| {
                open.jacks == id
            });
            named && open.given.is_some()
        };
        let Some(at) = open.iter().position(is_it) else {
            if is_harmless || reference == Some(bridge::INTERRUPT) {
                return Ok(());
            }
            // Jack can still wait for something that no client sees any more.
            return Err("Jack refused an answer in it, and nobody can give that one again");
        };
        if is_late {
            let Open {
                request,
                given,
                end,
                ..
            } = open.remove(at);
            let _ = end.set(false);
            self.recorder
                .add(Entry::closed(&request, false, resolved_by::DAEMON));
            tell(given, Fate::TooLate);
            return Ok(());
        }
        line.not_taken(&open[at].jacks);
        tell(open[at].given.take(), Fate::Refused);
        Ok(())
    }

    /// Jack or its line has ended, or this ends the line. Either way Jack denies what is open.
    pub fn end(&self) {
        // Together with it, so that no answer comes in between.
        let mut open = self.open();
        if let Some(line) = &self.line {
            line.end();
        }
        for Open { request, end, .. } in open.drain(..) {
            let _ = end.set(false);
            self.recorder
                .add(Entry::closed(&request, false, resolved_by::DAEMON));
        }
    }

    /// Answers the request with this id of the daemon's. Success means that Jack has confirmed it. After an
    /// error this answer does not count. Once begun, this goes on even if the caller stops waiting.
    pub async fn answer(self: &Arc<Self>, id: String, reply: Reply, by: By) -> Result<(), Error> {
        let this = self.clone();
        let done = tokio::spawn(async move { this.answer_now(&id, &reply, by).await }).await;
        done.unwrap_or_else(|e| Err(Error::new(ErrorKind::NotRecorded, e.to_string())))
    }

    /// What waits for an answer right now.
    pub fn asked_now(&self) -> Vec<Asked> {
        let asked = |open: &Open| Asked {
            request: open.request.clone(),
            end: open.end.clone(),
        };
        self.open().iter().map(asked).collect()
    }

    /// Says no to a request because an interrupt had no effect. One that somebody has answered stays as it is.
    pub async fn deny_after_stop(self: &Arc<Self>, asked: &Asked, by: By) -> AfterStop {
        let id = id_of(&asked.request);
        let reply = match &*asked.request {
            PendingRequest::PermissionRequest(_) => Reply::Decision(Decision::Deny),
            PendingRequest::QuestionRequest(_) => Reply::Declined,
        };
        let by = By {
            after_stop: true,
            ..by
        };
        let done = timeout(PATIENCE, self.answer(id.into(), reply, by)).await;
        if matches!(done, Ok(Ok(()))) {
            return AfterStop::Denied;
        }
        // Held for both, so that it is not closed in between.
        let open = self.open();
        let given = open.iter().find(|open| id_of(&open.request) == id);
        let given = given.and_then(|open| open.given.as_ref());
        match (asked.end.get(), given) {
            (Some(true), _) | (None, Some(Given { yes: true, .. })) => match &*asked.request {
                PendingRequest::PermissionRequest(_) => AfterStop::Allowed,
                PendingRequest::QuestionRequest(_) => AfterStop::Answered,
            },
            (Some(false), _) => AfterStop::Closed,
            (None, _) => AfterStop::Unclear,
        }
    }

    async fn answer_now(&self, id: &str, reply: &Reply, by: By) -> Result<(), Error> {
        let over = |detail: &str| Error::new(ErrorKind::NotPending, detail);
        let find = || {
            let open = self.open();
            let open = open.iter().find(|open| id_of(&open.request) == id);
            open.map(|open| (open.request.clone(), open.jacks.clone(), open.turn.clone()))
                .ok_or_else(|| over("no such request is open"))
        };
        let (request, jacks, turn) = find()?;
        if !reply.fits(&request) {
            return Err(over("an answer to the other kind of request"));
        }
        let _turn = turn.lock().await;
        // The one before may have been the answer.
        find()?;
        if let Reply::Chosen(chosen) = reply {
            let length = bridge::length(&jacks, chosen, Author::Device(&by.device.name));
            if length > MAX_ANSWER {
                let detail = format!("{length} bytes");
                return Err(Error::new(ErrorKind::AnswerTooLong, detail));
            }
        }
        let gone = || over("the device is not paired any more");
        if !(by.is_paired)() {
            return Err(gone());
        }
        let by = Arc::new(by);
        let recorded = by.clone().record(request, reply.clone()).await?;

        // It can have been revoked while the disk was slow.
        if !(by.is_paired)() {
            by.failed(id, "the device was not paired any more").await;
            return Err(gone());
        }
        let (why, error) = match self.give(recorded, &jacks, id, reply, &by.device.name) {
            None => ("the request was over first", over("it was over first")),
            Some(fate) => match fate.await {
                Ok(Fate::Taken) => return Ok(()),
                Ok(Fate::TooLate) => ("the request was over first", over("it was over first")),
                Ok(Fate::Refused) => (
                    "Jack did not take the answer and still waits",
                    Error::new(ErrorKind::AnswerRefused, "refused on the private line"),
                ),
                Err(_) => (
                    "the line to Jack ended before Jack confirmed the answer",
                    over("not confirmed"),
                ),
            },
        };
        by.failed(id, why).await;
        Err(error)
    }

    /// Gives Jack the answer. `None` if the request is over.
    fn give(
        &self,
        _: Recorded,
        jacks: &str,
        id: &str,
        reply: &Reply,
        by: &str,
    ) -> Option<oneshot::Receiver<Fate>> {
        // Held until it is noted, because Jack's confirmation may come first.
        let mut open = self.open();
        let open = open.iter_mut().find(|open| id_of(&open.request) == id)?;
        let (yes, answer) = match reply {
            Reply::Decision(Decision::Allow) => (true, Answer::Allow),
            Reply::Chosen(chosen) => (true, Answer::Chosen(chosen.clone())),
            Reply::Decision(Decision::Deny) | Reply::Declined => (false, Answer::Deny),
        };
        let author = Author::Device(by);
        if !self.line.as_ref()?.answer(jacks, answer, author) {
            return None;
        }
        let (tell, told) = oneshot::channel();
        let by = by.into();
        open.given = Some(Given { yes, by, tell });
        Some(told)
    }
}

fn tell(given: Option<Given>, fate: Fate) {
    if let Some(given) = given {
        // Whoever waited may be gone with the daemon.
        let _ = given.tell.send(fate);
    }
}

impl Reply {
    fn fits(&self, request: &PendingRequest) -> bool {
        matches!(
            (self, request),
            (Self::Decision(_), PendingRequest::PermissionRequest(_))
                | (
                    Self::Chosen(_) | Self::Declined,
                    PendingRequest::QuestionRequest(_)
                )
        )
    }
}

impl By {
    fn session(&self) -> audit::Session<'_> {
        let (id, name) = &self.session;
        audit::Session { id, name }
    }

    async fn record(
        self: Arc<Self>,
        request: Arc<PendingRequest>,
        reply: Reply,
    ) -> Result<Recorded, Error> {
        blocking(move || {
            let (session, none) = (self.session(), BTreeMap::new());
            let (decision, answers) = match &reply {
                Reply::Decision(decision) => (Some(*decision), &none),
                Reply::Chosen(answers) => (Some(Decision::Allow), answers),
                Reply::Declined => (None, &none),
            };
            let reason = self.after_stop.then_some(AFTER_STOP);
            let action = entry(session, &request, decision, answers, reason);
            let recorded = self.audit.record(Who::device(&self.device), action);
            recorded.map_err(|e| Error::new(ErrorKind::NotRecorded, format!("{e:#}")))
        })
        .await
    }

    /// The log has an answer that did not count.
    async fn failed(self: Arc<Self>, request: &str, reason: &'static str) {
        let request = request.to_string();
        let recorded = blocking(move || {
            let (session, request) = (self.session(), request.as_str());
            let action = Action::AnswerFailed {
                session,
                request,
                reason,
            };
            let recorded = self.audit.record(Who::ThisMachine, action);
            recorded.map_err(|e| Error::new(ErrorKind::NotRecorded, format!("{e:#}")))
        });
        if let Err(e) = recorded.await {
            note(&format!(
                "the audit log does not say that an answer did not count, because {reason}: {}",
                e.detail()
            ));
        }
    }
}

/// `None` as the decision means that a person did not want to answer. `reason` is only for a no.
fn entry<'a>(
    session: audit::Session<'a>,
    request: &'a PendingRequest,
    decision: Option<Decision>,
    answers: &'a BTreeMap<String, Vec<String>>,
    reason: Option<&'a str>,
) -> Action<'a> {
    match request {
        PendingRequest::PermissionRequest(asked) => {
            let (request, tool, input) = (&asked.request_id, &asked.tool, &asked.input);
            if decision == Some(Decision::Allow) {
                Action::Approved {
                    session,
                    request,
                    tool,
                    input,
                }
            } else {
                Action::Denied {
                    session,
                    request,
                    tool,
                    input,
                    reason,
                }
            }
        }
        PendingRequest::QuestionRequest(asked) => Action::Answered {
            session,
            request: &asked.request_id,
            questions: &asked.questions,
            declined: decision.is_none(),
            answers,
            reason,
        },
    }
}

/// How long the request is, and why nobody can answer it, if that is so. `waiting` is the length of all that
/// are open already.
pub(super) fn check(request: &PendingRequest, waiting: usize) -> (usize, Option<&'static str>) {
    let Ok(text) = serde_json::to_string(request) else {
        return (0, Some("it cannot be shown"));
    };
    // The log needs the answer beside the questions, and escaped it can take six times the room.
    let more = match request {
        PendingRequest::PermissionRequest(_) => 0,
        PendingRequest::QuestionRequest(_) => 6 * MAX_ANSWER,
    };
    let (session, none) = (audit::Session { id: "", name: "" }, BTreeMap::new());
    let refused = if !is_readable(&text) {
        Some("it is nested too deep to be shown")
    } else if !audit::fits(entry(session, request, None, &none, Some(AFTER_STOP)), more) {
        Some("it is too long to be recorded whole")
    } else if waiting + text.len() > MAX_OPEN {
        Some("too much waits for an answer already")
    } else {
        None
    };
    (text.len(), refused)
}

/// Says why nobody can answer the request, in place of what it was about. Nobody may take a part for all of
/// it, so nothing of it stays.
fn leave_out(request: &mut PendingRequest, why: &str, bytes: usize) {
    let why = format!("Denied by Jack Pilot and not shown here, because {why} ({bytes} bytes).");
    match request {
        PendingRequest::PermissionRequest(request) => {
            request.input = json!({});
            request.reason = why;
            // Only a name, but Jack decides how long it is.
            if request.tool.len() > 256 {
                request.tool = "?".into();
            }
        }
        PendingRequest::QuestionRequest(request) => {
            request.questions = vec![Question {
                id: String::new(),
                header: "Denied".into(),
                question: why,
                multi_select: false,
                options: Vec::new(),
            }];
        }
    }
}

/// What a person has to know about the file that a tool would write. The guard refuses each `.git`, but a
/// repository can have its files in a folder with any other name, and Jack asks about it like about any file.
async fn about_target(request: &PermissionRequest) -> Option<&'static str> {
    if request.tool == "Read" {
        return None;
    }
    let path = |name: &str| request.input.get(name).and_then(Value::as_str);
    let path = PathBuf::from(path("file_path").or_else(|| path("notebook_path"))?);
    let look = tokio::task::spawn_blocking(move || belongs_to_git(&path));
    match timeout(LOOK, look).await {
        Ok(Ok(Some(false))) => None,
        Ok(Ok(Some(true))) => Some(OF_GIT),
        _ => Some(MAYBE_OF_GIT),
    }
}

/// `None` if that cannot be told. Reads files.
pub(super) fn belongs_to_git(path: &Path) -> Option<bool> {
    let is_of_git = |folder: &Path| {
        let has = |name: &str| folder.join(name).is_dir();
        folder.join("HEAD").exists() && has("objects") && has("refs")
    };
    let real = path.is_absolute().then(|| real(path, 8))??;
    Some(real.ancestors().any(is_of_git))
}

/// Where a path leads, also if the file or its folder is not there yet.
fn real(path: &Path, links: u8) -> Option<PathBuf> {
    if let Ok(real) = path.canonicalize() {
        return Some(real);
    }
    let parent = path.parent()?;
    match std::fs::read_link(path) {
        Ok(to) => real(&parent.join(to), links.checked_sub(1)?),
        Err(_) => Some(real(parent, links)?.join(path.file_name()?)),
    }
}
