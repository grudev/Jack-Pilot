//! SSH: keys only, and only from the addresses that were chosen. It can't lock the person out: a job of launchd
//! brings the old state back after 5 minutes, unless somebody logs in from another device and confirms.
//!
//! The order never changes: the way back is in place and has shown that it works, then the change is made, and
//! then the setup waits for the confirmation. So a stop at any point leaves the old state, or the new one with
//! a way back that waits. The last command can wait long for a password. It moves a file that the way back
//! removes when its time is up, so it can't make the change after that. It can also outlive its setup. So before
//! another run takes the way back out, it removes that file too, and then looks whether the change was made.
//!
//! macOS starts sshd for each connection, so nothing has to be restarted. `ListenAddress` would limit nothing for
//! the same reason; the addresses are limited by `AllowUsers`.
//!
//! The change is one single change for the frame, with the way back inside of it: the way back is gone at the
//! end, so there is nothing of it to undo.

mod confirm;
mod files;
mod keys;
mod rules;
mod sshd;
mod way_back;

use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::PathBuf;
use std::process::Command;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};

pub use confirm::confirm;
use files::{put, Rights};
use rules::{Range, Rules};
use sshd::Sshd;
use way_back::{Swap, MINUTES};

use super::place::{shown_path, state_option};
use super::{tell, Change, Found, LastLook, Place, Plan, Step, Thing, Undo, Value};
use crate::admin::printable;
use crate::checks::{configured, tunnels};
use crate::state::peek_config;

/// In the folder of sshd. It has to come before `100-macos.conf`, because the first value counts.
const FILE: &str = "050-jack-pilot.conf";
/// In the record. It stays the same from version to version.
const NAME: &str = "SSH settings file";
/// For one call of a program that only answers a question.
const LIMIT: Duration = Duration::from_secs(20);
/// How long the wizard waits for the confirmation, in looks with a second between them. The way back should
/// have come long before.
const LOOKS: u64 = MINUTES * 60 + 60;
/// The page of System Settings with Remote Login on it.
const SHARING: &str = "x-apple.systempreferences:com.apple.Sharing-Settings.extension";

pub struct Ssh;

