//! What a phone makes notifications from: a turn has finished, or it ended with a problem, or Jack asks.
//!
//! **An event says nothing about the work.** It can be on a lock screen, so it has the name of the session and
//! where to look, and nothing that somebody typed or that Jack said. That is also true for the file.
//!
//! **Nobody waits for an event.** The task that writes the messages of a session only leaves it here. Then it
//! is saved, and only then shown, so that no number is ever given to a second one. Each connection looks for
//! what is new when it has time. A slow one finds an event in its last state, and misses one only if so many
//! came meanwhile that it is not kept any more.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jack_pilot_proto::wire::{attention_kind, Attention};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::runtime::Handle;
use tokio::sync::watch;
use uuid::Uuid;

use crate::devices::now;
use crate::session::note;
use crate::state::{Folder, VERSION};

pub(crate) const FILE: &str = "events.json";
/// More notifications than anybody reads. See [`List::drop_old`].
const KEPT: usize = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Done,
    Problem,
    Question,
}

impl Kind {
    fn name(self) -> &'static str {
        match self {
            Self::Done => attention_kind::DONE,
            Self::Problem => attention_kind::PROBLEM,
            Self::Question => attention_kind::QUESTION,
        }
    }

    /// Of a `result` of Jack's. `None` if a person has interrupted the turn.
    ///
    /// Seen with Jack 0.2.5175 and with a later build that has the private line, both with a scripted model:
    ///
    /// | How the turn ended | `subtype` | `is_error` | `stop_reason` | here |
    /// |---|---|---|---|---|
    /// | with an answer | `success` | false | `end_turn` | done |
    /// | at the limit of `--max-turns` | `success` | false | `error` | done |
    /// | Jack's own check was not content, 0.2.5175 | `success` | false | `budget_exhausted` | done |
    /// | the same, the later build | `evidence_gap` | true | `budget_exhausted` | problem |
    /// | with an interrupt | `error` | true | `interrupted` | none |
    /// | with a signal from somebody else | `error` | true | `interrupted` | problem |
    ///
    /// After `evidence_gap` there is an answer, but Jack found no proof for what it says, so a person should
    /// look. The last two differ in `stop_gate.ending`. Without a model there is no `result`: Jack ends in the
    /// middle of the turn. `is_error` decides about any other `subtype`.
    pub fn of_result(result: &str) -> Option<Self> {
        let result = serde_json::from_str::<Value>(result).unwrap_or_default();
        if result["stop_reason"] == "interrupted" {
            let killed = result["stop_gate"]["ending"] == "interrupted_from_outside";
            return killed.then_some(Self::Problem);
        }
        let is_error = result["is_error"].as_bool();
        let is_error = is_error.unwrap_or(result["subtype"] != "success");
        Some(if is_error { Self::Problem } else { Self::Done })
    }
}

/// A cheap handle to the one list of this daemon.
#[derive(Clone)]
pub(crate) struct Events(Arc<Shared>);

struct Shared {
    folder: Arc<Folder>,
    list: Mutex<List>,
    /// The last change that is on disk, so that clients may see it.
    shown: watch::Sender<u64>,
    /// Held while the file is written. Taken before the list.
    writing: Mutex<()>,
}

#[derive(Default)]
struct List {
    /// The oldest first.
    kept: VecDeque<Kept>,
    /// From the id of an open request to its event. Not in the file: no request outlives the daemon.
    open: HashMap<String, u64>,
    /// How many there were since the start.
    changes: u64,
    /// Somebody is about to save.
    saving: bool,
    /// The daemon before this one has ended in good order.
    ended_before: bool,
    /// This one is ending.
    ended: bool,
}

#[derive(Clone, Serialize, Deserialize)]
struct Kept {
    #[serde(flatten)]
    event: Attention,
    /// The newest event when this one was handled. A client that has a newer one has heard of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    handled_at: Option<u64>,
    /// The number of its last change. 0 if it is from before the start.
    #[serde(skip)]
    change: u64,
}

#[derive(Serialize, Deserialize)]
struct Stored {
    version: u32,
    /// The daemon has ended in good order, and none has run since then.
    #[serde(default)]
    ended: bool,
    events: VecDeque<Kept>,
}

