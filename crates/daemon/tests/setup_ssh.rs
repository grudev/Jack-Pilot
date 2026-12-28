//! The SSH step of `jack-pilot setup` on a pretend Mac, see `common/ssh.rs`. Nothing here needs an administrator,
//! opens an SSH connection or touches the settings of this Mac.

mod common;

use std::io::Write;
use std::os::unix::fs::{MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::time::{Duration, SystemTime};

use common::ssh::{key, usual, with_answer, Ended, Mac, APPLES, EARLIER, FILE, JOB, NEW, PHONE};
use jack_pilot::setup::{confirm_ssh, Change, Place, Ssh, Step, Thing, Value};

const SCRIPT: &str = include_str!("../src/setup/ssh/way-back.sh");
/// How the event of the change itself begins.
const CHANGE: &str = "root /bin/mv|";

fn refusal(ended: Ended) -> String {
    match ended {
        Ended::Refused(why) => why,
        other => panic!("{other:?}"),
    }
}

/// A Mac on which the wizard ran to its end and somebody confirmed.
fn set_up(mac: Mac) -> Mac {
    mac.confirms_soon();
    assert_eq!(mac.run(), Ended::Well, "{}", mac.said());
    assert_eq!(mac.conf().as_deref(), Some(NEW));
    mac
}

/// Calls this for 1, 2, 3 and so on until it says that there is no such point any more, in four threads. Returns
/// how many points there are, and how many of them it counted.
fn at_each_point(check: impl Fn(usize) -> Option<bool> + Sync) -> (usize, usize) {
    const THREADS: usize = 4;
    let part = |first: usize| {
        let results = (first..).step_by(THREADS).map(&check);
        let results: Vec<_> = results.take_while(Option::is_some).flatten().collect();
        (
            results.len(),
            results.iter().filter(|counted| **counted).count(),
        )
    };
    let part = &part;
    let parts = std::thread::scope(|scope| {
        let threads = (1..=THREADS).map(|first| scope.spawn(move || part(first)));
        let threads: Vec<_> = threads.collect();
        let ends = threads.into_iter().map(|t| t.join());
        ends.collect::<Result<Vec<_>, _>>()
            .unwrap_or_else(|end| std::panic::resume_unwind(end))
    });
    parts
        .into_iter()
        .fold((0, 0), |all, part| (all.0 + part.0, all.1 + part.1))
}

/// What was put there before launchd got the job does nothing, and the next run takes it away.
fn without_leftovers(mac: &Mac) -> common::ssh::Listing {
    let mut listing = mac.listing();
    let (own, plist) = (
        Path::new("ssh_own"),
        Path::new("daemons").join(format!("{JOB}.plist")),
    );
    listing.retain(|path, _| !path.starts_with(own) && *path != plist);
    listing
}

/// Stops a run at each of its points. Whatever is there then, the old state comes back, by itself after the
/// time and also after a restart, unless the confirmation had already ended the way back.
fn stop_everywhere(new: fn() -> Mac) {
    let before = new().listing();
    let (points, waited) = at_each_point(|at| {
        let mac = new();
        mac.confirms_soon();
        if mac.run_until(Some(at)) == Ended::Well {
            return None;
        }
        let ended = mac.root_commands().iter().any(|c| c.contains("|bootout|"));
        let confirmed = ended && !mac.world.borrow().loaded;
        let changed = mac.conf().as_deref() == Some(NEW);
        let waits = changed && !confirmed;
        if waits {
            assert!(
                mac.world.borrow().loaded,
                "{at}: the change is there without a way back"
            );
        }
        // Both ways for each point would take twice as long, and the neighbours are alike.
        if at % 2 == 0 {
            mac.restart();
        } else {
            mac.sleep(300);
        }
        if confirmed {
            return Some(waits);
        }
        assert_eq!(without_leftovers(&mac), before, "after a stop at {at}");

        mac.confirms_soon();
        assert_eq!(
            mac.run(),
            Ended::Well,
            "after a stop at {at}: {}",
            mac.said()
        );
        assert_eq!(mac.conf().as_deref(), Some(NEW), "after a stop at {at}");
        assert!(
            !mac.path("ssh_own").exists()
                && !mac.path("daemons").join(format!("{JOB}.plist")).exists()
        );
        Some(waits)
    });
    println!("{points} points, {waited} of them with the change and a way back");
    assert!(waited > 5, "{waited}");
}

/// The position of the only root command with this in it.
fn at(commands: &[String], part: &str) -> usize {
    let found: Vec<_> = (0..commands.len())
        .filter(|i| commands[*i].contains(part))
        .collect();
    assert_eq!(found.len(), 1, "{part} in {commands:#?}");
    found[0]
}

#[test]
fn setup_ssh_the_way_back_is_in_place_before_the_change() {
    let mac = set_up(Mac::with_earlier_file());
    let commands = mac.root_commands();
    let change = at(&commands, "/bin/mv|");
    // Nothing else writes our file.
    let writes = commands
        .iter()
        .filter(|c| c.ends_with(&format!("sshd_config.d/{FILE}")));
    assert_eq!(writes.count(), 1, "{commands:#?}");
    let start = at(&commands, "|bootstrap|system|");
    for part in [
        "050-jack-pilot.conf|ROOT/ssh_own/ssh-way-back.old",
        "setup-ssh/ssh-way-back.sh",
        "setup-ssh/ssh-way-back.since",
        ".plist|ROOT/daemons",
    ] {
        assert!(at(&commands, part) < start, "{part}");
    }
    // Before it runs, there is nothing that a command could move to sshd.
    let staged = at(&commands, "setup-ssh/ssh-way-back.next");
    assert!(
        start < staged && staged < change && change < at(&commands, "|bootout|"),
        "{commands:#?}"
    );
    // And it has run once before the change.
    let events = mac.events();
    let place = |what: &str| events.iter().position(|e| e.contains(what)).unwrap();
    assert!(place("bootstrap") < place("point after the change of SSH"));
    assert!(place("the way back is on the disk") < place("bootstrap"));

    stop_everywhere(Mac::new);
}

#[test]
fn setup_ssh_a_stop_anywhere_with_an_earlier_file_leaves_a_way_back() {
    stop_everywhere(Mac::with_earlier_file);
}

#[test]
fn setup_ssh_without_a_way_back_that_runs_nothing_changes() {
    // launchd takes the job and never runs it.
    let mac = Mac::new();
    let before = mac.listing();
    mac.world.borrow_mut().launchd_hangs = true;
    let why = refusal(mac.run());
    assert!(why.contains("macOS does not run the way back"), "{why}");
    assert_eq!(mac.listing(), before);
    assert!(!mac.root_commands().iter().any(|c| c.ends_with(FILE)));

    // Somebody changes one of its files on the way.
    for name in [
        "ssh-way-back.sh",
        "ssh-way-back.since",
        "ssh-way-back.next",
        "dev.jackpilot.ssh-way-back.plist",
    ] {
        let mac = Mac::new();
        mac.when(move |mac, event| {
            let staged = mac.path("state/setup-ssh").join(name);
            if event.starts_with("root /usr/bin/install")
                && event.contains(&format!("setup-ssh/{name}|"))
            {
                std::fs::write(staged, "something else\n").unwrap();
            }
        });
        let why = refusal(mac.run());
        assert!(why.contains("is not what the setup wrote"), "{name}: {why}");
        assert_eq!(mac.listing(), before, "{name}");
    }

    // The password took so long that too little of the time is left.
    let mac = Mac::new();
    mac.when(|mac, event| {
        if event.contains("|bootstrap|") {
            mac.world.borrow_mut().clock += 100;
        }
    });
    let why = refusal(mac.run());
    assert!(why.contains("this took too long"), "{why}");
    assert_eq!(mac.listing(), before);
}

#[test]
fn setup_ssh_a_file_that_is_left_of_an_old_way_back_does_not_come_back() {
    let mac = Mac::new();
    std::fs::create_dir(mac.path("ssh_own")).unwrap();
    mac.write(
        "ssh_own/ssh-way-back.old",
        "PasswordAuthentication yes\n",
        0o644,
    );
    let mac = set_up(mac);
    let first = "/bin/rm|-d|-f|ROOT/ssh_own/ssh-way-back.old|ROOT/ssh_own";
    assert_eq!(mac.root_commands()[0], first);
    assert!(!mac.path("ssh_own").exists());
}

/// What the script alone goes by in a test.
#[derive(Clone, Copy)]
enum Clock {
    Real,
    /// It stands still at [`PRETEND`].
    Pretend,
}

/// More than a test goes back. The 8 and the 9 are there for the line with a zero in front: the shell would take that
/// for an octal number, and with other digits it could be one.
const PRETEND: u64 = 6890;

impl Clock {
    /// The real one, if this Mac has it and has run for so many seconds.
    fn reaching(seconds: u64) -> Self {
        match real_clock() {
            Ok(now) if now >= seconds => Self::Real,
            _ => Self::Pretend,
        }
    }

    fn now(self) -> u64 {
        match self {
            Self::Real => real_clock().unwrap(),
            Self::Pretend => PRETEND,
        }
    }

    /// As the setup writes it.
    fn ago(self, seconds: u64) -> String {
        format!("{} {}\n", boot(), self.now() - seconds)
    }
}

/// The answer of the real `sysctl`. If it can't be started or is killed, that is no answer, and the test fails.
fn sysctl(name: &str) -> Output {
    let mut command = Command::new("/usr/sbin/sysctl");
    let out = command.args(["-n", name]).output().unwrap();
    assert!(out.status.code().is_some(), "{name}: {out:?}");
    out
}

fn boot() -> String {
    let out = sysctl("kern.bootsessionuuid");
    let boot = String::from_utf8_lossy(&out.stdout).trim().to_string();
    assert!(out.status.success() && !boot.is_empty(), "{out:?}");
    boot
}

/// The seconds of the clock that the script reads, or the answer if that is no whole number: a virtual Mac can be
/// without this clock.
fn real_clock() -> Result<u64, Output> {
    let out = sysctl("kern.monotonicclock");
    let said = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if said.is_empty() || !said.bytes().all(|b| b.is_ascii_digit()) {
        return Err(out);
    }
    assert!(out.status.success(), "{out:?}");
    Ok(said.parse().unwrap_or_else(|e| panic!("{e}: {out:?}")))
}

/// Says what a test leaves out on this Mac, if it does, also when it passes: the harness hides what `eprintln!`
/// prints then. `most` is how many seconds the test goes back.
fn tell_what_is_left_out(test: &str, most: u64, without_clock: &str) {
    let line = match real_clock() {
        Ok(now) if now >= most => return,
        Ok(now) => format!(
            "the real clock for each time before the start of this Mac (a pretend one took its place). \
             sysctl gave {now}"
        ),
        Err(out) => format!("{without_clock}. sysctl gave {out:?}"),
    };
    // In one piece, and on a line of its own.
    let line = format!("\nLEFT OUT in {test}: {line}\n");
    std::io::stderr().write_all(line.as_bytes()).unwrap();
}

/// The real script in a folder of its own, with the real clock of this Mac where that is possible.
struct Alone {
    dir: tempfile::TempDir,
    clock: Clock,
}

impl Alone {
    fn new(old: Option<(&[u8], u32)>, seconds_ago: u64) -> Self {
        let clock = Clock::reaching(seconds_ago);
        let alone = Self {
            dir: tempfile::tempdir().unwrap(),
            clock,
        };
        for folder in ["own folder", "sshd_config.d", "daemons"] {
            std::fs::create_dir(alone.path(folder)).unwrap();
        }
        std::fs::write(alone.path("own folder/ssh-way-back.sh"), SCRIPT).unwrap();
        std::fs::write(alone.path("own folder/ssh-way-back.next"), "next").unwrap();
        std::fs::write(alone.path("daemons/job.plist"), "plist").unwrap();
        std::fs::write(alone.path("sshd_config.d").join(FILE), NEW).unwrap();
        std::fs::write(alone.path("sshd_config.d").join(APPLES), "UsePAM yes\n").unwrap();
        if let Some((bytes, mode)) = old {
            let path = alone.path("own folder/ssh-way-back.old");
            std::fs::write(&path, bytes).unwrap();
            std::fs::set_permissions(&path, PermissionsExt::from_mode(mode)).unwrap();
            let then = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
            std::fs::File::options()
                .read(true)
                .open(&path)
                .unwrap()
                .set_modified(then)
                .unwrap();
        }
        alone.since(&clock.ago(seconds_ago));
        alone
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.path().join(name)
    }

    fn since(&self, text: &str) {
        std::fs::write(self.path("own folder/ssh-way-back.since"), text).unwrap();
    }

    /// Whether it ended well, and what it told launchctl last, which is `echo` here.
    fn run(&self) -> (bool, String) {
        let own = self.path("own folder");
        let mut script = own.join("ssh-way-back.sh");
        if let Clock::Pretend = self.clock {
            let text = std::fs::read_to_string(&script).unwrap();
            let text = with_answer(&text, "kern.monotonicclock", 0, &format!("{PRETEND}\n"));
            script = self.path("way-back-with-the-pretend-clock");
            std::fs::write(&script, text).unwrap();
        }
        let mut command = Command::new("/bin/sh");
        command.arg(script).arg(&own);
        command
            .arg(self.path("sshd_config.d").join(FILE))
            .arg(self.path("daemons/job.plist"));
        let out = command.arg("/bin/echo").env_clear().output().unwrap();
        (out.status.success(), String::from_utf8(out.stdout).unwrap())
    }

    fn conf(&self) -> Option<Vec<u8>> {
        std::fs::read(self.path("sshd_config.d").join(FILE)).ok()
    }

    fn names(&self, folder: &str) -> Vec<String> {
        let entries = std::fs::read_dir(self.path(folder)).unwrap();
        let mut names: Vec<_> = entries
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }
}

#[test]
fn setup_ssh_the_way_back_restores_exactly_and_removes_itself() {
    tell_what_is_left_out(
        "setup_ssh_the_way_back_restores_exactly_and_removes_itself",
        300,
        "that the script reads the real clock (it got a pretend one)",
    );
    let odd: &[u8] = b"# older \xff\nPasswordAuthentication no";
    for old in [None, Some((odd, 0o640)), Some((b"".as_slice(), 0o444))] {
        let mac = Alone::new(old, 100);
        // There is time left, however often it runs.
        for _ in 0..2 {
            assert_eq!(mac.run(), (true, String::new()));
            assert_eq!(mac.conf().as_deref(), Some(NEW.as_bytes()));
            assert_eq!(mac.names("daemons"), ["job.plist"]);
            assert!(mac.path("own folder/ssh-way-back.next").exists());
        }
        let since = std::fs::read(mac.path("own folder/ssh-way-back.since")).unwrap();
        assert_eq!(
            std::fs::read(mac.path("own folder/ssh-way-back.ran")).unwrap(),
            since
        );

        // Its files can't be removed at first, as if it was stopped in the middle. Then it runs again.
        mac.since("too late\n");
        let daemons = mac.path("daemons");
        std::fs::set_permissions(&daemons, PermissionsExt::from_mode(0o555)).unwrap();
        assert_eq!(mac.run(), (false, String::new()));
        assert_eq!(mac.conf().as_deref(), old.map(|(bytes, _)| bytes));
        assert!(!mac.path("own folder/ssh-way-back.next").exists());
        std::fs::set_permissions(&daemons, PermissionsExt::from_mode(0o755)).unwrap();
        // The script is gone or not, as `rm` got on. launchd would only find it if it is still there.
        std::fs::write(mac.path("own folder/ssh-way-back.sh"), SCRIPT).unwrap();
        assert_eq!(mac.run(), (true, format!("bootout system/{JOB}\n")));

        assert_eq!(mac.conf().as_deref(), old.map(|(bytes, _)| bytes));
        let expected: &[&str] = if old.is_some() {
            &[FILE, APPLES]
        } else {
            &[APPLES]
        };
        assert_eq!(mac.names("sshd_config.d"), expected);
        if let Some((_, mode)) = old {
            let meta = mac.path("sshd_config.d").join(FILE).metadata().unwrap();
            assert_eq!(meta.permissions().mode() & 0o7777, mode);
            assert_eq!(meta.mtime(), 1_700_000_000);
        }
        assert!(!mac.path("own folder").exists() && mac.names("daemons").is_empty());
    }

    // If the old state can't come back now, the way back stays and tries again.
    let mac = Alone::new(None, 300);
    let folder = mac.path("sshd_config.d");
    std::fs::set_permissions(&folder, PermissionsExt::from_mode(0o555)).unwrap();
    assert_eq!(mac.run(), (false, String::new()));
    assert_eq!(mac.names("daemons"), ["job.plist"]);
    std::fs::set_permissions(&folder, PermissionsExt::from_mode(0o755)).unwrap();
    assert_eq!(mac.run(), (true, format!("bootout system/{JOB}\n")));
    assert_eq!(mac.conf(), None);

    // While the change could still come, it does not say that all is done.
    let mac = Alone::new(None, 300);
    let own = mac.path("own folder");
    std::fs::set_permissions(&own, PermissionsExt::from_mode(0o555)).unwrap();
    assert_eq!(mac.run(), (false, String::new()));
    assert_eq!(mac.names("daemons"), ["job.plist"]);
    std::fs::set_permissions(&own, PermissionsExt::from_mode(0o755)).unwrap();
    assert_eq!(mac.run(), (true, format!("bootout system/{JOB}\n")));
}

#[test]
fn setup_ssh_the_way_back_works_without_the_program() {
    for (mac, old) in [
        (Mac::new(), None),
        (Mac::with_earlier_file(), Some(EARLIER)),
    ] {
        let before = mac.listing();
        // The window is closed right after the change.
        mac.when(|_, event| {
            if event == "point after the change of SSH" {
                std::panic::resume_unwind(Box::new(common::ssh::Stopped));
            }
        });
        assert_eq!(mac.run(), Ended::Stopped);
        assert_eq!(mac.conf().as_deref(), Some(NEW));
        let state = mac.path("state");
        let job = mac.job();
        assert!(job
            .iter()
            .all(|word| !Path::new(word).starts_with(&state) && !word.ends_with("jack-pilot")));
        assert!(!SCRIPT.contains("setup-ssh/"));
        std::fs::remove_dir_all(&state).unwrap();
        mac.later(200);
        assert_eq!(mac.conf().as_deref(), Some(NEW));
        mac.later(100);
        assert_eq!(mac.conf().as_deref(), old);
        assert_eq!(mac.listing(), before);
        assert!(!mac.world.borrow().loaded);
    }
}

#[test]
fn setup_ssh_the_time_holds_after_a_restart_and_a_changed_clock() {
    // The script asks no clock that somebody can set, and the one that it asks goes on during sleep.
    for clock in ["date", "boottime", "$SECONDS"] {
        assert!(!SCRIPT.contains(clock), "{clock}");
    }
    tell_what_is_left_out(
        "setup_ssh_the_time_holds_after_a_restart_and_a_changed_clock",
        5000,
        "that the real clock agrees with CLOCK_MONOTONIC_RAW, and that the script reads it (it got a pretend one)",
    );
    if let Ok(clock) = real_clock() {
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // On macOS, this is the clock that also counts sleep.
        // SAFETY: the place is valid during the call.
        assert_eq!(
            unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC_RAW, &mut now) },
            0
        );
        let difference = clock.abs_diff(now.tv_sec as u64);
        assert!(difference <= 5, "{difference}");
    }

    let is_back = |clock: Clock, text: &str| {
        let mac = Alone {
            clock,
            ..Alone::new(None, 0)
        };
        mac.since(text);
        assert!(mac.run().0);
        mac.conf().is_none()
    };
    for (seconds, is_late) in [
        (0, false),
        (100, false),
        (270, false),
        (286, true),
        (5000, true),
    ] {
        let clock = Clock::reaching(seconds);
        assert_eq!(is_back(clock, &clock.ago(seconds)), is_late, "{seconds}");
    }
    let clock = Clock::reaching(10);
    let boot = boot();
    let ago = |seconds: u64| clock.ago(seconds);
    for late in [
        // Of another run of the system.
        ago(10).replace(&boot, "0000AAAA-0000-0000-0000-000000000001"),
        // From the future.
        format!("{boot} {}\n", clock.now() + 1000),
        // Not what the setup writes.
        String::new(),
        format!("{boot}\n"),
        format!("{boot} \n"),
        format!("{boot} x\n"),
        format!("{boot} -5\n"),
        format!("{boot} 0{}\n", clock.now()),
        format!("{boot} 99999999999999999999\n"),
        ago(10).replace('\n', " more\n"),
        ago(10).replace('\n', ""),
    ] {
        assert!(is_back(clock, &late), "{late:?}");
    }
    let mac = Alone::new(None, 0);
    std::fs::remove_file(mac.path("own folder/ssh-way-back.since")).unwrap();
    assert!(mac.run().0);
    assert_eq!(mac.conf(), None);

    // The whole of it: a restart in the middle of the wait.
    let mac = Mac::new();
    let before = mac.listing();
    let mut seconds = 0;
    mac.when(move |mac, event| {
        seconds += usize::from(event == "wait" && mac.conf().is_some());
        if seconds == 30 {
            std::panic::resume_unwind(Box::new(common::ssh::Stopped));
        }
    });
    assert_eq!(mac.run(), Ended::Stopped);
    assert_eq!(mac.conf().as_deref(), Some(NEW));
    mac.restart();
    assert_eq!(mac.listing(), before);
}

