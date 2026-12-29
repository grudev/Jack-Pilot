//! What an interrupt has come to. The person who presses Stop hears that a turn is over only once it is.
//!
//! **Jack's own answer decides,** never its version nor the kind of the turn. An interrupt has worked when the
//! turn's `result` comes. Jack refuses one in three cases: in a turn that it began by itself, in the moment before it
//! writes the `result` of any other turn, and between a prompt and the moment when it begins to work on it. For the
//! daemon a turn runs by then. So a refusal counts only if no `result` comes right after it, and the text for it has
//! to be true in the last case too, where the next interrupt works.
//!
//! **Without effect,** Jack still waits for an answer to what it had asked. The person wanted no more of this
//! turn, so the daemon says no to that, see [`Approvals::deny_after_stop`], and to nothing that comes later.
//!
//! **One interrupt for a turn at a time:** another one that comes meanwhile waits for the same outcome.

use std::fmt;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::timeout;

use super::approvals::{AfterStop, Approvals, Asked, By};
use super::log::History;
use super::{Error, ErrorKind};

/// How long to wait for the end of the turn if Jack says nothing. A real one needs less than a second, also with
/// a command that ignores the signals to end, on a Mac with much else to do.
const SILENCE: Duration = Duration::from_secs(10);
/// How long to wait for it once Jack has refused, or the line to Jack has ended.
const AFTER_REFUSAL: Duration = Duration::from_secs(2);

/// `None` until it is known. Success means that the turn is over, or that there was none.
pub(super) type Outcome = watch::Receiver<Option<Result<(), Error>>>;

/// Waits until the outcome is known.
pub(super) async fn known(mut outcome: Outcome) -> Result<(), Error> {
    let done = outcome.wait_for(Option::is_some).await;
    let done = done.ok().and_then(|done| done.clone());
    done.unwrap_or_else(|| Err(Error::new(ErrorKind::Busy, "nobody waits for the turn")))
}

/// When there is nothing to wait for.
pub(super) fn no_turn() -> Outcome {
    watch::Sender::new(Some(Ok(()))).subscribe()
}

/// What came on the line since the interrupt.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Heard {
    Nothing,
    Refused,
    LineEnded,
}

/// The interrupts of one Jack.
#[derive(Default)]
pub(super) struct Stops {
    /// The last one.
    last: Mutex<Option<Stop>>,
}

struct Stop {
    /// See [`History::turn`].
    turn: u64,
    heard: watch::Sender<Heard>,
    outcome: Outcome,
}

/// Whose interrupt it is, and what was so when it came.
pub(super) struct Asking {
    pub turn: u64,
    pub open: Vec<Asked>,
    /// One for each of `open`.
    pub by: Vec<By>,
}

impl Stops {
    fn last(&self) -> MutexGuard<'_, Option<Stop>> {
        self.last.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs `send`, which tells Jack to stop, unless an interrupt of this turn waits already. `None` if `send`
    /// says that it could not. Needs a Tokio runtime.
    pub fn stop(
        &self,
        asking: Asking,
        history: &Arc<History>,
        approvals: &Arc<Approvals>,
        line_ended: Error,
        send: impl FnOnce() -> bool,
    ) -> Option<Outcome> {
        // Held until it is noted, because Jack's refusal may come first.
        let mut last = self.last();
        let waits = |stop: &&Stop| stop.turn == asking.turn && stop.outcome.borrow().is_none();
        if let Some(stop) = last.as_ref().filter(waits) {
            return Some(stop.outcome.clone());
        }
        if !send() {
            return None;
        }
        let (tell, outcome) = watch::channel(None);
        let (heard, hears) = watch::channel(Heard::Nothing);
        *last = Some(Stop {
            turn: asking.turn,
            heard,
            outcome: outcome.clone(),
        });
        let (over, approvals) = (history.over(), approvals.clone());
        tokio::spawn(async move {
            let done = match wait(asking.turn, over, hears).await {
                None => Ok(()),
                Some(Heard::LineEnded) => Err(line_ended),
                Some(heard) => {
                    let why = without_effect(heard, asking, &approvals).await;
                    Err(Error::new(ErrorKind::NoEffect(why), "the turn goes on"))
                }
            };
            tell.send_replace(Some(done));
        });
        Some(outcome)
    }

    /// Jack has refused the interrupt.
    pub fn refused(&self) {
        self.hear(Heard::Refused);
    }

    /// Jack can say nothing more about it.
    pub fn line_ended(&self) {
        self.hear(Heard::LineEnded);
    }

    fn hear(&self, what: Heard) {
        if let Some(stop) = &*self.last() {
            stop.heard.send_replace(what);
        }
    }
}

/// `None` once the turn is over, or else what was heard when the time was up.
async fn wait(
    turn: u64,
    mut over: watch::Receiver<u64>,
    mut hears: watch::Receiver<Heard>,
) -> Option<Heard> {
    let is_over = async { drop(over.wait_for(|now| *now != turn).await) };
    tokio::pin!(is_over);
    let news = async { drop(hears.wait_for(|heard| *heard != Heard::Nothing).await) };
    tokio::select! {
        biased;
        () = &mut is_over => return None,
        _ = timeout(SILENCE, news) => {}
    }
    let heard = *hears.borrow();
    if heard != Heard::Nothing && timeout(AFTER_REFUSAL, is_over).await.is_ok() {
        return None;
    }
    Some(heard)
}

async fn without_effect(heard: Heard, asking: Asking, approvals: &Arc<Approvals>) -> NoEffect {
    let mut why = NoEffect {
        refused: heard == Heard::Refused,
        denied: false,
        allowed: false,
        answered: false,
        unclear: false,
    };
    for (asked, by) in asking.open.iter().zip(asking.by) {
        match approvals.deny_after_stop(asked, by).await {
            AfterStop::Denied => why.denied = true,
            AfterStop::Allowed => why.allowed = true,
            AfterStop::Answered => why.answered = true,
            AfterStop::Closed => {}
            AfterStop::Unclear => why.unclear = true,
        }
    }
    why
}

/// Why a turn goes on after an interrupt, and what became of what was open when it came.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NoEffect {
    /// False if nothing was heard from Jack.
    refused: bool,
    denied: bool,
    allowed: bool,
    answered: bool,
    unclear: bool,
}

/// For the person who pressed Stop. An app shows at most 300 characters of it.
impl fmt::Display for NoEffect {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.refused {
            "Jack did not take this stop. This turn goes on, and Jack may ask again. If it had only just begun, \
             another stop may work."
        } else {
            "nothing was heard from Jack, so this turn may go on, and Jack may ask again."
        })?;
        if self.denied {
            f.write_str(" The open request was denied.")?;
        }
        if self.allowed {
            f.write_str(" The open request had a yes, so it may still be carried out.")?;
        }
        if self.answered {
            f.write_str(" Somebody answered the open question.")?;
        }
        if self.unclear {
            f.write_str(" The open request may still be open.")?;
        }
        f.write_str(" Stopping the session ends the turn, but commands that still run may go on.")
    }
}