impl List {
    fn newest(&self) -> u64 {
        self.kept.back().map_or(0, |last| last.event.id)
    }

    /// The oldest goes first, but none whose question is open: its notification has to go away one day. One that
    /// was handled is as new as that, so that clients have time to hear of it.
    fn drop_old(&mut self) {
        while self.kept.len() > KEPT {
            // Not the newest, because the next id comes from it.
            let old = self.kept.iter().enumerate().take(self.kept.len() - 1);
            let closed = old.filter(|(_, kept)| {
                kept.event.handled || kept.event.kind != attention_kind::QUESTION
            });
            let age = |(_, kept): &(usize, &Kept)| kept.handled_at.unwrap_or(kept.event.id);
            let Some((oldest, _)) = closed.min_by_key(age) else {
                return;
            };
            self.kept.remove(oldest);
        }
    }

    fn handle(&mut self, id: u64) {
        let (newest, change) = (self.newest(), self.changes + 1);
        let event = self.kept.iter_mut().find(|kept| kept.event.id == id);
        if let Some(kept) = event {
            kept.event.handled = true;
            kept.handled_at = Some(newest);
            kept.change = change;
            self.changes = change;
        }
    }
}

impl Events {
    /// The events are not worth a daemon that does not start, so with a file that is damaged the list is empty.
    pub fn open(folder: Arc<Folder>) -> Self {
        let stored = folder.load::<Stored>(FILE).unwrap_or_else(|e| {
            note(&format!("warning: the recent events are lost: {e:#}"));
            None
        });
        let mut list = List::default();
        if let Some(stored) = stored {
            list.ended_before = stored.ended;
            list.kept = stored.events;
            let newest = list.newest();
            // The daemon before this one may not have come to say it, but nobody can answer them any more.
            for kept in &mut list.kept {
                if kept.event.kind == attention_kind::QUESTION && !kept.event.handled {
                    kept.event.handled = true;
                    kept.handled_at = Some(newest);
                }
            }
        }
        Self(Arc::new(Shared {
            folder,
            list: Mutex::new(list),
            shown: watch::Sender::new(0),
            writing: Mutex::default(),
        }))
    }

    fn list(&self) -> MutexGuard<'_, List> {
        // No change here can panic halfway.
        self.0.list.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the daemon before this one was killed, so that nobody could know of a turn that was lost.
    fn after_a_crash(&self) -> bool {
        !self.list().ended_before
    }

    /// The daemon runs. Call it once it has looked at the sessions that the last one left: from now on, an end
    /// without [`Events::end`] is a crash. Waits for the disk.
    pub fn begin(&self) {
        let ended_before = std::mem::take(&mut self.list().ended_before);
        if ended_before {
            self.save();
        }
    }

    /// The daemon ends in good order, and nothing after this is an event: the turns that run now are cut off
    /// because a person or the Mac wants it. Waits for the disk.
    pub fn end(&self) {
        self.list().ended = true;
        self.save();
    }

    fn add(&self, session: Uuid, name: String, kind: Kind, seq: u64, request: Option<&str>) {
        let mut list = self.list();
        if list.ended {
            return;
        }
        let ts = now();
        // The time, so that they also grow if the file got lost.
        let id = ts.max(list.newest() + 1);
        let event = Attention {
            id,
            session: session.to_string(),
            name,
            kind: kind.name().into(),
            ts,
            seq,
            handled: false,
        };
        list.changes += 1;
        let change = list.changes;
        list.kept.push_back(Kept {
            event,
            handled_at: None,
            change,
        });
        list.drop_old();
        if let Some(request) = request {
            list.open.insert(request.into(), id);
        }
        self.changed(list);
    }

    /// Nobody can answer this request any more, or somebody has.
    fn closed(&self, request: &str) {
        let mut list = self.list();
        let Some(id) = list.open.remove(request) else {
            return;
        };
        list.handle(id);
        self.changed(list);
    }

