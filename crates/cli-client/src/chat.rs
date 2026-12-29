//! Following one session, and prompts from standard input, across every loss of the connection.
//!
//! - **What was shown** counts, not what arrived: the next connection goes on after the last message that
//!   was shown. The number gets to the disk a moment later, so after a crash of this program a few
//!   messages can be shown again, and none is missing.
//! - **A prompt** is on disk with its id before it is sent, and until the daemon has confirmed or refused
//!   it. It is sent again with the same id, and the daemon runs an id once. Only one is on its way at a
//!   time, so that they stay in their order.
//! - **A session that does not run** because the daemon was started again is resumed when there is a
//!   prompt for it. One that somebody stopped is not: that has to be asked for.
//! - **While Jack asks,** a line is the answer: see `asking.rs`.

use std::collections::VecDeque;
use std::io;
use std::time::Duration;

use anyhow::{Context, Result};
use jack_pilot_proto::wire::{
    error_code, path, AgentFrame, ClientFrame, ControlOp, Incoming, PendingRequest,
};
use jack_pilot_proto::{MAX_CLIENT_FRAME, PROTO};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::signal::unix::{signal, Signal, SignalKind};
use tokio::time::{sleep, sleep_until, Instant};

use crate::answer::with_steps;
use crate::asking::{id_of, Asking, Taken};
use crate::client::{Client, NAME};
use crate::control::Control;
use crate::failure::Failure;
use crate::folder::{Kept, Prompt};
use crate::input::{Input, Line, Text};
use crate::link::Link;
use crate::render::{self, Step};
use crate::screen::{printable, Screen};

/// How long the daemon may take to confirm a prompt. Then a new connection asks again.
const CONFIRM_TIME: Duration = Duration::from_secs(30);
/// How often the number of the last message goes to the disk while many arrive.
const SAVE_EVERY: Duration = Duration::from_millis(500);
/// Prompts that wait. With more, nothing is read from standard input.
const MAX_WAITING: usize = 16;
/// A second Ctrl-C within this time leaves the chat.
const LEAVE_TIME: Duration = Duration::from_secs(3);
const LONGEST_WAIT: u64 = 60;

/// 1, 2, 4 … 60 seconds.
struct Waits(u64);

impl Waits {
    fn new() -> Self {
        Self(1)
    }

    fn next(&mut self) -> u64 {
        let seconds = self.0;
        self.0 = (seconds * 2).min(LONGEST_WAIT);
        seconds
    }
}

/// Why the chat is over.
enum Stop {
    /// Somebody asked for it, or there is nothing left to do.
    Done,
    Failed(anyhow::Error),
}

impl<E: Into<anyhow::Error>> From<E> for Stop {
    fn from(e: E) -> Self {
        Self::Failed(e.into())
    }
}

/// Why a connection is over, when the chat is not.
enum Break {
    Failed(Failure),
    /// There is a prompt, and Jack does not run.
    NotRunning,
}

enum Asked {
    /// Ctrl-C.
    Interrupt,
    Leave,
}

struct Signals([Signal; 3]);

impl Signals {
    fn new() -> io::Result<Self> {
        let kinds = [
            SignalKind::interrupt(),
            SignalKind::terminate(),
            SignalKind::hangup(),
        ];
        let [a, b, c] = kinds.map(signal);
        Ok(Self([a?, b?, c?]))
    }

    async fn next(&mut self) -> Asked {
        let [a, b, c] = &mut self.0;
        tokio::select! {
            _ = a.recv() => Asked::Interrupt,
            _ = b.recv() => Asked::Leave,
            _ = c.recv() => Asked::Leave,
        }
    }
}

struct Chat<'a> {
    client: &'a Client,
    screen: Screen,
    session: String,
    kept: Kept,
    /// When to save the number of the last message, if it has changed.
    save_at: Option<Instant>,
    signals: Signals,
    /// When the last Ctrl-C came, if nothing was typed since.
    interrupted: Option<Instant>,
    input: Input,
    input_over: bool,
    asking: Asking,
    connected: bool,
    /// Answers and interrupts to send now. They never wait for a new connection.
    to_send: VecDeque<ClientFrame>,
    /// The ids of the interrupts that the daemon has not confirmed.
    interrupts: Vec<String>,
    /// Prompts of this client that are not in the session yet, as far as it was shown.
    typed: Vec<String>,
    /// Whether anybody waits for the end of the turns: this run has a prompt, or was shown one. Without
    /// that, a turn from an earlier run holds up nobody.
    waits: bool,
}