impl Step for Ssh {
    fn id(&self) -> &'static str {
        "ssh"
    }

    fn title(&self) -> &'static str {
        "SSH"
    }

    /// `--confirm-ssh` needs the folder as long as a change waits, and before the change it refuses anyway. If nobody
    /// can tell, the folder stays, and [`Step::last_look`] names it: the other steps don't depend on it.
    fn clean_up(&mut self, place: &mut Place) -> Result<()> {
        if files::is_in_use(place)? && change_waits(place).is_ok_and(|waits| !waits) {
            // Neither if it can't be deleted. A run says so before it changes anything, and an undo at its end.
            let _ = files::clean(place);
        }
        Ok(())
    }

    fn check(&mut self, place: &mut Place) -> Result<Found> {
        let Some(text) = conf(place)? else {
            return Ok(Found::ToDo);
        };
        let (user, _) = place.account()?;
        let Some(rules) = Rules::parse(&text).filter(|rules| rules.user() == user) else {
            return Ok(Found::ToDo);
        };
        if way_back::is_there(place)? || !tunnel(place)?.iter().all(|addr| rules.hold(*addr)) {
            return Ok(Found::ToDo);
        }
        let real = Sshd::real(place).and_then(|sshd| sshd.obeys(place, &rules));
        files::clean(place)?;
        if real.is_err() {
            return Ok(Found::ToDo);
        }
        Ok(Found::AlreadyRight(format!(
            "the settings of SSH take only keys, and only logins of {user} from {}. To choose other addresses, \
             undo the setup first.",
            rules.places()
        )))
    }

    fn explain(&self) -> String {
        format!(
            "Over SSH you reach this Mac also when the app is not enough. This step lets SSH accept only keys, \
             no passwords, and only logins of your own account from addresses that you choose. It adds one file \
             to the settings of SSH and changes no other one.\n\
             You can't lock yourself out: before the change, the setup starts a job of macOS that brings the old \
             settings back after {MINUTES} minutes, also if this window is closed. After a restart of the Mac it \
             does so at once. The change only stays if you log in from another device with a key meanwhile and \
             confirm it there. So have that device ready."
        )
    }

    fn only_for_remote_access(&self) -> bool {
        true
    }

    fn plan(&mut self, place: &mut Place) -> Result<Plan> {
        let plan = plan(place);
        let cleaned = files::clean(place);
        let plan = plan?;
        cleaned?;
        Ok(plan)
    }

    fn look(&mut self, place: &mut Place, thing: &Thing) -> Result<Value> {
        ensure!(
            thing.name == NAME,
            "\"{}\" is not from this step",
            thing.name
        );
        Ok(conf(place)?.map_or(Value::nothing(), Value::without_secret))
    }

    fn make(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        let made = make(place, change);
        let cleaned = files::clean(place);
        made?;
        cleaned
    }

    fn before_undo(&mut self, place: &mut Place, change: &Change) -> Result<Undo> {
        if change.before.is_nothing() {
            tell(
                place,
                "\nWithout this file, SSH accepts again what macOS lets it, and that can be passwords from any \
                 address. If you don't use SSH, turn Remote Login off.",
            )?;
        }
        Ok(Undo::Go)
    }

    fn undo(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        // First the old state, and then the way back: whenever this ends, one of the two is there.
        let undone = restore(place, &change.before).and_then(|()| way_back::take_out(place));
        let cleaned = files::clean(place);
        undone?;
        cleaned
    }

    fn verify(&mut self, place: &mut Place) -> Result<()> {
        let text = conf(place)?.context("the SSH file is gone")?;
        let rules = Rules::parse(&text).context("the SSH file is not as the setup wrote it")?;
        ensure!(
            !way_back::is_there(place)?,
            "the way back of SSH still waits"
        );
        let real = Sshd::real(place).and_then(|sshd| {
            sshd.test(place)?;
            sshd.obeys(place, &rules)
        });
        files::clean(place)?;
        real
    }

    fn brings_back(&self) -> Option<&'static str> {
        Some(
            "that is what was there before. The way back of the setup can have done that, because nobody confirmed \
             the change",
        )
    }

    fn last_look(&mut self, place: &mut Place, undoing: bool) -> Result<LastLook> {
        if !undoing {
            return Ok(LastLook::default());
        }
        let mut left = way_back::name_what_is_left(place, conf_path(place))?;
        if files::is_in_use(place)? {
            let folder = files::path(place).display().to_string();
            let why = match change_waits(place) {
                Ok(true) => "a change to SSH still waits for its confirmation".into(),
                Ok(false) => "it was not removed".into(),
                Err(e) => format!("whether a change to SSH still waits can't be told: {e:#}"),
            };
            tell(
                place,
                &format!("\nThe folder of the setup for SSH stays, because {why}."),
            )?;
            left.push(format!("folder of the setup for SSH ({folder})"));
        }
        Ok(LastLook {
            told: !left.is_empty(),
            left,
        })
    }
}

/// Whether a change is made that nobody has confirmed yet. That the way back is there is not enough: launchd has it
/// before the change already.
fn change_waits(place: &mut Place) -> Result<bool> {
    let now = conf(place)?.map(String::into_bytes);
    Ok(way_back::is_there(place)? && now != way_back::old(place)?)
}

fn conf_path(place: &Place) -> PathBuf {
    place.folders.sshd_config_d.join(FILE)
}

/// What is in our file now.
fn conf(place: &Place) -> Result<Option<String>> {
    let path = conf_path(place);
    let text = files::read(&path)?.map(String::from_utf8).transpose();
    text.with_context(|| format!("{} is not text", path.display()))
}