#[test]
fn setup_ssh_a_broken_file_is_never_applied() {
    for (text, why) in [
        (
            "PasswordAuthentication maybe\n",
            "sshd refuses the settings",
        ),
        ("NoSuchSetting yes\n", "sshd refuses the settings"),
        // sshd takes these, but the setup never writes them.
        (
            "PasswordAuthentication yes\n",
            "would not write this SSH file",
        ),
        ("", "would not write this SSH file"),
    ] {
        let mac = Mac::new();
        let before = mac.listing();
        let change = Change {
            thing: Thing::at("SSH settings file", &mac.path("sshd_config.d").join(FILE)),
            before: Value::nothing(),
            after: Value::without_secret(text),
        };
        let said = refusal(mac.attempt(|place| Ssh.make(place, &change)));
        assert!(said.contains(why), "{said}");
        assert_eq!(mac.listing(), before);
        assert_eq!(mac.root_commands(), [""; 0]);
        assert!(!mac.path("state/setup-ssh").exists());
    }

    // Somebody changes the settings during the change itself: then it is taken back at once.
    for new in [Mac::new, Mac::with_earlier_file] {
        for (text, why) in [
            ("NoSuchSetting yes\n", "sshd refuses the settings"),
            ("PasswordAuthentication yes\n", "passwordauthentication"),
        ] {
            let mac = new();
            let before = mac.listing();
            mac.when(move |mac, event| {
                if event.starts_with(CHANGE) {
                    mac.write("sshd_config.d/010-other.conf", text, 0o644);
                }
            });
            let clock = mac.world.borrow().clock;
            let said = refusal(mac.run());
            assert!(said.contains("the old SSH settings are back"), "{said}");
            assert!(said.to_lowercase().contains(&why.to_lowercase()), "{said}");
            std::fs::remove_file(mac.path("sshd_config.d/010-other.conf")).unwrap();
            assert_eq!(mac.listing(), before);
            assert_eq!(mac.world.borrow().clock, clock);
        }
    }
}