pub(crate) async fn run(screen: Screen, client: &Client, session: String) -> Result<()> {
    let kept = client.folder.session(&session)?;
    // An earlier run can have left prompts, and nobody has seen their answers. One that was shown already
    // does not come again, but its `result` may.
    let left = &kept.notes.prompts;
    let typed = left.iter().filter(|p| !p.shown).map(|p| p.id.clone());
    let (typed, waits) = (typed.collect(), !left.is_empty());
    let mut chat = Chat {
        client,
        screen,
        kept,
        session,
        save_at: None,
        // Before anything is shown, so that a signal never loses what was.
        signals: Signals::new().context("cannot wait for signals")?,
        interrupted: None,
        input: Input::open().context("cannot read the input")?,
        input_over: false,
        asking: Asking::default(),
        connected: false,
        to_send: VecDeque::new(),
        interrupts: Vec::new(),
        typed,
        waits,
    };
    let ended = chat.follow().await;
    let saved = chat.save();
    let left = chat.kept.notes.prompts.len();
    if left > 0 {
        let what = format!("{left} not confirmed yet; the next `chat` sends what is left again");
        screen.note(&json!({ "client": "left", "prompts": left }), &what)?;
    }
    match ended {
        Stop::Done => saved,
        Stop::Failed(e) => Err(e),
    }
}