/// The addresses of the tunnel that the daemon listens on, as the step before this one saved them.
fn tunnel(place: &mut Place) -> Result<Vec<IpAddr>> {
    let config = peek_config(&place.folders.state)?;
    let configured = configured(&config.listen);
    let tunnels = tunnels(&place.addresses()?).into_iter().map(|t| t.addr);
    Ok(tunnels
        .filter(|addr| addr.is_ipv4() && configured.contains(addr))
        .collect())
}

fn plan(place: &mut Place) -> Result<Plan> {
    let (user, uid) = place.account()?;
    if uid == 0 {
        return Ok(Plan::Stop(
            "Run the setup as yourself and not with sudo. Nothing was changed.".into(),
        ));
    }
    let is_left = way_back::is_there(place)?;
    if is_left {
        let now = conf(place)?.map(String::into_bytes);
        if now != way_back::old(place)? {
            return wait_again(place);
        }
    }
    // Before the person is asked to turn Remote Login on: without the clock this step can never be done, and until
    // it is done, SSH also accepts passwords.
    if !way_back::has_clock(place)? {
        if is_left && way_back::removes_itself(place)? {
            tell(
                place,
                "An earlier run ended before it changed SSH. Its way back is still there, and it removes itself when \
                 macOS runs it.",
            )?;
        }
        let what = "The setup can't change SSH safely on this Mac. It has to be able to take the change back by \
                    itself in time, or you could be locked out, and this Mac does not tell the time that it needs \
                    for that.";
        return leave(place, what, &[], "");
    }
    if is_left {
        tell(
            place,
            "An earlier run ended before it changed SSH. Its way back still waits, but it has nothing to bring \
             back. It is replaced.",
        )?;
    }
    if !remote_login_is_on(place)? {
        return Ok(Plan::Skip(
            "Remote Login is off, so nobody can log in over SSH. Run the setup again when you want to use it.".into(),
        ));
    }

    let custom = sshd::custom_rules(place, &user)?;
    if !custom.is_empty() {
        let what = "This Mac has SSH rules that are neither from macOS nor from this setup:";
        return leave(
            place,
            what,
            &custom,
            "The setup does not mix its own rules with them.",
        );
    }
    let others = sshd::other_accounts(place, &user)?;
    if !others.is_empty() {
        let what =
            "The setup would let only your own account use SSH. That does not fit to this Mac:";
        let how = "In System Settings > General > Sharing, the button beside Remote Login shows who may use it. \
                   If only you should, choose \"Only these users\" there with your account alone.";
        return leave(place, what, &others, how);
    }
    if let Some(why) = ask_about_keys(place, &user, uid)? {
        return leave(place, &why, &[], "");
    }

    let Some(ranges) = ask_ranges(place)? else {
        return Ok(Plan::Skip("You chose no addresses for SSH.".into()));
    };
    let Some(rules) = Rules::new(&user, ranges) else {
        let why = "The name of your account has characters that mean something else to sshd.";
        return leave(place, why, &[], "");
    };
    rehearse(place, &rules.text())?;

    let path = conf_path(place).display().to_string();
    match conf(place)? {
        Some(old) => place.say(&format!("\n{path} has this now:\n\n{old}"))?,
        None => place.say(&format!("\n{path} is not there now."))?,
    }
    place.say(&format!(
        "It will have this, and sshd takes it:\n\n{}",
        rules.text()
    ))?;
    tell(
        place,
        "Only your own account can log in over SSH then, not even root. The next commands need your password. \
         macOS may show a message that a job was added which runs in the background: that is the way back.",
    )?;
    let thing = Thing::at(NAME, &conf_path(place));
    Ok(Plan::Changes(vec![(
        thing,
        Value::without_secret(rules.text()),
    )]))
}

/// The end of the step without a change. Only a yes lets the setup go on with the other steps.
fn leave(place: &mut Place, what: &str, lines: &[String], how: &str) -> Result<Plan> {
    tell(place, what)?;
    for line in lines {
        place.say(&format!("  {}", printable(line)))?;
    }
    if !how.is_empty() {
        tell(place, how)?;
    }
    tell(place, "SSH stays as it is. Nothing was changed.")?;
    if place.ask_yes("Leave SSH like this and go on with the other steps?")? {
        return Ok(Plan::Skip("You left SSH as it is.".into()));
    }
    Ok(Plan::Stop(
        "The setup stops here, so that you can look at SSH first.".into(),
    ))
}