/// How long `sudo` waits for the password of the change, or what else happens meanwhile.
const LATE: [fn(&Mac); 3] = [
    |mac| mac.later(290),
    |mac| mac.sleep(3600),
    |mac| {
        mac.later(200);
        mac.sleep(90);
    },
];

/// Calls this once, right before the command of the change.
fn at_the_change(mac: &Mac, what: impl Fn(&Mac) + 'static) {
    let mut done = false;
    mac.when(move |mac, event| {
        if !done && event.starts_with(CHANGE) {
            done = true;
            what(mac);
        }
    });
}

#[test]
fn setup_ssh_a_password_after_the_time_makes_no_change() {
    for new in [Mac::new, Mac::with_earlier_file] {
        let before = new().listing();
        for late in LATE {
            let mac = new();
            at_the_change(&mac, late);
            let why = refusal(mac.run());
            assert!(why.contains("the time was up"), "{why}");
            assert!(mac.said().contains("SSH was not changed."));
            assert!(!mac.said().contains("was confirmed"), "{}", mac.said());
            assert_eq!(mac.listing(), before);
            assert!(!mac.world.borrow().loaded);
            assert!(!mac.path("state/setup-ssh").exists());
            // It was the last command: nothing asks for a password after it.
            let commands = mac.root_commands();
            assert!(commands.last().unwrap().starts_with("/bin/mv|"));
            // And the next run is as the first one.
            mac.confirms_soon();
            assert_eq!(mac.run(), Ended::Well, "{}", mac.said());
            assert_eq!(mac.conf().as_deref(), Some(NEW));
        }
    }
}

#[test]
fn setup_ssh_a_stop_after_a_late_password_leaves_the_old_state() {
    for new in [Mac::new, Mac::with_earlier_file] {
        let before = new().listing();
        for late in [LATE[0], LATE[1]] {
            // The points before the change are the same as without the wait, and other tests stop there.
            let mac = new();
            let change = std::rc::Rc::new(std::cell::Cell::new(0));
            let seen = change.clone();
            at_the_change(&mac, move |mac| {
                seen.set(mac.world.borrow().moments);
                late(mac);
            });
            refusal(mac.run());
            let change = change.get();
            assert!(change > 0);
            let (points, _) = at_each_point(|after| {
                let mac = new();
                at_the_change(&mac, late);
                if mac.run_until(Some(change + after)) != Ended::Stopped {
                    return None;
                }
                assert!(mac.events().iter().any(|e| e.starts_with(CHANGE)));
                assert_ne!(mac.conf().as_deref(), Some(NEW), "{after}");
                mac.sleep(300);
                assert_eq!(mac.listing(), before, "after a stop at {after}");
                mac.restart();
                assert_eq!(mac.listing(), before, "after a stop at {after}");
                Some(true)
            });
            assert!(points > 3, "{points}");
        }

        // The window is closed, and `sudo` gets the password all the same.
        for (seconds, changes) in [(0, true), (270, true), (290, false), (3600, false)] {
            let mac = new();
            mac.when(|_, event| {
                if event.starts_with(CHANGE) {
                    std::panic::resume_unwind(Box::new(common::ssh::Stopped));
                }
            });
            assert_eq!(mac.run(), Ended::Stopped);
            mac.when(|_, _| {});
            let command = mac.events().pop().unwrap();
            mac.later(seconds);
            assert_eq!(mac.runs_late(&command), changes, "{seconds}");
            assert_eq!(mac.conf().as_deref() == Some(NEW), changes, "{seconds}");
            assert_eq!(mac.world.borrow().loaded, changes, "{seconds}");
            mac.later(300);
            assert_eq!(mac.listing(), before, "{seconds}");
        }
    }
}

/// Only the setup ends while `sudo` waits for the password of the change, and `sudo` gets it at some point of the
/// next run. Whatever the point is, and also if that run ends right there, nothing stays that nobody confirmed.
fn a_command_that_is_left(new: fn() -> Mac) {
    let before = new().listing();
    let old = new().conf();
    let left = || {
        let mac = new();
        mac.when(|_, event| {
            if event.starts_with(CHANGE) {
                std::panic::resume_unwind(Box::new(common::ssh::Stopped));
            }
        });
        assert_eq!(mac.run(), Ended::Stopped);
        let command = mac.events().pop().unwrap();
        (mac, command)
    };
    // Up to its first command as an administrator, the next run has changed nothing, so a stop adds nothing.
    let (mac, _) = left();
    mac.when(|_, event| {
        if event.starts_with("root ") {
            std::panic::resume_unwind(Box::new(common::ssh::Stopped));
        }
    });
    assert_eq!(mac.run(), Ended::Stopped);
    let first = mac.world.borrow().moments;
    for (undo, stop, skipped) in [
        (false, false, 0),
        (false, true, first - 1),
        (true, false, 0),
    ] {
        let (points, changed) = at_each_point(|at| {
            let at = at + skipped;
            let (mac, command) = left();
            let changed = std::rc::Rc::new(std::cell::Cell::new(None));
            let seen = changed.clone();
            mac.when(move |mac, event| {
                if mac.world.borrow().moments == at {
                    seen.set(Some(mac.runs_late(&command)));
                    if stop {
                        std::panic::resume_unwind(Box::new(common::ssh::Stopped));
                    }
                } else if event == "wait" && mac.conf().as_deref() == Some(NEW) {
                    std::panic::resume_unwind(Box::new(common::ssh::Stopped));
                }
            });
            let ended = if undo { mac.undo() } else { mac.run() };
            let case = format!("at {at}, undo {undo}, stop {stop}: {ended:?}");
            let is_new = mac.conf().as_deref() == Some(NEW);
            assert!(!is_new || mac.world.borrow().loaded, "{case}");
            assert!(
                !is_new || !mac.said().contains("SSH was not changed."),
                "{case}"
            );
            mac.when(|_, _| {});
            mac.sleep(300);
            assert_eq!(mac.conf(), old, "{case}");
            mac.restart();
            assert_eq!(without_leftovers(&mac), before, "{case}");
            assert!(stop || mac.listing() == before, "{case}");
            changed.get()
        });
        println!("{points} points, at {changed} of them the command made the change");
        assert!(changed > 0);
        // An undo after a stop before the change has nothing to do, so the command can still run at its end.
        assert!(undo || points > changed, "{points} {changed}");
    }
}

#[test]
fn setup_ssh_a_command_that_an_ended_setup_left_makes_no_lasting_change() {
    a_command_that_is_left(Mac::new);
}

#[test]
fn setup_ssh_a_command_that_is_left_makes_no_lasting_change_with_an_earlier_file() {
    a_command_that_is_left(Mac::with_earlier_file);
}

#[test]
fn setup_ssh_a_command_that_is_left_does_not_come_after_an_undo() {
    // An earlier run made a change, and its file still counts. The next one ended at its own change.
    let left = || {
        let mac = set_up(Mac::new());
        let record = std::fs::read_to_string(mac.path("state/setup.json")).unwrap();
        let [new, earlier] = [NEW, EARLIER].map(|text| {
            let text = serde_json::to_string(text).unwrap();
            text.trim_matches('"').to_string()
        });
        assert!(record.contains(&new));
        mac.write("state/setup.json", &record.replace(&new, &earlier), 0o600);
        mac.write(&format!("sshd_config.d/{FILE}"), EARLIER, 0o644);
        mac.when(|_, event| {
            if event.starts_with(CHANGE) {
                std::panic::resume_unwind(Box::new(common::ssh::Stopped));
            }
        });
        assert_eq!(mac.run(), Ended::Stopped);
        let command = mac.events().pop().unwrap();
        (mac, command)
    };
    let nothing = Mac::new().listing();
    let (points, changed) = at_each_point(|at| {
        let (mac, command) = left();
        let changed = std::rc::Rc::new(std::cell::Cell::new(None));
        let seen = changed.clone();
        mac.when(move |mac, _| {
            if mac.world.borrow().moments == at {
                seen.set(Some(mac.runs_late(&command)));
            }
        });
        let ended = mac.undo();
        let is_new = mac.conf().as_deref() == Some(NEW);
        assert!(!is_new || mac.world.borrow().loaded, "{at}: {ended:?}");
        mac.when(|_, _| {});
        mac.sleep(300);
        assert_ne!(mac.conf().as_deref(), Some(NEW), "{at}: {ended:?}");
        if changed.get() == Some(false) {
            assert_eq!(ended, Ended::Well, "{at}");
            assert_eq!(mac.listing(), nothing, "{at}");
        }
        changed.get()
    });
    println!("{points} points, at {changed} of them the command made the change");
    assert!(points > changed && changed > 0, "{points} {changed}");
}

