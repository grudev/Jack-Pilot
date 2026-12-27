//! `jack-pilot setup`: sets up this Mac step by step, and `--undo` takes it back.
//!
//! This is the frame that every step plugs into. The frame, and not the step, keeps the order: check, explain,
//! ask, apply, verify. It also asks for the yes and writes the record, so no step can forget either:
//! - Before each change it writes down what is there now and what will be, and only then lets the step make it.
//!   See `record.rs`.
//! - Ctrl-C just ends the program, at any point. The next run compares the change that was in doubt with what
//!   is there: the new value means that it was made; the old one means that it wasn't, and then the step
//!   takes its usual way again; anything else was somebody else, so the person decides.
//! - What somebody else changed since is shown, and only a yes lets the wizard write over it, also when it
//!   undoes.
//!
//! Everything outside goes through a [`Place`], see `place.rs`.
//!
//! A new step gets a file of its own here and one line in [`steps`].

mod config;
mod folders;
mod pair;
mod place;
mod record;
mod service;
mod sleep;
mod ssh;
mod system;
mod wireguard;

use anyhow::{ensure, Context, Result};

pub use folders::ProjectFolders;
pub use pair::PairDevice;
pub use place::{Folders, Outside, Place, Programs};
pub use record::{Change, Thing, Value};
use record::{Entry, Progress, Record};
pub use service::Service;
pub use sleep::Sleep;
pub use ssh::{confirm as confirm_ssh, Ssh};
pub use system::System;
pub use wireguard::WireGuard;

use crate::admin::printable;

/// What the wizard does, in this order.
pub(crate) fn steps() -> Vec<Box<dyn Step>> {
    vec![
        Box::new(System::default()),
        Box::new(WireGuard),
        Box::new(Ssh),
        Box::new(Sleep),
        Box::new(ProjectFolders::default()),
        Box::new(Service::from_terminal()),
        Box::new(PairDevice::default()),
    ]
}

/// What a step finds. The line is one sentence for the person.
pub enum Found {
    AlreadyRight(String),
    NotNeeded(String),
    ToDo,
    /// The setup can't go on, and that is no fault of it. The text says what the person has to do first.
    Stop(String),
}

/// What a step wants to do after its own questions.
pub enum Plan {
    /// In this order, and each with the value that it will have. What has it already is left out.
    Changes(Vec<(Thing, Value)>),
    /// Nothing, and why, as one sentence for the person.
    Skip(String),
    /// As [`Found::Stop`].
    Stop(String),
}

/// How a change is taken back.
pub enum Undo {
    Go,
    /// Only after a yes to this question.
    Ask(String),
    /// Only after a yes to this question, and then nothing is there, also if something was there before the
    /// setup: that was not kept. For a value that is not kept, so that nobody can tell who made it.
    Clear(String),
    /// Yes, but what was there before the setup can't come back, so that nothing is there then.
    Remove,
    /// Not at all: it stays, and leaves the record. The text tells the person how to do it by hand.
    Stay(String),
}

/// One step of the setup. The frame calls these functions, and only it does.
///
/// Only `make` and `undo` may change anything outside the step, and `clean_up` what they left half-made.
pub trait Step {
    /// In the record. It stays the same from version to version.
    fn id(&self) -> &'static str;

    fn title(&self) -> &'static str;

    /// Removes what a run left half-made that was stopped in the middle of `make`: `look` doesn't see it, so to
    /// the frame it is as if nothing had happened. The frame calls it first, also before an undo.
    fn clean_up(&mut self, _place: &mut Place) -> Result<()> {
        Ok(())
    }

    /// Whether anything is left to do. Only reads and asks nothing. It has to look at everything that makes
    /// the step right: after a stop, nobody else does.
    fn check(&mut self, place: &mut Place) -> Result<Found>;

    /// What the step will do, and why. Shown before any question.
    fn explain(&self) -> String;

    /// Whether the step is only for people who need to reach this Mac when they are away. The frame asks
    /// that, once for all such steps.
    fn only_for_remote_access(&self) -> bool {
        false
    }

    /// The questions of the step itself, for example which folders. Then what it wants to change: the frame
    /// shows that and asks for the yes.
    fn plan(&mut self, place: &mut Place) -> Result<Plan>;

    /// What is there now, for a thing from [`Step::plan`] or from the record of an earlier run. Only reads.
    /// If it can't tell, that is an error and not [`Value::nothing`].
    fn look(&mut self, place: &mut Place, thing: &Thing) -> Result<Value>;