/// `false` if the person wants to leave it off. The setup never turns it on itself.
fn remote_login_is_on(place: &mut Place) -> Result<bool> {
    let ssh: SocketAddr = (Ipv4Addr::LOCALHOST, 22).into();
    let limit = Duration::from_secs(5);
    if place.answers(ssh, limit) {
        return Ok(true);
    }
    tell(
        place,
        "Remote Login is off. The setup does not turn it on, but it opens the page of System Settings where you \
         can. Allow it only for your own account there. Until this step is done, it also accepts passwords.",
    )?;
    let mut open = Command::new(&place.programs.open);
    open.arg(SHARING);
    let opened = place.run(open, LIMIT);
    if !opened.is_ok_and(|out| out.status.success()) {
        tell(
            place,
            "The page did not open. It is System Settings > General > Sharing.",
        )?;
    }
    loop {
        let answer =
            place.ask_line("Press Enter when Remote Login is on, or type s to skip SSH:")?;
        match answer.as_deref() {
            Some("") if place.answers(ssh, limit) => return Ok(true),
            Some("") => tell(place, "Nothing answers on port 22 yet.")?,
            _ => return Ok(false),
        }
    }
}

/// Why the step has to end, if it has to.
fn ask_about_keys(place: &mut Place, user: &str, uid: u32) -> Result<Option<String>> {
    let sshd = Sshd::real(place)?;
    let keys = match keys::of(place, &sshd, user, uid)? {
        Ok(keys) => keys,
        Err(why) => return Ok(Some(why)),
    };
    if keys.is_empty() {
        return Ok(Some(
            "No key can log in to your account yet, and without one this change would lock you out. Make a key on \
             the other device with ssh-keygen and bring it here with ssh-copy-id. Then run the setup again."
                .into(),
        ));
    }
    tell(
        place,
        "These keys can log in to your account. The setup asks about each one and removes none.",
    )?;
    for key in keys {
        place.say(&format!("\n{}", key.shown()))?;
        if !place.ask_yes("Do you know this key, and may it log in?")? {
            return Ok(Some(format!(
                "This key can still log in: {} in line {} of {}. The setup does not remove it. If it should not, \
                 delete that line and run the setup again. If you are not sure, find out first whose it is.",
                key.fingerprint,
                key.line,
                key.file.display()
            )));
        }
    }
    Ok(None)
}