/// Somebody else takes the way back out.
fn lose_the_way_back(mac: &Mac) {
    std::fs::remove_dir_all(mac.path("ssh_own")).unwrap();
    std::fs::remove_file(mac.path("daemons").join(format!("{JOB}.plist"))).unwrap();
    mac.world.borrow_mut().loaded = false;
}

#[test]
fn setup_ssh_after_the_change_the_way_back_must_still_be_there() {
    type Happens = fn(&Mac);
    let cases: [(Happens, &str); 7] = [
        (|mac| mac.later(300), "the way back is not there"),
        (|mac| mac.sleep(3600), "the way back is not there"),
        // The job had no chance to run yet.
        (
            |mac| mac.world.borrow_mut().clock += 1000,
            "is left for the confirmation",
        ),
        (|mac| mac.later(200), "is left for the confirmation"),
        (lose_the_way_back, "the way back is not there"),
        (
            |mac| mac.world.borrow_mut().loaded = false,
            "launchd does not have the way back",
        ),
        (
            |mac| mac.write("ssh_own/ssh-way-back.sh", "exit 0\n", 0o644),
            "ssh-way-back.sh is not as it should be",
        ),
    ];
    for new in [Mac::new, Mac::with_earlier_file] {
        for (happens, why) in cases {
            let mac = new();
            let before = mac.listing();
            mac.when(move |mac, event| {
                if event == "point after the change of SSH" {
                    assert_eq!(mac.conf().as_deref(), Some(NEW));
                    happens(mac);
                }
            });
            let said = refusal(mac.run());
            assert!(said.contains(why), "{why}: {said}");
            assert!(said.contains("the old SSH settings are back"), "{said}");
            assert!(!mac.said().contains("Waiting for the confirmation"));
            assert_eq!(mac.listing(), before, "{why}");
            assert!(!mac.world.borrow().loaded, "{why}");
        }
    }
    // The old copy is the one that is wrong.
    let mac = Mac::with_earlier_file();
    let before = mac.listing();
    mac.when(|mac, event| {
        if event == "point after the change of SSH" {
            mac.write("ssh_own/ssh-way-back.old", NEW, 0o644);
        }
    });
    let said = refusal(mac.run());
    assert!(
        said.contains("ssh-way-back.old is not as it should be"),
        "{said}"
    );
    assert_eq!(mac.listing(), before);
}

#[test]
fn setup_ssh_a_way_back_that_is_gone_is_no_confirmation() {
    for new in [Mac::new, Mac::with_earlier_file] {
        let mac = new();
        let before = mac.listing();
        let mut seconds = 0;
        mac.when(move |mac, event| {
            seconds += usize::from(event == "wait" && mac.conf().as_deref() == Some(NEW));
            if event == "wait" && seconds == 3 {
                // The note of another way back does not count either.
                let note = "0000AAAA-0000-0000-0000-000000000001 4000\n";
                mac.write("state/setup-ssh/confirmed", note, 0o600);
                lose_the_way_back(mac);
            }
        });
        let why = refusal(mac.run());
        assert!(why.contains("nobody confirmed the change"), "{why}");
        let said = mac.said();
        assert!(
            said.contains("The way back is gone, but nobody confirmed"),
            "{said}"
        );
        assert!(!said.contains("was confirmed"), "{said}");
        assert_eq!(mac.listing(), before);
    }

    // It can't take the change back without the password. Then it says how.
    let mac = Mac::new();
    mac.when(|mac, event| {
        if event == "wait" && mac.conf().is_some() {
            lose_the_way_back(mac);
            mac.world.borrow_mut().no_password = true;
        }
    });
    let why = refusal(mac.run());
    assert!(
        why.contains("the old SSH settings could not be brought back")
            && why.contains("jack-pilot setup --undo --state "),
        "{why}"
    );
    mac.world.borrow_mut().no_password = false;
    assert_eq!(mac.undo(), Ended::Well);
    assert_eq!(mac.conf(), None);

    // The same while a later run waits. It only knows how to undo it.
    let mac = waiting();
    mac.when(|mac, event| {
        if event == "wait" && mac.path("ssh_own").exists() {
            lose_the_way_back(mac);
        }
    });
    assert_eq!(mac.run(), Ended::Well);
    let said = mac.said();
    assert!(
        said.contains("nobody confirmed the change. Take the change back yourself"),
        "{said}"
    );
    assert!(!said.contains("is confirmed now"), "{said}");
    assert_eq!(mac.undo(), Ended::Well);
    assert_eq!(mac.listing(), Mac::new().listing());
}

#[test]
fn setup_ssh_a_login_before_the_change_does_not_confirm_it() {
    // With an earlier file, there is a file of the setup already.
    let mac = Mac::with_earlier_file();
    let before = mac.listing();
    let said = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
    let heard = said.clone();
    at_the_change(&mac, move |mac| {
        let now = SystemTime::now();
        mac.session(now, now, PHONE);
        *heard.borrow_mut() = refusal(mac.confirm());
    });
    let why = refusal(mac.run());
    assert!(why.contains("nobody confirmed the change in time"), "{why}");
    assert!(
        said.borrow().contains("the change to SSH is not made yet"),
        "{said:?}"
    );
    assert_eq!(mac.listing(), before);

    // The file was written long before it got to sshd, and only the second moment counts.
    let mac = Mac::new();
    let mut seconds = 0;
    let first = std::rc::Rc::new(std::cell::RefCell::new(None));
    let seen = first.clone();
    let began = std::cell::Cell::new(SystemTime::now());
    mac.when(move |mac, event| {
        if event.starts_with(CHANGE) {
            began.set(SystemTime::now());
        }
        seconds += usize::from(event == "wait" && mac.conf().is_some());
        if event == "wait" && seconds == 1 {
            mac.session(began.get(), began.get(), PHONE);
            *seen.borrow_mut() = Some(refusal(mac.confirm()));
        }
    });
    refusal(mac.run());
    let first = first.borrow().clone().unwrap();
    assert!(first.contains("older than the change"), "{first}");
}

#[test]
fn setup_ssh_sshd_reads_the_file_as_meant() {
    let folder = |name: &str| format!("sshd_config.d/{name}");
    let verify = |mac: &Mac| mac.attempt(|place| Ssh.verify(place));
    let ready = || {
        let mac = Mac::new();
        mac.write(&folder(FILE), NEW, 0o644);
        mac
    };
    // Also with Apple's file behind it, in the words of sshd itself.
    let mac = ready();
    assert_eq!(verify(&mac), Ended::Well);
    let asked: Vec<_> = mac
        .events()
        .into_iter()
        .filter(|e| e.contains(" -T -C "))
        .collect();
    for addr in ["10.77.0.1", "192.168.7.1", "192.0.2.10"] {
        let who = format!("user=dev,host={addr},addr={addr} ");
        assert!(asked.iter().any(|e| e.contains(&who)), "{addr}: {asked:?}");
    }

    let yes = "PasswordAuthentication yes\n";
    let matching = |addr: &str, line: &str| format!("Match Address {addr}\n{line}\n");
    for (name, text, why) in [
        (
            "010-other.conf",
            yes.to_string(),
            "passwordauthentication yes",
        ),
        (
            "010-other.conf",
            "KbdInteractiveAuthentication yes\n".into(),
            "kbdinteractiveauthentication yes",
        ),
        (
            "010-other.conf",
            "AllowUsers *\n".into(),
            "other AllowUsers",
        ),
        (
            "010-other.conf",
            "PubkeyAuthentication no\n".into(),
            "pubkeyauthentication no",
        ),
        (
            "010-other.conf",
            "HostbasedAuthentication yes\n".into(),
            "hostbasedauthentication yes",
        ),
        // Only for an address inside, and only for one outside.
        (
            "010-other.conf",
            matching("10.77.0.0/24", yes),
            "login from 10.77.0.1",
        ),
        (
            "010-other.conf",
            matching("192.0.2.0/24", yes),
            "login from 192.0.2.10",
        ),
        // One value more is not covered by the first one.
        (
            "090-other.conf",
            "AllowUsers root\n".into(),
            "other AllowUsers",
        ),
    ] {
        let mac = ready();
        mac.write(&folder(name), &text, 0o644);
        let said = refusal(verify(&mac));
        assert!(said.contains(why), "{name} {text}: {said}");
    }
    // What comes later and sets the same has no effect, and that is how Apple's file is meant to be.
    let mac = ready();
    mac.write(&folder("090-other.conf"), yes, 0o644);
    assert_eq!(verify(&mac), Ended::Well);
}

fn nothing_changed(mac: &Mac, before: &common::ssh::Listing) {
    assert_eq!(mac.listing(), *before);
    assert_eq!(mac.root_commands(), [""; 0]);
    assert!(!mac.path("state/setup-ssh").exists());
    let record = std::fs::read_to_string(mac.path("state/setup.json")).unwrap_or_default();
    assert!(!record.contains("SSH settings file"), "{record}");
}

/// What `sysctl` could say for the time on a Mac without the clock, and its exit code.
const NO_CLOCK: [(i32, &str); 5] = [
    (0, "-536870201\n"),
    (0, "\n"),
    (0, "unknown\n"),
    (0, "5000.5\n"),
    (1, ""),
];

/// The run ends at the first event with this in it.
fn stopped_at(what: &'static str) -> Mac {
    let mac = Mac::new();
    mac.when(move |_, event| {
        if event.contains(what) {
            std::panic::resume_unwind(Box::new(common::ssh::Stopped));
        }
    });
    assert_eq!(mac.run(), Ended::Stopped);
    mac.when(|_, _| {});
    mac
}