    /// Makes one change, if possible in a single step, so that a stop leaves the old value or the new one.
    fn make(&mut self, place: &mut Place, change: &Change) -> Result<()>;

    /// How this change is taken back. Only reads.
    fn before_undo(&mut self, _place: &mut Place, _change: &Change) -> Result<Undo> {
        Ok(Undo::Go)
    }

    /// Whether [`Step::before_undo`] answers [`Undo::Stay`] to every change of this step. Then an undo goes on
    /// also if [`Step::look`] fails: there is nothing to take back, and the older changes still wait.
    fn always_stays(&self) -> bool {
        false
    }

    /// Brings `change.before` back. It can be a change from an earlier run, so everything that is needed has to
    /// be in it or outside.
    fn undo(&mut self, place: &mut Place, change: &Change) -> Result<()>;

    /// Whether the step does what it is for, after all its changes. The frame has checked each value already.
    fn verify(&mut self, place: &mut Place) -> Result<()>;

    /// The last line of the step, after [`Step::verify`].
    fn done(&self) -> &'static str {
        "Done and checked."
    }
}

/// Goes through the steps, and on from where an earlier run stopped.
pub fn run(place: &mut Place, steps: &mut [Box<dyn Step>]) -> Result<()> {
    let options = place::state_option(&place.folders);
    let record = Record::open(place)?;
    let mut frame = Frame { place, record };
    frame.tell(
        "This sets up Jack Pilot on this Mac, step by step. Each step says what it will do, and nothing \
         changes without your yes: only the letter y is one. Commands that need an administrator are shown \
         before they run.\n\
         You can stop at any time with Ctrl-C and run this again: it goes on where it stopped.",
    )?;
    frame.show_answer()?;

    let mut ends = Vec::new();
    for step in steps.iter_mut() {
        let title = step.title();
        frame.tell(&format!("\n{title}"))?;
        match frame.step(step.as_mut()) {
            Ok(end) => {
                let stop = matches!(end, End::Stopped);
                ends.push((title, end));
                if stop {
                    frame.sum_up(&ends, &options)?;
                    return frame
                        .tell(&format!("To go on, run `jack-pilot setup{options}` again."));
                }
            }
            Err(e) => {
                frame.sum_up(&ends, &options)?;
                return Err(e).with_context(|| {
                    format!(
                        "the setup stopped at the step \"{title}\". To go on, run \
                         `jack-pilot setup{options}` again"
                    )
                });
            }
        }
    }
    if ends.iter().all(|(_, end)| matches!(end, End::NotNeeded(_))) {
        frame.tell("\nThere is nothing to set up yet.")?;
    }
    frame.sum_up(&ends, &options)
}

/// Takes back what is in the record, the newest first.
pub fn undo(place: &mut Place, steps: &mut [Box<dyn Step>]) -> Result<()> {
    let options = place::state_option(&place.folders);
    let nothing = "There is nothing to undo: the setup has changed nothing here.";
    let Some(record) = Record::open_if_any(place)? else {
        return place.say(nothing);
    };
    let mut frame = Frame { place, record };
    if frame.record.entries().is_empty() && frame.record.remote_access().is_none() {
        return frame.tell(nothing);
    }
    frame.tell(
        "This takes back what the setup changed, the newest first. You can stop at any time with Ctrl-C and \
         run this again: it goes on where it stopped.",
    )?;

    for step in steps.iter_mut() {
        step.clean_up(frame.place)?;
    }
    let mut left = Vec::new();
    // From the end, so that removing one doesn't move those that are still to come.
    for at in (0..frame.record.entries().len()).rev() {
        let entry = frame.record.entries()[at].clone();
        let shown = entry.change.thing.shown();
        let Some(step) = steps.iter_mut().find(|step| step.id() == entry.step) else {
            frame.tell(&format!(
                "\n{shown}: this version of jack-pilot does not know the step \"{}\" that changed it, so it \
                 stays as it is.",
                printable(&entry.step)
            ))?;
            left.push(shown);
            continue;
        };
        let undone = frame.undo_one(step.as_mut(), &entry).with_context(|| {
            format!(
                "undoing stopped at {shown}. To go on, run `jack-pilot setup --undo{options}` again"
            )
        })?;
        if undone {
            frame.record.remove(frame.place, at)?;
        } else {
            left.push(shown);
        }
    }
    frame.record.set_remote_access(frame.place, None)?;

    if left.is_empty() {
        return frame.tell("\nDone. Nothing that the setup changed is left to undo.");
    }
    frame.tell("\nDone, but these are left as they are:")?;
    for shown in &left {
        frame.tell(&format!("  {shown}"))?;
    }
    frame.tell("To be asked about them again:")?;
    frame.tell_undo(&options)
}

