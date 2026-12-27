//! `jack-pilot setup --confirm-ssh`: the proof that a login from another device still works.

use std::net::IpAddr;
use std::os::unix::fs::MetadataExt;
use std::time::{Duration, SystemTime};

use anyhow::{bail, ensure, Context, Result};

use super::rules::Rules;
use super::{conf, conf_path, files, way_back};
use crate::setup::{tell, Place};

/// More parents than any real process has.
const MAX_ANCESTORS: usize = 1000;

/// Checks that this runs in a new SSH session from another device, and then takes out the way back. If
/// anything can't be told, it changes nothing, and the way back brings the old settings back.
pub fn confirm(place: &mut Place) -> Result<()> {
    let Some(text) = conf(place)? else {
        ensure!(
            !way_back::is_there(place)?,
            "the old SSH settings are just coming back"
        );
        bail!(
            "there is no change to SSH to confirm. If the setup made one, the time was up, and the old settings \
             are back. Run the setup again on the Mac"
        );
    };
    let rules = Rules::parse(&text).context("the SSH file is not from this setup")?;
    if !way_back::is_there(place)? {
        return tell(
            place,
            "The change to SSH is confirmed already. There is nothing to do.",
        );
    }
    // The setup would not find the note there, and would take the change back.
    ensure!(
        files::is_in_use(place)?,
        "the setup that changed SSH has another state folder than {}, so nothing was confirmed. Run the \
         whole command, exactly as the setup at the Mac shows it",
        place.folders.state.display()
    );
    // Then our file is still the one of an earlier run, and a login says nothing about the new one.
    ensure!(
        !way_back::is_before_the_change(place)?,
        "the change to SSH is not made yet, so there is nothing to confirm. The setup at the Mac says when it is"
    );
    check_session(place, &rules).context(
        "this does not confirm the change to SSH, and nothing was changed. Without a confirmation the old \
         settings come back by themselves",
    )?;

    tell(
        place,
        "This is a new SSH session from another device, so the way in works. Now the way back is taken out, and \
         the change stays.",
    )?;
    let since = way_back::since(place)?.context("the time of the way back is missing")?;
    // First the note: the setup may be looking, and a way back that is gone without one counts as an accident.
    files::note_confirmed(place, &since)?;
    way_back::take_out(place)?;
    // The time can have ended while `sudo` waited for the password.
    ensure!(
        conf(place)?.as_ref() == Some(&text),
        "it was too late: the old SSH settings are back, and nothing is confirmed. Run the setup again on the Mac"
    );
    tell(place, "Confirmed. The new SSH settings stay.")
}

/// Whether this process runs in an SSH session that began after the change and comes from another device.
///
/// Such a session was opened with a key: since the change, sshd takes neither passwords nor
/// keyboard-interactive logins, and the other ways are off, which the setup has checked. sshd reads its
/// settings anew for each connection, so what counts is when the connection began, and not when somebody
/// logged in through it.
///
/// What it doesn't prove: which key it was. And the address of the other end is from a variable that the
/// person can set. That only deceives themselves, and the check is there against a mistake: a login from this
/// Mac to itself says nothing about the way in from outside. The process and its start are from the system.
fn check_session(place: &mut Place, rules: &Rules) -> Result<()> {
    let (user, _) = place.account()?;
    ensure!(
        user == rules.user(),
        "the change is for the account {}",
        rules.user()
    );

    let changed = conf_path(place).metadata()?;
    let nanos = u32::try_from(changed.ctime_nsec())?;
    let changed = Duration::new(u64::try_from(changed.ctime())?, nanos);
    let changed = SystemTime::UNIX_EPOCH + changed;
    let began = connection_began(place)?.context(
        "this does not run in an SSH session. Log in from another device with ssh, and run the command there",
    )?;
    ensure!(
        began > changed,
        "this SSH session is older than the change, so it does not show that a new one works. Open a new one"
    );
    // Then the clock was set back, and the comparison above means nothing.
    ensure!(
        began <= place.now(),
        "the clock of this Mac was changed. Open a new SSH session"
    );

    let from = place
        .ssh_connection()?
        .context("sshd does not say where this session comes from")?;
    let from = from.to_str().and_then(other_end);
    let from = from.context("sshd says in an unknown form where this session comes from")?;
    let own = place.addresses()?;
    ensure!(
        !from.is_loopback() && own.iter().all(|own| own.addr.to_canonical() != from),
        "this SSH session comes from this Mac itself. Log in from another device"
    );
    ensure!(
        rules.hold(from),
        "this SSH session comes from {from}, which the new settings do not allow, so they do not work as they \
         should"
    );
    Ok(())
}

/// When the SSH connection began that this process belongs to, or `None` if it belongs to none.
///
/// A connection has several processes, one below the other: the first one starts with the connection, and the
/// others only after the login. So the topmost one counts. If somebody runs a sshd of their own, that is one
/// that is older than all of its connections, so this refuses all of them.
fn connection_began(place: &mut Place) -> Result<Option<SystemTime>> {
    let sshd = [
        place.programs.sshd.clone(),
        place.programs.sshd_session.clone(),
    ];
    let mut began = None;
    let mut pid = place.parent()?;
    for _ in 0..MAX_ANCESTORS {
        if pid <= 1 {
            return Ok(began);
        }
        let process = place.process(pid);
        let (parent, program, started) =
            process.context("the processes above this one are not known")?;
        if sshd.contains(&program) {
            // Never the later one, whatever the clock did.
            began = Some(began.map_or(started, |b: SystemTime| b.min(started)));
        }
        pid = parent;
    }
    bail!("the list of parent processes has no end")
}

/// From `SSH_CONNECTION`: the address and port of the other end, and then of this one.
fn other_end(text: &str) -> Option<IpAddr> {
    let parts: Vec<_> = text.split(' ').collect();
    let [from, from_port, to, to_port] = parts[..] else {
        return None;
    };
    for port in [from_port, to_port] {
        port.parse::<u16>().ok().filter(|port| *port > 0)?;
    }
    to.parse::<IpAddr>().ok()?;
    Some(from.parse::<IpAddr>().ok()?.to_canonical())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn setup_ssh_the_other_end_is_only_read_in_its_exact_form() {
        let good = other_end("10.77.0.3 50000 10.77.0.10 22");
        assert_eq!(good, Some("10.77.0.3".parse().unwrap()));
        let mapped = other_end("::ffff:127.0.0.1 50000 ::1 22").unwrap();
        assert!(mapped.is_loopback());
        for bad in [
            "",
            "10.77.0.3",
            "10.77.0.3 50000 10.77.0.10",
            "10.77.0.3 50000 10.77.0.10 22 1",
            "10.77.0.3  50000 10.77.0.10 22",
            "10.77.0.3 0 10.77.0.10 22",
            "10.77.0.3 99999 10.77.0.10 22",
            "phone 50000 10.77.0.10 22",
            "fe80::1%en0 50000 fe80::2 22",
        ] {
            assert_eq!(other_end(bad), None, "{bad:?}");
        }
    }
}