#[test]
fn setup_ssh_without_the_clock_nothing_changes() {
    let boot = Mac::new().world.borrow().boot.clone();
    let mut answers = NO_CLOCK
        .map(|(code, line)| (code, format!("{boot}\n{line}")))
        .to_vec();
    // One line where there should be two, and nothing at all.
    answers.extend([(0, format!("{boot}\n")), (1, String::new())]);
    // An Enter would never end the question for Remote Login while it is off.
    let leaves_ssh = |mac: &Mac, answer: &'static str| {
        mac.answers(move |question| {
            assert!(!question.starts_with("Press Enter"), "{question}");
            if question.starts_with("Leave SSH like this") {
                return Some(answer.into());
            }
            usual(question)
        });
    };
    let refused = |mac: &Mac, before: &common::ssh::Listing| {
        assert_eq!(mac.run(), Ended::Well);
        let said = mac.said();
        for part in [
            "can't change SSH safely on this Mac",
            "SSH stays as it is. Nothing was changed.",
        ] {
            assert!(said.contains(part), "{part}: {said}");
        }
        // Nobody is led to turn SSH on for a step that can't be done, or asked anything for it.
        for part in ["Remote Login", "Do you know this key", "It is replaced"] {
            assert!(!said.contains(part), "{part}: {said}");
        }
        assert!(!mac.events().iter().any(|e| e.contains("/pretend/open")));
        nothing_changed(mac, before);
        said
    };
    for answer in &answers {
        for new in [Mac::new, Mac::with_earlier_file] {
            for remote_login in [true, false] {
                let mac = new();
                mac.world.borrow_mut().remote_login = remote_login;
                mac.world.borrow_mut().no_clock = Some(answer.clone());
                let before = mac.listing();
                leaves_ssh(&mac, "n");
                let said = refused(&mac, &before);
                assert!(said.contains("SSH: the setup stopped here"), "{said}");
                // With a yes, the other steps can go on.
                leaves_ssh(&mac, "y");
                let said = refused(&mac, &before);
                assert!(said.contains("SSH: skipped. You left SSH"), "{said}");
            }
        }

        // A way back is left whose change was never made. It goes by itself only if launchd can run it.
        let nothing = Mac::new().listing();
        for (stop, goes) in [
            // The command that would put the plist in place.
            ("setup-ssh/dev.jackpilot.ssh-way-back.plist|", false),
            ("|bootstrap|", true),
            (CHANGE, true),
        ] {
            let mac = stopped_at(stop);
            mac.world.borrow_mut().no_clock = Some(answer.clone());
            let before = mac.listing();
            assert!(before.len() > nothing.len());
            let said = refused(&mac, &before);
            assert_eq!(said.contains("it removes itself"), goes, "{stop}: {said}");
            mac.restart();
            assert_eq!(mac.listing() == nothing, goes, "{stop}");
        }

        // A change that waits can still be confirmed, and nobody asks for the time.
        let mac = waiting();
        mac.world.borrow_mut().no_clock = Some(answer.clone());
        mac.confirms_soon();
        assert_eq!(mac.run(), Ended::Well);
        let said = mac.said();
        assert!(said.contains("is confirmed now, and it stays"), "{said}");
        assert_eq!(mac.conf().as_deref(), Some(NEW));
        assert!(!mac.events().iter().any(|e| e.contains("sysctl")));

        // The time can't be read any more after all the questions. Then no command runs as an administrator.
        for mac in [Mac::new(), Mac::with_earlier_file(), stopped_at(CHANGE)] {
            let before = mac.listing();
            let lost = answer.clone();
            mac.when(move |mac, event| {
                if event.starts_with("ask Do this now?") {
                    mac.world.borrow_mut().no_clock = Some(lost.clone());
                }
            });
            let why = refusal(mac.run());
            assert!(why.contains("this Mac does not tell the time"), "{why}");
            assert_eq!(mac.root_commands(), [""; 0]);
            assert_eq!(mac.listing(), before);
            assert!(!mac.path("state/setup-ssh").exists());
        }
    }
}

#[test]
fn setup_ssh_without_the_clock_the_old_state_comes_back_at_once() {
    for new in [Mac::new, Mac::with_earlier_file] {
        let before = new().listing();
        for (code, said) in NO_CLOCK {
            let mac = waiting_on(new());
            // launchd runs the script once in this time, and with the clock there is time left.
            mac.later(10);
            assert_eq!(mac.conf().as_deref(), Some(NEW));
            assert!(mac.world.borrow().loaded);

            mac.world.borrow_mut().no_clock = Some((code, said.into()));
            mac.later(10);
            assert_eq!(mac.listing(), before, "{code} {said:?}");
            assert!(!mac.world.borrow().loaded, "{code} {said:?}");
        }
    }
}

#[test]
fn setup_ssh_without_a_confirmed_key_nothing_changes() {
    let keys = "home/.ssh/authorized_keys";
    let two = format!("{} phone\nfrom=\"10.77.0.9\" {} tablet\n", key(1), key(2));
    type Prepare = Box<dyn Fn(&Mac)>;
    let cases: Vec<(Prepare, &str)> = vec![
        (
            Box::new(move |mac| std::fs::remove_file(mac.path(keys)).unwrap()),
            "No key can log in",
        ),
        (
            Box::new(move |mac| mac.write(keys, "# none\n\n", 0o600)),
            "No key can log in",
        ),
        // sshd reads only the first one of its two usual files on macOS.
        (
            Box::new(move |mac| {
                std::fs::rename(mac.path(keys), mac.path("home/.ssh/authorized_keys2")).unwrap();
            }),
            "No key can log in",
        ),
        (
            Box::new(move |mac| mac.write(keys, &format!("{}\nwhat is this\n", key(1)), 0o600)),
            "Line 2 of",
        ),
        (
            Box::new(move |mac| mac.write(keys, &key(1), 0o620)),
            "sshd ignores the keys",
        ),
        (
            Box::new(|mac| {
                std::fs::set_permissions(mac.path("home/.ssh"), PermissionsExt::from_mode(0o770))
                    .unwrap();
            }),
            "sshd ignores the keys",
        ),
        (
            Box::new(|mac| {
                std::fs::set_permissions(mac.path("home"), PermissionsExt::from_mode(0o777))
                    .unwrap();
            }),
            "sshd ignores the keys",
        ),
        (
            Box::new(move |mac| {
                mac.write(keys, &two, 0o600);
                let mut asked = 0;
                mac.answers(move |question| {
                    asked += usize::from(question.starts_with("Do you know this key"));
                    let no = question.starts_with("Do you know this key") && asked == 2;
                    if no {
                        Some("n".into())
                    } else {
                        usual(question)
                    }
                });
            }),
            "This key can still log in",
        ),
        // The input ends.
        (
            Box::new(|mac| {
                mac.answers(
                    |question| match question.starts_with("Do you know this key") {
                        true => None,
                        false => usual(question),
                    },
                );
            }),
            "This key can still log in",
        ),
    ];
    for (prepare, why) in cases {
        let mac = Mac::new();
        prepare(&mac);
        let (before, kept) = (mac.listing(), std::fs::read(mac.path(keys)).ok());
        assert_eq!(mac.run(), Ended::Well);
        assert!(mac.said().contains(why), "{why}: {}", mac.said());
        assert!(
            mac.said().contains("SSH: the setup stopped here"),
            "{}",
            mac.said()
        );
        nothing_changed(&mac, &before);
        assert_eq!(std::fs::read(mac.path(keys)).ok(), kept);
    }

    // Each one is shown with what tells it apart, and with what limits it.
    let mac = Mac::new();
    mac.write(
        keys,
        &format!(
            "{} phone\ncommand=\"/bin/ls\" {} \u{1b}[2Jtablet\n",
            key(1),
            key(2)
        ),
        0o600,
    );
    let mac = set_up(mac);
    let said = mac.said();
    for (number, part) in [
        (1, "comment: \"phone\""),
        (2, "comment: \"\\u001b[2Jtablet\" options: command="),
    ] {
        let file = mac.path("a.pub");
        std::fs::write(&file, key(number)).unwrap();
        let out = Command::new("/usr/bin/ssh-keygen")
            .arg("-lf")
            .arg(&file)
            .output()
            .unwrap();
        let out = String::from_utf8(out.stdout).unwrap();
        let fingerprint = out.split(' ').nth(1).unwrap();
        assert!(
            said.contains(&format!("ssh-ed25519 {fingerprint} {part}")),
            "{fingerprint}: {said}"
        );
    }
}

#[test]
fn setup_ssh_a_custom_rule_stops_it() {
    let main = |mac: &Mac| std::fs::read_to_string(mac.path("sshd_config")).unwrap();
    let ours = format!("sshd_config.d/{FILE}");
    let apples = format!("sshd_config.d/{APPLES}");
    let other_account = NEW.replace("dev@", "eva@");
    let own = NEW.replace("PasswordAuthentication no", "PasswordAuthentication yes");
    type Prepare = Box<dyn Fn(&Mac)>;
    let cases: Vec<(Prepare, &str)> = vec![
        (
            Box::new(|mac| mac.write("sshd_config.d/200-team.conf", "Port 2222\n", 0o644)),
            "200-team.conf is not from macOS",
        ),
        // sshd reads every file there, also a copy that somebody forgot.
        (
            Box::new(|mac| mac.write("sshd_config.d/050-jack-pilot.conf.bak", "", 0o644)),
            "conf.bak is not from macOS",
        ),
        (
            Box::new(move |mac| {
                mac.write(
                    "sshd_config",
                    &format!("{}PermitRootLogin no\n", main(mac)),
                    0o644,
                )
            }),
            "sshd_config line 6: PermitRootLogin no",
        ),
        (
            Box::new(move |mac| {
                mac.write(
                    "sshd_config",
                    &format!("{}Match User eva\n", main(mac)),
                    0o644,
                )
            }),
            "line 6: Match User eva",
        ),
        (
            Box::new(move |mac| {
                mac.write("sshd_config", &format!("UsePAM yes\n{}", main(mac)), 0o644)
            }),
            "does not begin with the line that reads the folder",
        ),
        (
            Box::new(|mac| {
                mac.write(
                    "sshd_config",
                    "AuthorizedKeysFile .ssh/authorized_keys\n",
                    0o644,
                )
            }),
            "does not begin with the line that reads the folder",
        ),
        (
            Box::new({
                let apples = apples.clone();
                move |mac| mac.write(&apples, "UsePAM yes\nPasswordAuthentication yes\n", 0o644)
            }),
            "100-macos.conf line 2: PasswordAuthentication yes",
        ),
        // No line is wrong, but one is missing.
        (
            Box::new(move |mac| mac.write(&apples, "AcceptEnv LANG LC_*\n", 0o644)),
            "sshd has other values than macOS",
        ),
        (
            Box::new({
                let ours = ours.clone();
                move |mac| mac.write(&ours, &other_account, 0o644)
            }),
            "is for the account eva",
        ),
        (
            Box::new(move |mac| mac.write(&ours, &own, 0o644)),
            "is not as the setup would write it",
        ),
    ];
    for (prepare, why) in cases {
        let mac = Mac::new();
        prepare(&mac);
        let before = mac.listing();
        assert_eq!(mac.run(), Ended::Well);
        assert!(mac.said().contains(why), "{why}: {}", mac.said());
        assert!(
            mac.said().contains("SSH: the setup stopped here"),
            "{}",
            mac.said()
        );
        nothing_changed(&mac, &before);
    }

    // Or it goes on without this step, if the person wants that.
    let mac = Mac::new();
    mac.write("sshd_config.d/200-team.conf", "Port 2222\n", 0o644);
    let before = mac.listing();
    mac.answers(
        |question| match question.starts_with("Leave SSH like this") {
            true => Some("y".into()),
            false => usual(question),
        },
    );
    assert_eq!(mac.run(), Ended::Well);
    assert!(
        mac.said().contains("SSH: skipped. You left SSH as it is."),
        "{}",
        mac.said()
    );
    nothing_changed(&mac, &before);

    // Somebody adds one while `sudo` waits for the password.
    let mac = Mac::new();
    let before = mac.listing();
    mac.when(|mac, event| {
        if event.contains("|bootstrap|") {
            mac.write("sshd_config.d/200-team.conf", "Port 2222\n", 0o644);
        }
    });
    let why = refusal(mac.run());
    assert!(
        why.contains("somebody has just changed the SSH settings"),
        "{why}"
    );
    let mut after = mac.listing();
    assert!(after
        .remove(Path::new("sshd_config.d/200-team.conf"))
        .is_some());
    assert_eq!(after, before);

    // Or somebody writes our file in that time. Then it gets its old state too.
    for new in [Mac::new, Mac::with_earlier_file] {
        let mac = new();
        let before = mac.listing();
        mac.when(|mac, event| {
            if event.contains("|bootstrap|") {
                mac.write(&format!("sshd_config.d/{FILE}"), "Port 2222\n", 0o644);
            }
        });
        let why = refusal(mac.run());
        assert!(why.contains("the old SSH settings are back"), "{why}");
        assert!(!mac.said().contains("SSH was not changed."));
        assert_eq!(mac.listing(), before);
    }
}