impl Chat<'_> {
    async fn follow(&mut self) -> Stop {
        match self.go_on().await {
            Ok(never) => match never {},
            Err(stop) => stop,
        }
    }

    async fn go_on(&mut self) -> Result<std::convert::Infallible, Stop> {
        let mut waits = Waits::new();
        // For a prompt that cannot run now, although the connection works.
        let mut tries = Waits::new();
        let mut resumed = false;
        let mut worked = false;
        loop {
            let from = self.kept.notes.seen;
            let opened = open(self.client, &self.session, from);
            let end = match self.meanwhile(opened).await? {
                Ok((link, ready)) => {
                    if worked && !self.screen.json {
                        self.screen.note(&ready, "[connected again]")?;
                    }
                    worked = true;
                    waits = Waits::new();
                    let end = self.talk(link, &ready, &mut tries, &mut resumed).await?;
                    self.disconnected()?;
                    end
                }
                Err(failure) => Break::Failed(failure),
            };
            let why = match end {
                Break::Failed(failure) => failure,
                Break::NotRunning if resumed => {
                    // It ended again before it took the prompt.
                    resumed = false;
                    let why = Failure::refused(error_code::NOT_RUNNING, "the session ended again");
                    self.pause(tries.next(), &why).await?;
                    continue;
                }
                Break::NotRunning => match self.resume().await? {
                    Ok(()) => {
                        resumed = true;
                        continue;
                    }
                    Err(Failure::Refused { code, message }) if code != error_code::BUSY => {
                        self.give_up(&code, &message)?;
                        continue;
                    }
                    Err(why @ Failure::Refused { .. }) => {
                        self.pause(tries.next(), &why).await?;
                        continue;
                    }
                    Err(failure) => failure,
                },
            };
            let again = match &why {
                Failure::Offline | Failure::Lost(_) => true,
                // Maybe the Mac is somewhere else now, and another machine has its address.
                Failure::WrongKey => worked,
                Failure::Refused { code, .. } => code == error_code::BUSY,
                Failure::NotPaired => false,
            };
            if !again {
                return Err(why.into());
            }
            self.pause(waits.next(), &why).await?;
        }
    }

    /// Waits for `work`, and takes new prompts and signals in the meantime.
    async fn meanwhile<T>(
        &mut self,
        work: impl std::future::Future<Output = T>,
    ) -> Result<T, Stop> {
        tokio::pin!(work);
        loop {
            if let Some(done) = self.step(&mut work).await? {
                return Ok(done);
            }
        }
    }

    /// Waits for `work` or for one other thing, which is taken care of. Then the result is `None`.
    async fn step<T>(
        &mut self,
        work: impl std::future::Future<Output = T>,
    ) -> Result<Option<T>, Stop> {
        let room = !self.input_over && self.kept.notes.prompts.len() < MAX_WAITING;
        let save_at = self.save_at;
        tokio::select! {
            done = work => return Ok(Some(done)),
            asked = self.signals.next() => match asked {
                Asked::Interrupt => self.interrupt()?,
                Asked::Leave => return Err(Stop::Done),
            },
            line = self.input.next(), if room => self.take(line)?,
            () = until(save_at) => self.save()?,
        }
        Ok(None)
    }

    fn save(&mut self) -> Result<()> {
        if self.save_at.take().is_some() {
            self.kept.save()?;
        }
        Ok(())
    }

    /// Ctrl-C: the first one stops the turn, a second one soon after it leaves.
    fn interrupt(&mut self) -> Result<(), Stop> {
        let last = self.interrupted.replace(Instant::now());
        if last.is_some_and(|last| last.elapsed() < LEAVE_TIME) {
            return Err(Stop::Done);
        }
        // Also when no turn seems to run: the daemon knows it better, and then nothing happens.
        let (json, text) = if self.connected {
            let id = uuid::Uuid::new_v4().to_string();
            self.interrupts.push(id.clone());
            self.to_send
                .push_back(ClientFrame::Interrupt { id: id.clone() });
            let text = "[asking Jack to stop this turn. Ctrl-C again leaves the chat]";
            (json!({ "client": "interrupting", "id": id }), text)
        } else {
            let text = "[no connection, so nothing was interrupted. Ctrl-C again leaves the chat]";
            (
                json!({ "client": "not_interrupted", "code": "offline" }),
                text,
            )
        };
        Ok(self.screen.note(&json, text)?)
    }

    fn disconnected(&mut self) -> Result<()> {
        self.connected = false;
        self.asking.lost();
        self.to_send.clear();
        if !std::mem::take(&mut self.interrupts).is_empty() {
            let json = json!({ "client": "not_interrupted", "code": "lost" });
            let text = "[the connection ended, so the turn may not be interrupted]";
            self.screen.note(&json, text)?;
        }
        Ok(())
    }

    /// Keeps a line as a prompt, if it is no answer. It is on disk before anything else happens with it.
    fn take(&mut self, line: Option<Line>) -> Result<()> {
        let Some(line) = line else {
            self.input_over = true;
            return Ok(());
        };
        // Two Ctrl-C with something typed in between are not one double one.
        self.interrupted = None;
        let line = match self.asking.take(line, self.screen)? {
            Taken::Prompt(line) => line,
            Taken::Answer(answer) => {
                self.to_send.push_back(answer);
                return Ok(());
            }
            Taken::Done => return Ok(()),
        };
        let refused = |why: &str| {
            let json = json!({ "client": "not_sent", "code": "bad_prompt", "message": why });
            self.screen.note(&json, &format!("not sent: {why}"))
        };
        const TOO_LONG: &str = "the prompt is too long";
        let (Text::Whole(line) | Text::Unfinished(line)) = line.text else {
            return refused(TOO_LONG);
        };
        let Ok(text) = String::from_utf8(line) else {
            return refused("the prompt is not UTF-8");
        };
        let text = text.trim_end_matches(['\r', '\n']);
        if text.trim().is_empty() {
            return Ok(());
        }
        let prompt = Prompt {
            id: uuid::Uuid::new_v4().to_string(),
            text: text.into(),
            shown: false,
        };
        // Over the limit, the daemon would close the connection, and again at each new try.
        if serde_json::to_string(&say(&prompt))?.len() > MAX_CLIENT_FRAME {
            return refused(TOO_LONG);
        }
        self.typed.push(prompt.id.clone());
        self.waits = true;
        self.kept.notes.prompts.push_back(prompt);
        self.kept.save()
    }

    /// Whether there is nothing left to send and no answer to wait for.
    fn is_done(&self) -> bool {
        let sent = self.input_over && self.kept.notes.prompts.is_empty();
        let answered = self.kept.notes.turns == 0 || !self.waits;
        let confirmed = self.asking.until().is_none() && self.interrupts.is_empty();
        sent && self.typed.is_empty() && answered && confirmed
    }

    /// Before the next try.
    async fn pause(&mut self, seconds: u64, why: &Failure) -> Result<(), Stop> {
        let json = json!({ "client": "waiting", "seconds": seconds, "why": why.code() });
        let text = format!("[{why}. Trying again in {seconds} s]");
        self.screen.note(&json, &text)?;
        let waiting = sleep(Duration::from_secs(seconds));
        tokio::pin!(waiting);
        loop {
            // Nobody waits for more than the messages, and there are none now.
            if self.is_done() {
                return Err(why.clone().into());
            }
            if self.step(&mut waiting).await?.is_some() {
                return Ok(());
            }
        }
    }

    async fn resume(&mut self) -> Result<Result<(), Failure>, Stop> {
        let json = json!({ "client": "resuming" });
        let text = "[the session does not run any more; asking the Mac to resume it]";
        self.screen.note(&json, text)?;
        let client = self.client;
        let session = self.session.clone();
        let resume = async {
            let mut control = Control::open(client).await?;
            control.ask(ControlOp::ResumeSession { session }).await?;
            control.close().await;
            Ok(())
        };
        self.meanwhile(resume).await
    }

    /// The oldest prompt will never run. That must not hold up the ones after it.
    fn give_up(&mut self, code: &str, why: &str) -> Result<()> {
        let Some(prompt) = self.kept.notes.prompts.pop_front() else {
            return Ok(());
        };
        self.typed.retain(|id| *id != prompt.id);
        self.kept.save()?;
        let json = json!({ "client": "not_sent", "id": prompt.id, "code": code, "message": why });
        self.screen
            .note(&json, &format!("not sent: {}", printable(why)))
    }

    /// One connection, from `ready` to its end.
    async fn talk(
        &mut self,
        mut link: Link,
        ready: &Value,
        tries: &mut Waits,
        resumed: &mut bool,
    ) -> Result<Break, Stop> {
        let newest = self.begin(ready)?;
        self.connected = true;
        // The prompt that waits for an answer, and until when.
        let mut sent: Option<(String, Instant)> = None;
        // Until when none is sent.
        let mut hold: Option<Instant> = None;
        loop {
            // First, so that nothing else gets in front of an interrupt.
            while let Some(message) = self.to_send.pop_front() {
                if let Err(failure) = link.send(&message).await {
                    return Ok(Break::Failed(failure));
                }
            }
            if self.kept.notes.seen >= newest {
                self.asking.ask(self.screen, &self.input)?;
            }
            if sent.is_none() && hold.is_none() {
                if let Some(prompt) = self.kept.notes.prompts.front() {
                    let json = json!({ "client": "sending", "id": prompt.id });
                    self.screen.show_json(&json)?;
                    if let Err(failure) = link.send(&say(prompt)).await {
                        return Ok(Break::Failed(failure));
                    }
                    sent = Some((prompt.id.clone(), Instant::now() + CONFIRM_TIME));
                }
            }
            if self.is_done() && self.kept.notes.seen >= newest {
                link.close().await;
                return Err(Stop::Done);
            }

            let limit = sent.as_ref().map(|(_, until)| *until).or(hold);
            let answer_limit = self.asking.until();
            let limit = limit.into_iter().chain(answer_limit).min();
            let next = async {
                tokio::select! {
                    message = link.next() => Some(message),
                    () = until(limit) => None,
                }
            };
            let text = match self.step(next).await? {
                None => continue,
                Some(None) if answer_limit.is_some_and(|limit| limit <= Instant::now()) => {
                    let what = "the daemon does not say what became of the answer";
                    return Ok(Break::Failed(Failure::Lost(what)));
                }
                Some(None) if sent.is_some() => {
                    let what = "the daemon does not answer the prompt";
                    return Ok(Break::Failed(Failure::Lost(what)));
                }
                Some(None) => {
                    hold = None;
                    continue;
                }
                Some(Some(Err(failure))) => return Ok(Break::Failed(failure)),
                Some(Some(Ok(text))) => text,
            };

            let Some((raw, message)) = self.read(&text)? else {
                continue;
            };
            let sent_id = sent.as_ref().map(|(id, _)| id.as_str());
            match message {
                AgentFrame::Accepted { reference } => {
                    if sent_id == Some(&reference) {
                        self.kept.notes.prompts.pop_front();
                        self.kept.save()?;
                        sent = None;
                        *tries = Waits::new();
                        *resumed = false;
                    }
                    self.interrupts.retain(|id| *id != reference);
                    self.screen.show_json(&raw)?;
                    self.asking
                        .outcome(&reference, None, self.screen, &self.input)?;
                }
                AgentFrame::Error {
                    code,
                    reference,
                    message,
                } => {
                    if let Some(reference) = &reference {
                        let error = Some((code.as_str(), message.as_str()));
                        if self.interrupts.contains(reference) {
                            self.interrupts.retain(|id| id != reference);
                            let why = with_steps(&printable(&message));
                            // The daemon's text says what became of the turn and of the open request.
                            let text = if code == error_code::CANNOT_INTERRUPT {
                                format!("[{why}]")
                            } else {
                                format!("[nothing was interrupted: {why}]")
                            };
                            self.screen.note(&raw, &text)?;
                            continue;
                        }
                        let (screen, input) = (self.screen, &self.input);
                        if self.asking.outcome(reference, error, screen, input)? {
                            self.screen.show_json(&raw)?;
                            continue;
                        }
                    }
                    // Without a `ref` there is still one message that can be too large.
                    let ours = match &reference {
                        Some(reference) => sent_id == Some(reference),
                        None => sent_id.is_some() && code == error_code::TOO_LARGE,
                    };
                    if !ours {
                        let text = format!("[error: {}]", printable(&message));
                        self.screen.note(&raw, &text)?;
                        continue;
                    }
                    self.screen.show_json(&raw)?;
                    sent = None;
                    match code.as_str() {
                        error_code::NOT_RUNNING if self.kept.notes.stopped => {
                            let why =
                                "the session was stopped. `jack-pilot-client resume` starts it \
                                       again";
                            self.give_up(&code, why)?;
                        }
                        error_code::NOT_RUNNING => {
                            link.close().await;
                            return Ok(Break::NotRunning);
                        }
                        error_code::BUSY => {
                            let seconds = tries.next();
                            let json =
                                json!({ "client": "waiting", "seconds": seconds, "why": code });
                            let text = printable(&message);
                            let text = format!("[{text}. Trying again in {seconds} s]");
                            self.screen.note(&json, &text)?;
                            hold = Some(Instant::now() + Duration::from_secs(seconds));
                        }
                        _ => self.give_up(&code, &message)?,
                    }
                }
                // Only the first one counts.
                AgentFrame::Ready { .. } => {}
                frame => self.show(&raw, &frame)?,
            }
        }
    }

    /// Looks at what the daemon still has. Returns the number of the newest message.
    fn begin(&mut self, ready: &Value) -> Result<u64> {
        let Ok(AgentFrame::Ready {
            seq,
            oldest_seq,
            pending,
            ..
        }) = AgentFrame::deserialize(ready)
        else {
            unreachable!("`open` returns nothing else");
        };
        self.screen.show_json(ready)?;
        let seen = self.kept.notes.seen;
        if seq < seen {
            // The daemon goes on from its own last number, so this side has to do the same.
            self.gap(
                seq + 1,
                seen,
                "the Mac has lost messages that were shown here",
            )?;
            self.saw(seq);
        } else if oldest_seq > seen + 1 {
            self.gap(
                seen + 1,
                oldest_seq - 1,
                "messages are missing here, the Mac has them no more",
            )?;
            self.saw(oldest_seq - 1);
        }
        let open = pending.into_iter().filter_map(|request| match request {
            Incoming::Known(request) => Some(request),
            Incoming::Unknown(_) => None,
        });
        self.asking.begin(open.collect(), seq, &self.input);
        Ok(seq)
    }

    fn gap(&mut self, from: u64, to: u64, what: &str) -> Result<()> {
        // A `result` can be among them.
        self.kept.notes.turns = 0;
        self.typed.clear();
        let json = json!({ "client": "gap", "from": from, "to": to });
        self.screen
            .show(&json, &format!("[{what}: {from} to {to}]"))
    }

    /// Decodes a message. `None` if there is nothing to do with it: a repeated one, or an unknown type,
    /// whose number still counts.
    fn read(&mut self, text: &str) -> Result<Option<(Value, AgentFrame)>> {
        let raw: Value = serde_json::from_str(text).unwrap_or_default();
        let message = Incoming::<AgentFrame>::deserialize(&raw);
        let numbered = !matches!(message, Ok(Incoming::Known(AgentFrame::Ready { .. })));
        let seq = raw["seq"].as_u64().filter(|_| numbered);
        if seq.is_some_and(|seq| seq <= self.kept.notes.seen) {
            return Ok(None);
        }
        match message {
            Ok(Incoming::Known(message)) => return Ok(Some((raw, message))),
            Ok(Incoming::Unknown(_)) => {}
            Err(_) => {
                let json = json!({ "client": "unreadable", "seq": seq });
                let text = "[a message of the daemon cannot be read]";
                self.screen.show(&json, text)?;
            }
        }
        if let Some(seq) = seq {
            self.saw(seq);
        }
        Ok(None)
    }

    fn show(&mut self, raw: &Value, frame: &AgentFrame) -> Result<()> {
        let pilot = render::pilot(frame);
        // An open request is shown when it is asked, so that its question comes right after it.
        let open = match frame {
            AgentFrame::PermissionRequest(request) => {
                Some(PendingRequest::PermissionRequest(request.clone()))
            }
            AgentFrame::QuestionRequest(request) => {
                Some(PendingRequest::QuestionRequest(request.clone()))
            }
            _ => None,
        };
        let open = open.filter(|request| self.asking.came(request.clone()));
        if let Some((id, how)) = render::end(frame) {
            // Before it is shown: what is typed after that is a prompt.
            self.asking.closed(id, how, &self.input);
        }
        match render::text(frame, pilot.as_ref()) {
            _ if self.screen.json => self.screen.show_json(raw)?,
            Some(_)
                if open
                    .as_ref()
                    .is_some_and(|r| !self.asking.is_behind(id_of(r))) => {}
            Some(_) if open.is_some() => {
                self.asking.scrolled();
                let text = "[Jack asks for one more thing, which comes after this one]";
                self.screen.note(raw, text)?;
            }
            Some(text) => {
                self.asking.scrolled();
                self.screen.show(raw, &text)?;
            }
            None => {}
        }
        let notes = &mut self.kept.notes;
        match render::step(frame, pilot.as_ref()) {
            Step::Prompt(id) => {
                self.typed.retain(|typed| typed != id);
                if let Some(prompt) = notes.prompts.iter_mut().find(|p| p.id == id) {
                    prompt.shown = true;
                }
                notes.turns += 1;
                self.waits = true;
            }
            // Its result is one more.
            Step::OwnTurn => notes.turns += 1,
            Step::TurnOver => notes.turns = notes.turns.saturating_sub(1),
            Step::Started => notes.stopped = false,
            Step::Stopped { requested } => {
                notes.stopped = requested;
                notes.turns = 0;
            }
            Step::None => {}
        }
        if let Some(seq) = raw["seq"].as_u64() {
            self.saw(seq);
        }
        Ok(())
    }

    fn saw(&mut self, seq: u64) {
        self.kept.notes.seen = seq;
        self.save_at.get_or_insert(Instant::now() + SAVE_EVERY);
    }
}