    /// Sees to it that somebody saves the list, and shows it then.
    fn changed(&self, mut list: MutexGuard<'_, List>) {
        if std::mem::replace(&mut list.saving, true) {
            return;
        }
        drop(list);
        let this = self.clone();
        let save = move || {
            while this.is_behind() {
                this.save();
            }
        };
        match Handle::try_current() {
            Ok(runtime) => drop(runtime.spawn_blocking(save)),
            // Only in tests: there is no task that could be held up.
            Err(_) => save(),
        }
    }

    /// Whether there is a change that is not on disk. If not, the next one has to look for somebody again.
    fn is_behind(&self) -> bool {
        let mut list = self.list();
        list.saving = list.changes != *self.0.shown.borrow();
        list.saving
    }

    /// If the disk does not take it, clients see it all the same: then a crash can only lose events.
    fn save(&self) {
        let writing = self.0.writing.lock();
        let _writing = writing.unwrap_or_else(PoisonError::into_inner);
        let (stored, change) = {
            let list = self.list();
            let stored = Stored {
                version: VERSION,
                ended: list.ended,
                events: list.kept.clone(),
            };
            (stored, list.changes)
        };
        if let Err(e) = self.0.folder.save(FILE, &stored) {
            note(&format!("the recent events are not saved: {e:#}"));
        }
        self.0.shown.send_replace(change);
    }

    /// The events for one client, from now on, and before them what it missed since `last`, the newest that it
    /// has. Without `last` it is a client that knows nothing of events, or a new one, and nothing is old news.
    ///
    /// If `last` is not there, it is too old to be kept, from another list, or it was shown but never saved: the
    /// disk was full, and then the daemon was killed. Then the client gets all that are there. It can have some of
    /// them already: questions that were open for long, and in the last case finished turns too. So a client
    /// compares the `id` of every event with those that it has.
    pub fn follow(&self, last: Option<u64>) -> Follower {
        let mut shown = self.0.shown.subscribe();
        let list = self.list();
        let seen = *shown.borrow_and_update();
        let mut missed = Vec::new();
        if let Some(last) = last {
            let is_there = list.kept.iter().any(|kept| kept.event.id == last);
            let missing = |kept: &&Kept| {
                // It was handled when `last` was the newest one, or later. The client may know that already: also
                // if it broke off while it was catching up. Then it hears it again. Otherwise a notification could
                // stay for good.
                let news = kept.handled_at.is_some_and(|newest| newest >= last);
                kept.change <= seen && (!is_there || kept.event.id > last || news)
            };
            missed.extend(list.kept.iter().filter(missing).map(|k| k.event.clone()));
        }
        drop(list);
        Follower {
            events: self.clone(),
            shown,
            seen,
            missed,
        }
    }
}

/// Reads the events for one connection, or for the pushes to one device.
pub(crate) struct Follower {
    events: Events,
    shown: watch::Receiver<u64>,
    /// Every change up to this one was read.
    seen: u64,
    /// From before it began.
    missed: Vec<Attention>,
}

impl Follower {
    /// Waits for the next ones, in the order of what happened. Nothing is lost if the caller stops waiting.
    pub async fn next(&mut self) -> Vec<Attention> {
        loop {
            let new = self.read();
            if !new.is_empty() {
                return new;
            }
            if self.shown.changed().await.is_err() {
                // Not while this holds the list.
                std::future::pending().await
            }
        }
    }

    /// For a push: waits for the next event that is not handled. One at a time and never one from before it began,
    /// so that the caller gets each as it is when its turn comes, and one that was handled or dropped by then not
    /// at all.
    pub async fn next_open(&mut self) -> Attention {
        loop {
            if let Some(event) = self.read_open() {
                return event;
            }
            if self.shown.changed().await.is_err() {
                std::future::pending().await
            }
        }
    }

    fn read_open(&mut self) -> Option<Attention> {
        let shown = *self.shown.borrow_and_update();
        let list = self.events.list();
        let is_new =
            |kept: &&Kept| kept.change > self.seen && kept.change <= shown && !kept.event.handled;
        let next = list.kept.iter().filter(is_new).min_by_key(|k| k.change);
        let next = next.map(|kept| (kept.change, kept.event.clone()));
        drop(list);
        self.seen = next.as_ref().map_or(shown, |(change, _)| *change);
        next.map(|(_, event)| event)
    }