#[test]
fn setup_ssh_other_accounts_stop_it() {
    let two = || vec![("dev", 501, "/bin/zsh"), ("eva", 502, "/bin/zsh")];
    for (accounts, group, why) in [
        (two(), None, "The account eva may use SSH too"),
        (
            two(),
            Some(vec!["dev", "eva"]),
            "The account eva may use SSH too",
        ),
        (two(), Some(vec![]), "Your own account dev may not use SSH"),
    ] {
        let mac = Mac::new();
        (
            mac.world.borrow_mut().accounts,
            mac.world.borrow_mut().group,
        ) = (accounts, group);
        let before = mac.listing();
        assert_eq!(mac.run(), Ended::Well);
        assert!(mac.said().contains(why), "{why}: {}", mac.said());
        assert!(
            mac.said().contains("SSH: the setup stopped here"),
            "{}",
            mac.said()
        );
        nothing_changed(&mac, &before);
    }
    for (accounts, group) in [
        (two(), Some(vec!["dev"])),
        // Nobody can log in with such an account.
        (
            vec![("dev", 501, "/bin/zsh"), ("backup", 502, "/usr/bin/false")],
            None,
        ),
    ] {
        let mac = Mac::new();
        (
            mac.world.borrow_mut().accounts,
            mac.world.borrow_mut().group,
        ) = (accounts, group);
        set_up(mac);
    }
}

/// A Mac with the change, and the wizard's window closed.
fn waiting() -> Mac {
    waiting_on(Mac::new())
}

fn waiting_on(mac: Mac) -> Mac {
    mac.when(|mac, event| {
        if event == "wait" && mac.conf().as_deref() == Some(NEW) {
            std::panic::resume_unwind(Box::new(common::ssh::Stopped));
        }
    });
    assert_eq!(mac.run(), Ended::Stopped);
    assert_eq!(mac.conf().as_deref(), Some(NEW));
    mac.when(|_, _| {});
    mac
}

#[test]
fn setup_ssh_only_a_new_login_from_another_device_confirms() {
    let mac = waiting();
    let changed = mac.path("sshd_config.d").join(FILE).metadata().unwrap();
    let changed = Duration::new(changed.ctime() as u64, changed.ctime_nsec() as u32);
    let changed = SystemTime::UNIX_EPOCH + changed;
    let now = SystemTime::now();
    let (hour, bit) = (Duration::from_secs(3600), Duration::from_micros(1));
    type Prepare = Box<dyn Fn(&Mac)>;
    let session = |began, logged_in, from| -> Prepare {
        Box::new(move |mac| mac.session(began, logged_in, from))
    };
    let cases: Vec<(Prepare, &str)> = vec![
        (
            session(changed - hour, changed - hour, PHONE),
            "older than the change",
        ),
        (
            session(changed - bit, changed - bit, PHONE),
            "older than the change",
        ),
        (session(changed, changed, PHONE), "older than the change"),
        // It logged in after the change, maybe with a password, because the connection is older.
        (session(changed - bit, now, PHONE), "older than the change"),
        (
            session(now + hour, now + hour, PHONE),
            "the clock of this Mac was changed",
        ),
        (
            session(now, now, "127.0.0.1 50000 127.0.0.1 22"),
            "comes from this Mac itself",
        ),
        (
            session(now, now, "::1 50000 ::1 22"),
            "comes from this Mac itself",
        ),
        (
            session(now, now, "10.77.0.10 50000 10.77.0.10 22"),
            "comes from this Mac itself",
        ),
        (
            session(now, now, "::ffff:192.168.7.10 50000 ::ffff:192.168.7.10 22"),
            "comes from this Mac itself",
        ),
        (
            session(now, now, "192.0.2.10 50000 10.77.0.10 22"),
            "do not allow",
        ),
        (session(now, now, "10.77.0.3"), "in an unknown form"),
        // The variable alone says nothing.
        (
            Box::new(move |mac| {
                mac.session(now, now, PHONE);
                mac.world.borrow_mut().processes = vec![(500, 1, "/bin/zsh".into(), now)];
            }),
            "does not run in an SSH session",
        ),
        // A program of the same name in another place is no sshd.
        (
            Box::new(move |mac| {
                mac.session(now, now, PHONE);
                for process in &mut mac.world.borrow_mut().processes[1..] {
                    process.2 = "/tmp/sshd-session".into();
                }
            }),
            "does not run in an SSH session",
        ),
        (
            Box::new(move |mac| {
                mac.session(now, now, PHONE);
                mac.world.borrow_mut().processes.pop();
            }),
            "the processes above this one are not known",
        ),
        (
            Box::new(move |mac| {
                mac.session(now, now, PHONE);
                mac.world.borrow_mut().connection = None;
            }),
            "does not say where this session comes from",
        ),
        (
            Box::new(move |mac| {
                mac.session(now, now, PHONE);
                mac.world.borrow_mut().user = "eva";
            }),
            "the change is for the account dev",
        ),
    ];
    let there = mac.listing();
    for (prepare, why) in cases {
        prepare(&mac);
        mac.world.borrow_mut().events.clear();
        let said = refusal(mac.confirm());
        assert!(said.contains(why), "{why}: {said}");
        assert_eq!(mac.listing(), there, "{why}");
        assert_eq!(mac.root_commands(), [""; 0], "{why}");
        mac.world.borrow_mut().user = "dev";
    }

    // From a setup with another state folder: that one would not hear of it, and would take the change back.
    mac.session(now, now, PHONE);
    mac.world.borrow_mut().events.clear();
    std::fs::create_dir(mac.path("other")).unwrap();
    std::fs::set_permissions(mac.path("other"), PermissionsExt::from_mode(0o700)).unwrap();
    let (mut folders, programs) = mac.names();
    folders.state = mac.path("other");
    let mut place = Place::new(folders, programs, Box::new(mac.clone()));
    let said = format!("{:#}", confirm_ssh(&mut place).unwrap_err());
    assert!(
        said.contains("another state folder") && said.contains("Run the whole command"),
        "{said}"
    );
    assert!(!mac.said().contains("Confirmed"), "{}", mac.said());
    assert_eq!(mac.root_commands(), [""; 0]);
    assert_eq!(mac.listing(), there);
    let mut written = std::fs::read_dir(mac.path("other")).unwrap();
    assert!(written.next().is_none());

    // The way back still works after all of them.
    mac.session(now, now, PHONE);
    assert_eq!(mac.confirm(), Ended::Well);
    assert!(mac.said().contains("Confirmed."), "{}", mac.said());
    mac.later(400);
    mac.restart();
    assert_eq!(mac.conf().as_deref(), Some(NEW));
    assert!(!mac.path("ssh_own").exists());
    // Once more does no harm.
    mac.session(now, now, PHONE);
    assert_eq!(mac.confirm(), Ended::Well);
    assert!(mac.said().contains("confirmed already"));

    // The older versions of sshd have one program for both.
    let mac = waiting();
    let now = SystemTime::now();
    mac.session(now, now, PHONE);
    for process in &mut mac.world.borrow_mut().processes[1..] {
        process.2 = "/usr/sbin/sshd".into();
    }
    assert_eq!(mac.confirm(), Ended::Well);

    // The time ends while `sudo` waits for the password.
    let mac = waiting();
    let now = SystemTime::now();
    mac.session(now, now, PHONE);
    mac.when(|mac, event| {
        if event.contains("|bootout|") {
            mac.later(300);
        }
    });
    let said = refusal(mac.confirm());
    assert!(said.contains("too late") && mac.conf().is_none(), "{said}");
    let said = refusal(mac.confirm());
    assert!(said.contains("no change to SSH to confirm"), "{said}");
}

#[test]
fn setup_ssh_a_change_that_nobody_confirms_is_taken_back() {
    let mac = Mac::new();
    let before = mac.listing();
    let start = mac.world.borrow().clock;
    let why = refusal(mac.run());
    assert!(why.contains("nobody confirmed the change in time"), "{why}");
    assert_eq!(mac.listing(), before);
    let took = mac.world.borrow().clock - start;
    assert!((285..=300).contains(&took), "{took}");
    assert!(
        mac.said().contains(
            "ssh dev@192.168.7.10 ssh dev@10.77.0.10 2. Run this in that session: \
         '/Applications/Jack Pilot/jack-pilot' setup --confirm-ssh --state "
        ),
        "{}",
        mac.said()
    );

    // A new run goes on with the wait of one that was stopped.
    let mac = waiting();
    let changes = mac.root_commands().len();
    mac.confirms_soon();
    assert_eq!(mac.run(), Ended::Well);
    let said = mac.said();
    assert!(
        said.contains("still waits for its confirmation") && said.contains("is confirmed now"),
        "{said}"
    );
    assert!(mac.root_commands().len() < changes);
    assert_eq!(mac.conf().as_deref(), Some(NEW));
    assert_eq!(mac.run(), Ended::Well);
    assert!(
        mac.said()
            .contains("Already right: the settings of SSH take only keys"),
        "{}",
        mac.said()
    );

    let mac = waiting();
    assert_eq!(mac.run(), Ended::Well);
    assert!(
        mac.said().contains("the old SSH settings are back"),
        "{}",
        mac.said()
    );
    assert_eq!(mac.listing(), before);
}