/// How a step ended.
enum End {
    Right,
    NotNeeded(String),
    /// With what was changed.
    Changed(Vec<String>),
    /// And why.
    Skipped(String),
    /// The setup ends here, and the person knows why.
    Stopped,
}

struct Frame<'a> {
    place: &'a mut Place,
    record: Record,
}

impl Frame<'_> {
    fn tell(&mut self, text: &str) -> Result<()> {
        tell(self.place, text)
    }

    /// On a line of its own that is never broken, so that it can be copied.
    fn tell_undo(&mut self, options: &str) -> Result<()> {
        self.place
            .say(&format!("  jack-pilot setup --undo{options}"))
    }

    fn step(&mut self, step: &mut dyn Step) -> Result<End> {
        step.clean_up(self.place)?;
        self.settle(step)?;
        match step.check(self.place)? {
            Found::AlreadyRight(line) => {
                self.tell(&format!("Already right: {line}"))?;
                return Ok(End::Right);
            }
            Found::NotNeeded(line) => {
                self.tell(&format!("Not needed: {line}"))?;
                return Ok(End::NotNeeded(line));
            }
            Found::ToDo => {}
            Found::Stop(why) => return self.stopped(&why),
        }
        let only_away = "It is only needed to reach this Mac when you are away.";
        let for_away = step.only_for_remote_access();
        if for_away && self.record.remote_access() == Some(false) {
            return self.skipped(only_away);
        }
        self.tell(&step.explain())?;
        if for_away && !self.remote_access()? {
            return self.skipped(only_away);
        }
        let wanted = match step.plan(self.place)? {
            Plan::Changes(wanted) => wanted,
            Plan::Skip(why) => return self.skipped(&why),
            Plan::Stop(why) => return self.stopped(&why),
        };

        let mut todo = Vec::new();
        for (thing, after) in wanted {
            let before = step.look(self.place, &thing)?;
            if !before.is(&after) {
                todo.push(Change {
                    thing,
                    before,
                    after,
                });
            }
        }
        if todo.is_empty() {
            return self.skipped("There is nothing that the setup could change.");
        }
        // What can be asked before the first change is asked here, so that a no leaves nothing half done. One
        // question can still come later: `apply` asks if somebody changes a thing meanwhile. A no there stops
        // the step in the middle, with its earlier changes made and in the record.
        for change in &todo {
            if !self.may_write_over(step.id(), change)? {
                return self.skipped("You kept what was changed since.");
            }
        }
        self.tell("This will change:")?;
        for change in &todo {
            let Change {
                thing,
                before,
                after,
            } = change;
            self.tell(&format!(
                "  {}: now {}, then {}",
                thing.shown(),
                before.shown(),
                after.shown()
            ))?;
        }
        if !self.place.ask_yes("Do this now?")? {
            return self.skipped("You did not say yes.");
        }

        let mut changed = Vec::new();
        for change in todo {
            let shown = change.thing.shown();
            if self.apply(step, change)? {
                changed.push(shown);
            }
        }
        step.verify(self.place).context(
            "the changes were made, but the step does not work yet. The setup can undo them with --undo",
        )?;
        self.tell(step.done())?;
        Ok(End::Changed(changed))
    }

    fn skipped(&mut self, why: &str) -> Result<End> {
        self.tell(&format!("Skipped: {why}"))?;
        Ok(End::Skipped(why.into()))
    }

    fn stopped(&mut self, why: &str) -> Result<End> {
        self.tell(why)?;
        Ok(End::Stopped)
    }

    /// Finds out about a change that was in doubt when an earlier run ended.
    fn settle(&mut self, step: &mut dyn Step) -> Result<()> {
        for at in (0..self.record.entries().len()).rev() {
            let entry = self.record.entries()[at].clone();
            if entry.step != step.id() || entry.progress != Progress::Planned {
                continue;
            }
            let Change {
                thing,
                before,
                after,
            } = &entry.change;
            let shown = thing.shown();
            let now = step.look(self.place, thing)?;
            if now.is(after) {
                self.record.mark_made(self.place, at)?;
                self.tell(&format!(
                    "The last run was stopped right after it changed {shown}."
                ))?;
            } else if now.is(before) {
                // Not made here at once: what the step made sure of before it may not hold any more. So it
                // goes its usual way again, up to the same change.
                self.record.remove(self.place, at)?;
                self.tell(&format!(
                    "The last run was stopped right before it changed {shown}."
                ))?;
            } else if !after.is(after) {
                // Nobody will ever know more about a value that is not kept. So this is said once, and the undo
                // still asks.
                self.record.mark_made(self.place, at)?;
                self.tell(&format!(
                    "The last run was stopped while it changed {shown}. Now it is {}.",
                    now.shown()
                ))?;
            } else {
                // It stays in doubt. If the step wants to write over it, `may_write_over` asks.
                self.tell(&format!(
                    "The last run was stopped while it changed {shown} from {} to {}. Now it is {}.",
                    before.shown(),
                    after.shown(),
                    now.shown()
                ))?;
            }
        }
        Ok(())
    }

    /// If the setup changed the same thing before and it has another value by now, somebody else gave it that
    /// one.
    fn may_write_over(&mut self, step: &str, change: &Change) -> Result<bool> {
        let entries = self.record.entries().iter();
        let last = entries
            .rev()
            .find(|e| e.step == step && e.change.thing == change.thing);
        let Some(last) = last else {
            return Ok(true);
        };
        if last.change.after.is(&change.before) {
            return Ok(true);
        }
        let story = given(last);
        self.ask_to_write_over(change, &story)
    }

    fn ask_to_write_over(&mut self, change: &Change, story: &str) -> Result<bool> {
        // One that is not kept is never the same as another one, also if nobody changed it.
        let who = if change.before.is(&change.before) {
            "that was not the setup"
        } else {
            "whether that was the setup is not known"
        };
        self.tell(&format!(
            "{}: {story} Now it is {}, and {who}.",
            change.thing.shown(),
            change.before.shown()
        ))?;
        let question = format!("Set it to {} all the same?", change.after.shown());
        self.place.ask_yes(&question)
    }

    /// Whether anything was left to change. An error if somebody changed it meanwhile and the person keeps that.
    fn apply(&mut self, step: &mut dyn Step, mut change: Change) -> Result<bool> {
        // Until nothing has changed while a question was open.
        loop {
            let now = step.look(self.place, &change.thing)?;
            if now.is(&change.after) {
                return Ok(false);
            }
            if now.can_be(&change.before) {
                break;
            }
            let story = format!("It was {} a moment ago.", change.before.shown());
            change.before = now;
            ensure!(
                self.ask_to_write_over(&change, &story)?,
                "{} has changed meanwhile, and you kept that",
                change.thing.shown()
            );
        }
        // One that was in doubt until now is not the newest any more. Its old value stays known.
        let doubtful = self.record.entries().iter().position(|e| {
            e.step == step.id() && e.progress == Progress::Planned && e.change.thing == change.thing
        });
        if let Some(at) = doubtful {
            self.record.mark_made(self.place, at)?;
        }

        self.record.plan(self.place, step.id(), change.clone())?;
        step.make(self.place, &change)?;
        self.place.point("after a change");
        let now = step.look(self.place, &change.thing)?;
        ensure!(
            now.can_be(&change.after),
            "{} should be {} now, but it is {}",
            change.thing.shown(),
            change.after.shown(),
            now.shown()
        );
        self.record
            .mark_made(self.place, self.record.entries().len() - 1)?;
        Ok(true)
    }

    /// Whether the change can leave the record.
    fn undo_one(&mut self, step: &mut dyn Step, entry: &Entry) -> Result<bool> {
        let change = &entry.change;
        let shown = change.thing.shown();
        let mut now = match step.look(self.place, &change.thing) {
            Err(_) if step.always_stays() => Value::not_kept(),
            looked => looked?,
        };
        if now.is(&change.before) {
            self.tell(&format!("\n{shown}: it is {} again already.", now.shown()))?;
            return Ok(true);
        }
        let mut goes = false;
        let (question, clear) = match step.before_undo(self.place, change)? {
            Undo::Stay(how) => {
                self.tell(&format!("\n{shown}: this stays. {how}"))?;
                return Ok(true);
            }
            Undo::Clear(_) | Undo::Remove if now.is_nothing() => {
                self.tell(&format!("\n{shown}: there is nothing any more."))?;
                return Ok(true);
            }
            Undo::Clear(question) => (Some(question), true),
            Undo::Ask(question) => (Some(question), false),
            Undo::Go => (None, false),
            Undo::Remove => {
                goes = true;
                (None, false)
            }
        };
        self.tell(&format!(
            "\n{shown}: now {}, and before the setup {}.",
            now.shown(),
            change.before.shown()
        ))?;
        // Until nothing has changed while a question was open.
        loop {
            if !clear && !now.is(&change.after) {
                self.tell(&format!(
                    "{} What is there now may be from somebody else.",
                    given(entry)
                ))?;
                let question = if goes {
                    "Remove it all the same?".into()
                } else {
                    format!("Set it back to {} all the same?", change.before.shown())
                };
                if !self.place.ask_yes(&question)? {
                    return self.stays();
                }
            }
            if let Some(question) = &question {
                if !self.place.ask_yes(question)? {
                    return self.stays();
                }
            }
            let seen = std::mem::replace(&mut now, step.look(self.place, &change.thing)?);
            if now.can_be(&seen) {
                break;
            }
            self.tell(&format!(
                "{shown}: It was {} a moment ago. Now it is {}.",
                seen.shown(),
                now.shown()
            ))?;
            if now.is(&change.before) {
                return Ok(true);
            }
        }
        step.undo(self.place, change)?;
        self.place.point("after an undone change");
        let now = step.look(self.place, &change.thing)?;
        ensure!(
            now.can_be(&change.before) || (clear || goes) && now.is_nothing(),
            "{shown} should be {} again, but it is {}",
            change.before.shown(),
            now.shown()
        );
        self.tell("Undone and checked.")?;
        Ok(true)
    }

    fn stays(&mut self) -> Result<bool> {
        self.tell("It stays as it is.")?;
        Ok(false)
    }

    /// Whether the person needs this Mac from away. Asked once; the answer is in the record, and
    /// [`Self::show_answer`] lets them change it.
    fn remote_access(&mut self) -> Result<bool> {
        if let Some(answer) = self.record.remote_access() {
            return Ok(answer);
        }
        let question = "Will you need to reach this Mac when you are away?";
        let answer = self.place.ask_yes(question)?;
        self.record.set_remote_access(self.place, Some(answer))?;
        Ok(answer)
    }

    fn show_answer(&mut self) -> Result<()> {
        let Some(answer) = self.record.remote_access() else {
            return Ok(());
        };
        let not = if answer { "" } else { "not " };
        self.tell(&format!(
            "\nYou said that you will {not}need to reach this Mac when you are away."
        ))?;
        if !self.place.ask_yes("Change this answer?")? {
            return Ok(());
        }
        self.record.set_remote_access(self.place, Some(!answer))?;
        if answer {
            self.tell("What the setup changed for it so far stays until you undo the setup.")?;
        }
        Ok(())
    }

    fn sum_up(&mut self, ends: &[(&str, End)], options: &str) -> Result<()> {
        self.tell("")?;
        for (title, end) in ends {
            let line = match end {
                End::Right => format!("{title}: was right already"),
                End::NotNeeded(why) => format!("{title}: not needed. {why}"),
                End::Changed(things) => format!("{title}: changed {}", things.join(", ")),
                End::Skipped(why) => format!("{title}: skipped. {why}"),
                End::Stopped => format!("{title}: the setup stopped here"),
            };
            self.tell(&line)?;
        }
        if !self.record.entries().is_empty() {
            self.tell("To undo what the setup changed:")?;
            self.tell_undo(options)?;
        }
        Ok(())
    }
}