    /// Whether this event is still kept, and nobody has handled it.
    pub fn is_open(&self, id: u64) -> bool {
        let list = self.events.list();
        list.kept
            .iter()
            .any(|k| k.event.id == id && !k.event.handled)
    }

    fn read(&mut self) -> Vec<Attention> {
        if !self.missed.is_empty() {
            return std::mem::take(&mut self.missed);
        }
        let shown = *self.shown.borrow_and_update();
        let list = self.events.list();
        let is_new = |kept: &&Kept| kept.change > self.seen && kept.change <= shown;
        let mut new: Vec<_> = list.kept.iter().filter(is_new).collect();
        new.sort_by_key(|kept| kept.change);
        let new = new.into_iter().map(|kept| kept.event.clone()).collect();
        self.seen = shown;
        new
    }
}

/// Tells of one session, with the name that it has at that moment.
#[derive(Clone)]
pub(crate) struct Teller {
    pub events: Events,
    pub session: Uuid,
    pub name: Arc<dyn Fn() -> String + Send + Sync>,
}

impl Teller {
    /// `seq` is the message to open. `request` is the id of the request, if this is a question.
    pub fn tell(&self, kind: Kind, seq: u64, request: Option<&str>) {
        let name = (self.name)();
        self.events.add(self.session, name, kind, seq, request);
    }

    pub fn closed(&self, request: &str) {
        self.events.closed(request);
    }

    /// See [`Events::after_a_crash`].
    pub fn after_a_crash(&self) -> bool {
        self.events.after_a_crash()
    }
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use futures_util::FutureExt;

    use super::*;
    use crate::state::tests::{open, private_tempdir};

    fn teller(dir: &Path) -> Teller {
        Teller {
            events: open(dir).unwrap().events(),
            session: Uuid::nil(),
            name: Arc::new(|| "login-fix".into()),
        }
    }

    /// What is there for it now, without waiting.
    fn now_at(follower: &mut Follower) -> Vec<(u64, bool)> {
        let new = follower.next().now_or_never().unwrap_or_default();
        new.iter().map(|event| (event.seq, event.handled)).collect()
    }

    #[test]
    fn events_a_result_counts_as_the_table_says() {
        let gap = "budget_exhausted";
        let none = Value::Null;
        for (subtype, is_error, reason, ending, kind) in [
            ("success", Some(false), "end_turn", "", Some(Kind::Done)),
            ("success", Some(false), "error", "", Some(Kind::Done)),
            ("success", Some(false), gap, "", Some(Kind::Done)),
            ("evidence_gap", Some(true), gap, "", Some(Kind::Problem)),
            ("error", Some(true), "interrupted", "aborted", None),
            ("error", Some(true), "interrupted", "", None),
            (
                "error",
                Some(true),
                "interrupted",
                "interrupted_from_outside",
                Some(Kind::Problem),
            ),
            // Unknown ones.
            ("new", Some(false), "new", "", Some(Kind::Done)),
            ("new", Some(true), "new", "", Some(Kind::Problem)),
            ("new", None, "new", "", Some(Kind::Problem)),
        ] {
            let ending = if ending.is_empty() {
                none.clone()
            } else {
                ending.into()
            };
            let result = serde_json::json!({
                "type": "result", "subtype": subtype, "is_error": is_error, "stop_reason": reason,
                "stop_gate": { "ending": ending },
            });
            assert_eq!(Kind::of_result(&result.to_string()), kind, "{result}");
        }
        assert_eq!(Kind::of_result("not JSON"), Some(Kind::Problem));
    }

    #[test]
    fn events_nobody_waits_for_a_client_that_reads_nothing() {
        let tmp = private_tempdir();
        let teller = teller(tmp.path());
        let mut slow = teller.events.follow(None);
        let mut quick = teller.events.follow(None);
        let count = KEPT as u64 + 20;
        for seq in 1..=count {
            teller.tell(Kind::Done, seq, None);
            assert_eq!(now_at(&mut quick), [(seq, false)]);
        }
        // The slow one finds what is kept, each once.
        let kept: Vec<_> = (21..=count).map(|seq| (seq, false)).collect();
        assert_eq!(now_at(&mut slow), kept);
        assert_eq!(now_at(&mut slow), []);
    }