#[test]
fn setup_ssh_remote_login_is_never_turned_on() {
    let mac = Mac::new();
    mac.world.borrow_mut().remote_login = false;
    let mut asked = 0;
    let world = mac.world.clone();
    mac.answers(move |question| {
        if question.starts_with("Press Enter when Remote Login is on") {
            asked += 1;
            // The person needs a moment.
            world.borrow_mut().remote_login = asked == 2;
        }
        usual(question)
    });
    let mac = set_up(mac);
    let events = mac.events();
    let page = "run /pretend/open x-apple.systempreferences:com.apple.Sharing-Settings.extension";
    assert_eq!(events.iter().filter(|e| *e == page).count(), 1);
    assert!(mac.said().contains("Nothing answers on port 22 yet."));

    let mac = Mac::new();
    mac.world.borrow_mut().remote_login = false;
    let before = mac.listing();
    mac.answers(
        |question| match question.starts_with("Press Enter when Remote Login") {
            true => Some("s".into()),
            false => usual(question),
        },
    );
    assert_eq!(mac.run(), Ended::Well);
    assert!(
        mac.said().contains("SSH: skipped. Remote Login is off"),
        "{}",
        mac.said()
    );
    nothing_changed(&mac, &before);
}

#[test]
fn setup_ssh_undo_leaves_the_folder_as_it_was() {
    for new in [Mac::new, Mac::with_earlier_file] {
        let before = new().listing();
        let (points, _) = at_each_point(|at| {
            let mac = set_up(new());
            mac.when(|_, _| {});
            let ended = mac.undo_until(Some(at));
            if ended == Ended::Stopped {
                assert_eq!(
                    mac.undo(),
                    Ended::Well,
                    "after a stop at {at}: {}",
                    mac.said()
                );
            }
            assert_eq!(mac.listing(), before, "after a stop at {at}");
            assert!(!mac.path("state/setup.json").exists());
            assert!(
                !mac.path("state/setup-ssh").exists(),
                "after a stop at {at}"
            );
            (ended != Ended::Well).then_some(false)
        });
        assert!(points > 5, "{points}");

        // While the change still waits: whenever this ends, the old state is there or a way back is.
        let (points, _) = at_each_point(|at| {
            let mac = new();
            mac.when(|mac, event| {
                if event == "wait" && mac.conf().as_deref() == Some(NEW) {
                    std::panic::resume_unwind(Box::new(common::ssh::Stopped));
                }
            });
            assert_eq!(mac.run(), Ended::Stopped);
            mac.when(|_, _| {});
            let ended = mac.undo_until(Some(at));
            let changed = mac.conf().as_deref() == Some(NEW);
            assert!(!changed || mac.world.borrow().loaded, "{at}");
            if ended == Ended::Stopped {
                mac.sleep(300);
                let folder = |listing: &common::ssh::Listing| {
                    let mut listing = listing.clone();
                    listing.retain(|path, _| path.starts_with("sshd_config.d"));
                    listing
                };
                assert_eq!(
                    folder(&mac.listing()),
                    folder(&before),
                    "after a stop at {at}"
                );
                // If it was stopped while the way back was taken out, its files go at the next start.
                mac.restart();
            }
            assert_eq!(mac.listing(), before, "after a stop at {at}");
            (ended != Ended::Well).then_some(false)
        });
        assert!(points > 5, "{points}");
    }
}

#[test]
fn setup_ssh_every_root_command_is_fixed_and_shown() {
    let install = "/usr/bin/install|-o|root|-g|wheel|-m|644|ROOT/state/setup-ssh/";
    let folder = "/usr/bin/install|-d|-o|root|-g|wheel|-m|755|ROOT/ssh_own".to_string();
    let put = |name: &str, to: &str| format!("{install}{name}|ROOT/{to}/{name}");
    let begin = [
        put("ssh-way-back.sh", "ssh_own"),
        put("dev.jackpilot.ssh-way-back.plist", "daemons"),
        put("ssh-way-back.since", "ssh_own"),
        "/pretend/launchctl|bootstrap|system|ROOT/daemons/dev.jackpilot.ssh-way-back.plist".into(),
        put("ssh-way-back.next", "ssh_own"),
        format!("/bin/mv|-f|ROOT/ssh_own/ssh-way-back.next|ROOT/sshd_config.d/{FILE}"),
        "/pretend/launchctl|bootout|system/dev.jackpilot.ssh-way-back".into(),
    ];
    let rm = |old: &str| {
        format!(
            "/bin/rm|-d|-f|ROOT/daemons/dev.jackpilot.ssh-way-back.plist|ROOT/ssh_own/ssh-way-back.sh{old}|\
             ROOT/ssh_own/ssh-way-back.since|ROOT/ssh_own/ssh-way-back.ran|ROOT/ssh_own"
        )
    };
    let shown = |mac: &Mac| {
        let events = mac.events();
        let root = (0..events.len()).filter(|i| events[*i].starts_with("root "));
        for i in root {
            let words = events[i]["root ".len()..].replace('|', " ");
            // Nothing in these paths needs quotation marks.
            assert!(
                events[i - 1].starts_with("say This command needs an administrator"),
                "{}",
                events[i - 1]
            );
            assert!(
                events[i - 1].contains(&format!("sudo -- {words}\n")),
                "{} {words}",
                events[i - 1]
            );
        }
    };

    let mac = set_up(Mac::new());
    let expected = [&[folder.clone()][..], &begin, &[rm("")]].concat();
    assert_eq!(mac.root_commands(), expected);
    shown(&mac);
    assert_eq!(mac.undo(), Ended::Well);
    assert_eq!(
        mac.root_commands(),
        [format!("/bin/rm|-f|ROOT/sshd_config.d/{FILE}")]
    );
    assert!(
        mac.said().contains("that can be passwords"),
        "{}",
        mac.said()
    );
    shown(&mac);

    let mac = Mac::with_earlier_file();
    let meta = mac.path("sshd_config.d").join(FILE).metadata().unwrap();
    let owner = |id: u32, root: &str| {
        if id == 0 {
            root.to_string()
        } else {
            id.to_string()
        }
    };
    let keep = format!(
        "/usr/bin/install|-o|{}|-g|{}|-m|644|-p|ROOT/sshd_config.d/{FILE}|ROOT/ssh_own/ssh-way-back.old",
        owner(meta.uid(), "root"),
        owner(meta.gid(), "wheel"),
    );
    let mac = set_up(mac);
    let expected = [
        &[folder, keep][..],
        &begin,
        &[rm("|ROOT/ssh_own/ssh-way-back.old")],
    ]
    .concat();
    assert_eq!(mac.root_commands(), expected);
    shown(&mac);
    assert_eq!(mac.undo(), Ended::Well);
    assert_eq!(mac.root_commands(), [put(FILE, "sshd_config.d")]);
    shown(&mac);
}

/// What the undo says of the files of a way back.
const FILES_LEFT: &str =
    "These files are left of a way back of SSH, and only an administrator can delete them:";
const RUN_NOW: &str = "Run this now, and not after another start of the setup:";
const RESTART: &str = "Or restart the Mac: then macOS runs the way back, and it removes itself.";
const NO_COMMAND: &str = "The setup shows no command for that, because";
const BY_ITSELF: &str =
    "The way back of SSH is still there, and it removes itself when macOS runs it.";
const NOTHING_LEFT: [&str; 2] = [
    "Nothing that the setup changed is left to undo",
    "There is nothing to undo",
];

/// The undo, which runs nothing as an administrator here.
fn undo_says(mac: &Mac) -> String {
    assert_eq!(mac.undo(), Ended::Well, "{}", mac.said());
    assert_eq!(mac.root_commands(), [""; 0]);
    mac.said()
}

/// The command that the undo shows, or `None`.
fn shown_command(mac: &Mac) -> Option<String> {
    let events = mac.events();
    let mut shown = events.iter().filter_map(|e| e.strip_prefix("say  "));
    let line = shown.find(|line| line.contains("/bin/rm"))?;
    Some(line.trim().into())
}

/// As the person does it. The names are always the same ones.
fn runs_the_command(mac: &Mac) {
    let command = shown_command(mac).unwrap();
    let root = mac.path("");
    let own = |name: &str| format!("ROOT/ssh_own/ssh-way-back.{name}");
    let names = ["sh", "old", "since", "ran", "new", "next"].map(own);
    let fixed = format!("ROOT/daemons/{JOB}.plist");
    let relative = command.replace(root.to_str().unwrap(), "ROOT/");
    let mut words: Vec<_> = relative.split(' ').collect();
    assert_eq!(words[..5], ["/pretend/sudo", "--", "/bin/rm", "-d", "-f"]);
    assert_eq!(words.pop(), Some("ROOT/ssh_own"));
    let mut paths = words.split_off(5);
    paths.sort();
    let mut all: Vec<_> = names.iter().chain([&fixed]).map(String::as_str).collect();
    all.sort();
    assert_eq!(paths, all);
    let words = command.strip_prefix("/pretend/sudo -- ").unwrap();
    assert!(mac.runs_late(&format!("root {}", words.replace(' ', "|"))));
}

fn folder_in(mac: &Mac) -> PathBuf {
    mac.path("state/setup-ssh")
}

/// The files and folders of a way back that are there.
fn of_a_way_back(mac: &Mac) -> Vec<PathBuf> {
    let listing = mac.listing().into_keys();
    let ours = listing.filter(|path| {
        path.starts_with("ssh_own") || path.starts_with("daemons") && path.extension().is_some()
    });
    ours.map(|path| mac.path(path.to_str().unwrap())).collect()
}