/// What the setup did with a thing, as far as the record knows.
fn given(entry: &Entry) -> String {
    let after = entry.change.after.shown();
    match entry.progress {
        // Also one that was in doubt, see `settle`.
        Progress::Made if !entry.change.after.is(&entry.change.after) => {
            "The setup changed it before, or was stopped while it did.".into()
        }
        Progress::Made => format!("The setup set it to {after} before."),
        Progress::Planned => format!("The setup was about to set it to {after}."),
    }
}

/// For the texts of the steps too.
fn tell(place: &mut Place, text: &str) -> Result<()> {
    place.say(&wrapped(text))
}

/// Breaks lines between words, for a terminal with 80 columns. The lines after a break get the space that is
/// in front of the first one.
fn wrapped(text: &str) -> String {
    const WIDTH: usize = 80;
    let mut out = Vec::new();
    for line in text.split('\n') {
        let start: String = line.chars().take_while(|c| *c == ' ').collect();
        let mut now = String::new();
        for word in line.split(' ').filter(|word| !word.is_empty()) {
            if now.is_empty() {
                now = format!("{start}{word}");
            } else if now.chars().count() + 1 + word.chars().count() <= WIDTH {
                now = format!("{now} {word}");
            } else {
                out.push(std::mem::replace(&mut now, format!("{start}{word}")));
            }
        }
        out.push(now);
    }
    out.join("\n")
}