    #[test]
    fn events_an_open_question_is_never_too_old() {
        let tmp = private_tempdir();
        let teller = teller(tmp.path());
        let mut slow = teller.events.follow(None);
        let mut quick = teller.events.follow(None);
        let full = KEPT as u64;
        for seq in [1, 2] {
            teller.tell(Kind::Question, seq, Some(&seq.to_string()));
        }
        for seq in 3..=2 * full {
            teller.tell(Kind::Done, seq, None);
        }
        now_at(&mut quick);
        teller.closed("1");
        // What comes before anybody has looked does not push it out.
        teller.tell(Kind::Done, 2 * full + 1, None);
        assert_eq!(now_at(&mut quick), [(1, true), (2 * full + 1, false)]);
        // The slow one gets each as it is now, in the order of the last change.
        let done = (full + 4..=2 * full).map(|seq| (seq, false));
        let last = [(1, true), (2 * full + 1, false)];
        let kept: Vec<_> = [(2, false)].into_iter().chain(done).chain(last).collect();
        assert_eq!(kept.len(), KEPT);
        assert_eq!(now_at(&mut slow), kept);
        // Once it is handled, it goes like any other.
        for seq in 0..full {
            teller.tell(Kind::Done, seq, None);
        }
        let mut all = teller.events.follow(Some(0));
        let done: Vec<_> = (0..full).map(|seq| (seq, false)).collect();
        assert_eq!(now_at(&mut all), [&[(2, false)], &done[1..]].concat());
    }

    #[test]
    fn events_ids_grow_also_if_each_question_is_open() {
        let tmp = private_tempdir();
        let teller = teller(tmp.path());
        let mut all = teller.events.follow(None);
        for seq in 0..KEPT as u64 {
            teller.tell(Kind::Question, seq, Some(&seq.to_string()));
        }
        for seq in 0..20 {
            teller.tell(Kind::Done, seq, None);
            let new = all.next().now_or_never().unwrap();
            let newest = new.last().unwrap().id;
            assert_eq!(teller.events.list().newest(), newest);
            teller.tell(Kind::Done, seq, None);
            assert!(all.next().now_or_never().unwrap()[0].id > newest);
        }
    }

    #[test]
    fn events_an_orderly_end_is_not_a_crash() {
        let tmp = private_tempdir();
        let first = teller(tmp.path());
        assert!(first.after_a_crash(), "nothing says that it ended");
        first.events.begin();
        first.tell(Kind::Done, 1, None);
        first.events.end();
        first.tell(Kind::Problem, 2, None);
        drop(first);

        // One that only looks changes nothing.
        assert!(!teller(tmp.path()).after_a_crash());
        let second = teller(tmp.path());
        assert!(!second.after_a_crash());
        let mut all = second.events.follow(Some(0));
        assert_eq!(now_at(&mut all), [(1, false)]);
        second.events.begin();
        drop((second, all));
        assert!(teller(tmp.path()).after_a_crash());
    }

    #[test]
    fn events_a_damaged_file_costs_only_the_events() {
        let tmp = private_tempdir();
        let first = teller(tmp.path());
        first.tell(Kind::Done, 1, None);
        let mut all = first.events.follow(Some(0));
        let old = all.next().now_or_never().unwrap()[0].id;
        drop((first, all));
        let file = tmp.path().join(FILE);
        std::fs::write(&file, "{").unwrap();
        let next = teller(tmp.path());
        next.tell(Kind::Done, 2, None);
        // Also one that has an event which is not there any more.
        let mut all = next.events.follow(Some(old));
        let new = all.next().now_or_never().unwrap();
        assert_eq!(new.len(), 1);
        assert!(new[0].id >= old);
        assert!(std::fs::read_to_string(file).unwrap().contains("login-fix"));
    }
}