#[test]
fn setup_ssh_undo_after_a_stop_leaves_no_own_folder() {
    for (new, clock) in [
        (Mac::new as fn() -> Mac, true),
        (Mac::with_earlier_file, true),
        (Mac::new, false),
    ] {
        let before = new().listing();
        let (points, had) = at_each_point(|at| {
            let mac = new();
            mac.confirms_soon();
            if mac.run_until(Some(at)) == Ended::Well {
                return None;
            }
            mac.when(|_, _| {});
            if !clock {
                mac.world.borrow_mut().no_clock = Some((1, String::new()));
            }
            let had = mac.path("state/setup-ssh").exists();
            // The record is not what tells of the folder.
            if at % 2 == 0 && mac.conf() == new().conf() {
                let _ = std::fs::remove_file(mac.path("state/setup.json"));
            }
            for _ in 0..2 {
                assert_eq!(mac.undo(), Ended::Well, "{at}: {}", mac.said());
                let said = mac.said();
                assert!(!mac.path("state/setup-ssh").exists(), "{at}: {said}");
                assert_eq!(without_leftovers(&mac), without_leftovers(&new()), "{at}");
                let left = of_a_way_back(&mac);
                let nothing = NOTHING_LEFT.iter().any(|end| said.contains(end));
                assert_eq!(nothing, left.is_empty(), "{at}: {left:?} {said}");
                let one_sentence = said.contains(BY_ITSELF);
                for path in left {
                    let named = said.contains(&format!("{} ", path.display()));
                    assert!(one_sentence || named, "{at}: {}: {said}", path.display());
                }
            }
            if mac.world.borrow().loaded {
                mac.later(300);
            } else if !of_a_way_back(&mac).is_empty() {
                runs_the_command(&mac);
            }
            assert_eq!(mac.listing(), before, "{at}");
            Some(had)
        });
        println!("{points} points, {had} of them with the folder");
        assert!(had > 10, "{had}");
    }

    // While a change waits, the folder stays for the confirmation, which the cleaning up doesn't disturb.
    let mac = waiting();
    assert!(mac.path("state/setup-ssh").exists());
    Ssh.clean_up(&mut mac.place()).unwrap();
    assert!(mac.path("state/setup-ssh").exists());
    let now = SystemTime::now();
    mac.session(now, now, PHONE);
    assert_eq!(mac.confirm(), Ended::Well);
    assert_eq!(mac.conf().as_deref(), Some(NEW));

    // If launchd doesn't say whether it has a way back, the folder stays too. The undo goes on and names it.
    let mac = stopped_at("root ");
    mac.world.borrow_mut().launchd_is_mute = true;
    let said = undo_says(&mac);
    let folder = mac.path("state/setup-ssh");
    assert!(folder.exists());
    let name = format!("folder of the setup for SSH ({})", folder.display());
    let why = "whether a change to SSH still waits can't be told";
    assert!(said.contains(why) && said.contains(&name), "{said}");
    assert!(!NOTHING_LEFT.iter().any(|end| said.contains(end)), "{said}");
    mac.world.borrow_mut().launchd_is_mute = false;
    assert!(undo_says(&mac).contains(NOTHING_LEFT[1]));
    assert!(!folder.exists());

    // Nor does one that can't be deleted keep the undo from the rest.
    let mac = stopped_at("root ");
    std::fs::create_dir_all(folder_in(&mac).join("kept/inside")).unwrap();
    let rights = |mode| std::fs::set_permissions(folder_in(&mac).join("kept"), mode).unwrap();
    rights(PermissionsExt::from_mode(0o500));
    let said = undo_says(&mac);
    rights(PermissionsExt::from_mode(0o700));
    assert!(said.contains("stays, because it was not removed"), "{said}");
    assert!(!mac.path("state/setup.json").exists());
    assert!(!NOTHING_LEFT.iter().any(|end| said.contains(end)), "{said}");
    undo_says(&mac);
    assert!(!folder_in(&mac).exists());

    // With our old file in place none can wait. But a command could take the way back from another setup.
    let mac = stopped_at("|bootstrap|");
    mac.world.borrow_mut().launchd_is_mute = true;
    let said = undo_says(&mac);
    assert!(!mac.path("state/setup-ssh").exists());
    assert!(
        said.contains(FILES_LEFT) && said.contains(NO_COMMAND),
        "{said}"
    );
    assert_eq!(shown_command(&mac), None);
}

#[test]
fn setup_ssh_undo_names_a_way_back_that_never_started() {
    let nothing = Mac::new().listing();
    // Each command that puts something in place before launchd gets the job, and whether the plist is there then.
    let commands = {
        let mac = stopped_at("|bootstrap|");
        let events = mac.events();
        let before = events.iter().filter(|e| e.starts_with("root "));
        before.count()
    };
    assert!(commands > 3, "{commands}");
    let mut plists = 0;
    for no_clock in [None, Some((1, String::new()))] {
        for number in 2..=commands {
            for record in [true, false] {
                let mac = Mac::new();
                let mut seen = 0;
                mac.when(move |_, event| {
                    seen += usize::from(event.starts_with("root "));
                    if seen == number {
                        std::panic::resume_unwind(Box::new(common::ssh::Stopped));
                    }
                });
                assert_eq!(mac.run(), Ended::Stopped);
                mac.when(|_, _| {});
                mac.world.borrow_mut().no_clock = no_clock.clone();
                if !record {
                    let _ = std::fs::remove_file(mac.path("state/setup.json"));
                }
                let left = of_a_way_back(&mac);
                assert!(!left.is_empty(), "{number}");
                let plist = mac.path("daemons").join(format!("{JOB}.plist")).exists();
                plists += usize::from(plist);
                // It says so each time, as long as they are there.
                for _ in 0..2 {
                    let said = undo_says(&mac);
                    assert!(
                        said.contains(FILES_LEFT) && said.contains(RUN_NOW),
                        "{said}"
                    );
                    assert_eq!(said.contains(RESTART), plist, "{number}: {said}");
                    assert!(!said.contains(NO_COMMAND) && !said.contains(BY_ITSELF));
                    assert!(!NOTHING_LEFT.iter().any(|end| said.contains(end)), "{said}");
                    assert!(said.contains("files of the way back of SSH"), "{said}");
                    for path in &left {
                        let named = said.contains(&format!("{} ", path.display()));
                        assert!(named, "{number}: {}: {said}", path.display());
                    }
                }
                assert_eq!(of_a_way_back(&mac), left);
                if plist && record {
                    mac.restart();
                } else {
                    runs_the_command(&mac);
                }
                assert_eq!(mac.listing(), nothing, "{number}");
                let said = undo_says(&mac);
                assert!(said.contains(NOTHING_LEFT[1]), "{said}");
            }
        }
    }
    assert!(plists > 0);

    // What a way back leaves if it is stopped itself: its folder, or the old file in it.
    for old in [false, true] {
        let mac = Mac::new();
        std::fs::create_dir(mac.path("ssh_own")).unwrap();
        if old {
            mac.write("ssh_own/ssh-way-back.old", "", 0o644);
        }
        for _ in 0..2 {
            let said = undo_says(&mac);
            assert!(
                said.contains(FILES_LEFT) && said.contains(RUN_NOW),
                "{said}"
            );
            for path in of_a_way_back(&mac) {
                assert!(said.contains(&format!("{} ", path.display())), "{said}");
            }
            assert!(!NOTHING_LEFT.iter().any(|end| said.contains(end)), "{said}");
        }
        runs_the_command(&mac);
        assert_eq!(mac.listing(), nothing);
    }

    // Something of somebody else in the folder: the command leaves both.
    let mac = Mac::new();
    std::fs::create_dir(mac.path("ssh_own")).unwrap();
    mac.write("ssh_own/ssh-way-back.old", "", 0o644);
    mac.write("ssh_own/mine", "mine", 0o644);
    undo_says(&mac);
    let words = shown_command(&mac).unwrap();
    let words = words.strip_prefix("/pretend/sudo -- ").unwrap();
    mac.runs_late(&format!("root {}", words.replace(' ', "|")));
    assert!(mac.path("ssh_own/mine").exists());
    assert!(!mac.path("ssh_own/ssh-way-back.old").exists());
    assert!(undo_says(&mac).contains(NOTHING_LEFT[1]));

    // launchd has it already. Then it goes by itself, and a command could take it from a change that waits.
    let mac = stopped_at(CHANGE);
    for _ in 0..2 {
        let said = undo_says(&mac);
        assert!(said.contains(BY_ITSELF), "{said}");
        for part in [
            FILES_LEFT,
            RUN_NOW,
            NO_COMMAND,
            NOTHING_LEFT[0],
            NOTHING_LEFT[1],
        ] {
            assert!(!said.contains(part), "{part}: {said}");
        }
        assert_eq!(shown_command(&mac), None);
    }
    mac.later(300);
    assert_eq!(mac.listing(), nothing);
    assert!(undo_says(&mac).contains(NOTHING_LEFT[1]));

    // Somebody took the job out of launchd while the change waits: these files are the only way back.
    let mac = waiting();
    std::fs::remove_file(mac.path("state/setup.json")).unwrap();
    mac.world.borrow_mut().loaded = false;
    let said = undo_says(&mac);
    assert!(
        said.contains(FILES_LEFT) && said.contains(NO_COMMAND),
        "{said}"
    );
    assert!(
        said.contains("is not known to be the one from before the change"),
        "{said}"
    );
    assert!(!said.contains(RUN_NOW), "{said}");
    assert_eq!(shown_command(&mac), None);
    assert_eq!(mac.conf().as_deref(), Some(NEW));
}

#[test]
fn setup_ssh_the_own_way_back_is_not_called_somebody_else() {
    const NOT_US: &str = "that was not the setup.";
    const WAY_BACK: &str =
        "and that is what was there before. The way back of the setup can have done that, \
                            because nobody confirmed the change.";
    const QUESTION: &str = " all the same? [y/N]";
    for (new, old) in [
        (Mac::new as fn() -> Mac, "nothing"),
        (Mac::with_earlier_file, "\"# "),
    ] {
        let before = new().listing();
        // The window was closed, the next run waits again, and nobody confirms.
        let mac = waiting_on(new());
        assert_eq!(mac.run(), Ended::Well);
        assert!(mac.said().contains("the old SSH settings are back"));
        assert_eq!(mac.listing(), before);
        let why = refusal(mac.run());
        assert!(why.contains("nobody confirmed the change in time"), "{why}");
        let said = mac.said();
        assert!(said.contains(WAY_BACK) && said.contains(QUESTION), "{said}");
        assert!(!said.contains(NOT_US), "{said}");
        assert!(said.contains(&format!("Now it is {old}")), "{said}");
        // A no keeps the old one, as before.
        mac.answers(|question| {
            if question.contains(QUESTION.trim_end_matches(" [y/N]")) {
                return Some("n".into());
            }
            usual(question)
        });
        assert_eq!(mac.run(), Ended::Well);
        assert!(mac.said().contains(WAY_BACK), "{}", mac.said());
        assert_eq!(mac.root_commands(), [""; 0]);
        assert_eq!(mac.listing(), before);

        // Anything else than what was there before is from somebody else.
        mac.answers(usual);
        let other = EARLIER.replace("192.168.7.0/24", "192.168.7.3/32");
        mac.write(&format!("sshd_config.d/{FILE}"), &other, 0o644);
        mac.confirms_soon();
        assert_eq!(mac.run(), Ended::Well, "{}", mac.said());
        let said = mac.said();
        assert!(said.contains(NOT_US) && said.contains(QUESTION), "{said}");
        assert!(!said.contains(WAY_BACK), "{said}");
        assert_eq!(mac.conf().as_deref(), Some(NEW), "{said}");
    }
}