fn say(prompt: &Prompt) -> ClientFrame {
    ClientFrame::Say {
        id: prompt.id.clone(),
        text: prompt.text.clone(),
    }
}

async fn until(moment: Option<Instant>) {
    match moment {
        Some(moment) => sleep_until(moment).await,
        None => std::future::pending().await,
    }
}

/// Returns `ready` as it came. An error in its place is a [`Failure::Refused`].
pub(crate) fn open<'a>(
    client: &'a Client,
    session: &str,
    seen: u64,
) -> impl std::future::Future<Output = Result<(Link, Value), Failure>> + 'a {
    let path = path::session(session);
    let hello = ClientFrame::Hello {
        proto: PROTO,
        client: NAME.into(),
        from_seq: (seen > 0).then_some(seen),
    };
    async move {
        let mut link = client.link(&path).await?;
        link.send(&hello).await?;
        loop {
            let raw: Value = serde_json::from_str(&link.first().await?).unwrap_or_default();
            match Incoming::deserialize(&raw) {
                Ok(Incoming::Known(AgentFrame::Ready { .. })) => return Ok((link, raw)),
                Ok(Incoming::Known(AgentFrame::Error { code, message, .. })) => {
                    return Err(Failure::Refused { code, message });
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn client_waits_longer_each_time_up_to_a_minute() {
        let mut waits = Waits::new();
        let waited: Vec<_> = (0..9).map(|_| waits.next()).collect();
        assert_eq!(waited, [1, 2, 4, 8, 16, 32, 60, 60, 60]);
    }
}