/// From where logins are allowed. `None` if the person chose nothing.
fn ask_ranges(place: &mut Place) -> Result<Option<Vec<Range>>> {
    let networks = place.networks()?;
    let mut chosen = Vec::new();
    let tunnel = tunnel(place)?;
    for addr in &tunnel {
        let IpAddr::V4(addr) = *addr else { continue };
        // A tunnel often has only its own address and not the network around it.
        let usual = Range::around(addr, 24).context("the tunnel has no private address")?;
        tell(
            place,
            &format!(
                "This Mac has {addr} in your WireGuard. The other devices there have to be allowed too, usually \
                 {usual}. The administrator of the VPN knows the exact range."
            ),
        )?;
        let range = loop {
            let line =
                place.ask_line(&format!("Range of your WireGuard, or Enter for {usual}:"))?;
            let Some(line) = line else { return Ok(None) };
            if line.is_empty() {
                break usual;
            }
            match Range::parse(&line) {
                Some(range) if range.holds(addr) => break range,
                Some(range) => tell(place, &format!("{range} does not hold {addr}."))?,
                None => tell(
                    place,
                    "This is not a private range of IPv4, such as 10.77.0.0/24.",
                )?,
            }
        };
        chosen.push(range);
    }

    let mut local: Vec<(String, Range)> = Vec::new();
    for (here, length) in &networks {
        let IpAddr::V4(addr) = here.addr else {
            continue;
        };
        let known = tunnel.contains(&here.addr) || here.interface.starts_with("utun");
        let range = Range::around(addr, *length);
        if let Some(range) = range.filter(|range| !known && !local.iter().any(|(_, r)| r == range))
        {
            local.push((
                format!("{range}, where this Mac has {addr} ({})", here.interface),
                range,
            ));
        }
    }
    if !local.is_empty() {
        let options: Vec<_> = local.iter().map(|(shown, _)| shown.clone()).collect();
        let question = "From which local networks may somebody log in with your key? In a network of a hotel or an \
                        office, the same addresses belong to strangers.";
        let numbers = place.choose_several(question, &options)?;
        chosen.extend(numbers.into_iter().map(|at| local[at].1));
    }
    loop {
        let question =
            "Other private addresses or ranges, with spaces between them, or Enter for none:";
        let line = place.ask_line(question)?.unwrap_or_default();
        let more: Option<Vec<_>> = line.split_whitespace().map(Range::parse).collect();
        match more {
            Some(more) => {
                chosen.extend(more);
                break;
            }
            None => tell(
                place,
                "One of them is not a private IPv4 address or range. None was taken.",
            )?,
        }
    }
    Ok((!chosen.is_empty()).then_some(chosen))
}

/// Whether sshd takes the whole of its settings with this text in our file, and understands it as it is meant.
/// This is tried with a copy.
fn rehearse(place: &mut Place, text: &str) -> Result<Rules> {
    let copy = Sshd::rehearsal(place, text)?;
    copy.test(place).context("nothing was changed")?;
    let rules = Rules::parse(text)
        .context("the setup would not write this SSH file. Nothing was changed")?;
    copy.obeys(place, &rules).context("nothing was changed")?;
    Ok(rules)
}

/// The change with everything around it. Returns only after somebody has confirmed it.
fn make(place: &mut Place, change: &Change) -> Result<()> {
    let text = change
        .after
        .as_text()
        .context("the SSH file has to be a text")?;
    let rules = rehearse(place, text)?;
    // Once more before the first command as an administrator: `plan` asked before all the questions.
    ensure!(
        way_back::has_clock(place)?,
        "this Mac does not tell the time that the way back needs, so nothing was changed"
    );
    // The command of the change can still wait for a password if only the setup itself was ended.
    way_back::disarm(place)?;
    // One of an earlier run that ended before the change. With a change that waits, `plan` doesn't come here.
    if way_back::is_there(place)? {
        let now = conf(place)?.map(String::into_bytes);
        ensure!(
            now == way_back::old(place)?,
            "a change to SSH waits for its confirmation"
        );
    }
    // Also single files that are left of one. An old copy among them must not come back.
    way_back::take_out(place)?;

    let had = match conf_path(place).symlink_metadata() {
        Ok(meta) => Some(Rights::of(&meta)),
        Err(_) if change.before.is_nothing() => None,
        Err(e) => return Err(e).context("cannot look at the SSH file"),
    };
    let old = change.before.as_text();
    ensure!(
        had.is_some() == old.is_some(),
        "somebody has just changed the SSH file"
    );
    let swap = Swap {
        had,
        old: old.map(str::as_bytes),
        new: text.as_bytes(),
    };
    let ready = way_back::set_up(place, swap)
        .and_then(|()| look_again(place, change, &rules))
        .and_then(|()| way_back::check(place, swap));
    if let Err(e) = ready {
        return Err(not_made(place, &change.before, e));
    }

    let changed = way_back::change(place, swap);
    place.point("after the change of SSH");
    if let Err(e) = changed {
        return Err(not_made(place, &change.before, e));
    }
    // First: if the time is up already, sshd has the old settings again, and that would be a strange reason.
    let real = way_back::check_after_the_change(place, swap).and_then(|()| {
        let sshd = Sshd::real(place)?;
        sshd.test(place)?;
        sshd.obeys(place, &rules)?;
        way_back::since(place)?.context("the time of the way back is missing")
    });
    let since = match real {
        Ok(since) => since,
        Err(e) => return Err(take_back(place, &change.before, e)),
    };
    tell_how_to_confirm(place, &rules)?;
    if wait(place, &rules, &change.before, &since)? {
        return tell(place, "The login from the other device was confirmed.");
    }
    bail!("nobody confirmed the change in time, so the old SSH settings are back")
}

/// The end of an attempt that did not get as far as the change. Returns why, and what is there now.
///
/// All the same the change can be there: a command that an ended setup left behind can have made it.
fn not_made(place: &mut Place, before: &Value, why: anyhow::Error) -> anyhow::Error {
    if let Err(e) = way_back::disarm(place) {
        // Nothing is said about what is there: it can still change until the way back has done its work.
        return why.context(format!(
            "the way back stays for now ({e:#}). It leaves the old SSH settings and removes itself"
        ));
    }
    if !conf(place).is_ok_and(|now| now.as_deref() == before.as_text()) {
        return take_back(place, before, why);
    }
    let taken_out = tell(place, "SSH was not changed.").and_then(|()| {
        if way_back::is_there(place)? {
            tell(place, "The way back is taken out again:")?;
        }
        way_back::take_out(place)
    });
    // If this fails, it does no harm: it brings back what is there, and then removes itself.
    match taken_out {
        Ok(()) => why,
        Err(left) => why.context(format!(
            "the way back stays for now ({left:#}). It removes itself"
        )),
    }
}

/// The end of an attempt after the change. Returns why, and what is there now.
fn take_back(place: &mut Place, before: &Value, why: anyhow::Error) -> anyhow::Error {
    let restored = tell(
        place,
        "The change can't stay as it is, so the old settings come back now:",
    )
    .and_then(|()| restore(place, before));
    if let Err(e) = restored {
        return why.context(not_restored(place, &e));
    }
    match way_back::take_out(place) {
        Ok(()) => why.context("the old SSH settings are back"),
        Err(left) => why.context(format!(
            "the old SSH settings are back. The way back stays for now ({left:#}). It removes itself"
        )),
    }
}

/// The way back may be what is missing, so this promises nothing.
fn not_restored(place: &Place, why: &anyhow::Error) -> String {
    format!(
        "the old SSH settings could not be brought back ({why:#}). If the way back still waits, it does that in at \
         most {MINUTES} minutes. If not, run: jack-pilot setup --undo{}",
        state_option(&place.folders)
    )
}

/// Right before the change: `sudo` may have waited long for the password, and somebody else could have changed
/// the settings meanwhile. The person was told that there is nothing from others, and what our file has.
///
/// If `sudo` asks once more for the change itself, that time stays open for changes of others.
fn look_again(place: &mut Place, change: &Change, rules: &Rules) -> Result<()> {
    let custom = sshd::custom_rules(place, rules.user())?;
    ensure!(
        custom.is_empty(),
        "somebody has just changed the SSH settings: {}",
        custom.join("; ")
    );
    let now = conf(place)?;
    ensure!(
        now.as_deref() == change.before.as_text(),
        "somebody has just changed the SSH file"
    );
    Ok(())
}

/// Brings the file back that was there before, or none. A change whose command is left of an ended setup can't come
/// after this.
fn restore(place: &mut Place, before: &Value) -> Result<()> {
    way_back::disarm(place)?;
    let path = conf_path(place);
    if let Some(text) = before.as_text() {
        // The way back may have done it already. Then this needs no password.
        if conf(place).is_ok_and(|now| now.as_deref() == Some(text)) {
            return Ok(());
        }
        // It can only be one that the setup itself wrote, with these rights.
        return put(place, text.as_bytes(), &path, Rights::ROOT);
    }
    ensure!(
        before.is_nothing(),
        "the record does not say what was there before"
    );
    if files::exists(&path)? {
        let rm = place.programs.rm.clone();
        place.sudo(&rm, &[PathBuf::from("-f"), path.clone()])?;
    }
    ensure!(!files::exists(&path)?, "{} is still there", path.display());
    Ok(())
}

fn tell_how_to_confirm(place: &mut Place, rules: &Rules) -> Result<()> {
    tell(
        place,
        &format!(
            "\nThe new settings are active, but only for now. Without your confirmation the old ones come back in \
             less than {MINUTES} minutes.\n\
             1. Open a new SSH session from another device, from {}. An older session does not count. Use the \
             address and not a name, because a name can lead to an IPv6 address, which is refused:",
            rules.places()
        ),
    )?;
    let mut addrs: Vec<_> = place
        .networks()?
        .into_iter()
        .map(|(here, _)| here.addr)
        .collect();
    // First those that are in the ranges themselves.
    addrs.retain(|addr| matches!(addr, IpAddr::V4(a) if Range::around(*a, 32).is_some()));
    addrs.sort_by_key(|addr| !rules.hold(*addr));
    for addr in addrs {
        place.say(&format!("     ssh {}@{addr}", rules.user()))?;
    }
    tell(place, "2. Run this in that session:")?;
    let program = shown_path(&place.own_program()?);
    let options = state_option(&place.folders);
    place.say(&format!("     {program} setup --confirm-ssh{options}"))?;
    tell(
        place,
        "If the login does not work, do nothing. You can close this window, and what happens stays the same.\n\
         Waiting for the confirmation...",
    )
}

/// Whether the change was confirmed. If not, the old state is back when this returns.
///
/// `since` is when the time of the way back began, as its file says it.
fn wait(place: &mut Place, rules: &Rules, before: &Value, since: &[u8]) -> Result<bool> {
    let mut why = "The way back did not come in time, so the setup does it now:";
    for _ in 0..LOOKS {
        // Only after the way back is gone does the file say how it ended.
        if !way_back::is_installed(place)? {
            if conf(place)?.as_deref() != Some(&rules.text()) {
                return Ok(false);
            }
            if files::is_confirmed(place, since)? {
                return Ok(true);
            }
            why = "The way back is gone, but nobody confirmed the change. So the old settings come back now:";
            break;
        }
        place.wait(Duration::from_secs(1));
    }
    tell(place, why)?;
    if let Err(e) = restore(place, before) {
        bail!(not_restored(place, &e));
    }
    way_back::take_out(place)?;
    Ok(false)
}

/// For a run after one that ended while it waited.
fn wait_again(place: &mut Place) -> Result<Plan> {
    let Some(rules) = conf(place)?.and_then(|text| Rules::parse(&text)) else {
        return Ok(Plan::Stop(format!(
            "A change to SSH was not confirmed, and the old settings are about to come back. Run the setup again in \
             {MINUTES} minutes."
        )));
    };
    tell(
        place,
        "The change to SSH of the last run still waits for its confirmation.",
    )?;
    // Read first: the confirmation takes the file away.
    let since = way_back::since(place)?;
    tell_how_to_confirm(place, &rules)?;
    let mut why = "The way back did not come in time.";
    for _ in 0..LOOKS {
        if !way_back::is_installed(place)? {
            if conf(place)?.as_deref() != Some(&rules.text()) {
                return Ok(Plan::Stop(
                    "Nobody confirmed the change in time, so the old SSH settings are back. Run the setup again to \
                     try once more."
                        .into(),
                ));
            }
            let confirmed = since.map(|since| files::is_confirmed(place, &since));
            if confirmed.transpose()? == Some(true) {
                let why = "the change of the last run is confirmed now, and it stays.";
                return Ok(Plan::Skip(why.into()));
            }
            why = "The way back is gone, but nobody confirmed the change.";
            break;
        }
        place.wait(Duration::from_secs(1));
    }
    Ok(Plan::Stop(format!(
        "{why} Take the change back yourself: jack-pilot setup --undo{}",
        state_option(&place.folders)
    )))
}
