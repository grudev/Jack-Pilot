//! Requests of a real Jack that takes a private line, with the real daemon and a scripted model on this
//! machine. `tests/approvals.rs` has everything that a stand-in can show.

mod common;

use std::collections::BTreeMap;
use std::ffi::{CStr, OsStr};
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::Path;
use std::process::Command;
use std::slice::from_ref;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use common::phone::{accepted, is_request, Phone};
use common::real_jack::{run, start_as, Model, Step};
use common::*;
use jack_pilot_proto::Identity;
use serde_json::{json, Value};

/// A daemon with the real Jack, a paired device and a session of it. `None` without such a Jack.
async fn real(steps: Vec<Step>) -> Option<(Setup, Identity, String)> {
    let mut setup = Setup::with_real_jack(&Model::new(steps)).await?;
    let key = setup.trust(&["Phone 1"]).remove(0);
    let session = start_as(&setup, &key).await;
    Some((setup, key, session))
}

async fn control(setup: &Setup, key: &Identity, op: &str, session: &str) {
    let request = json!({ "op": op, "session": session });
    let done = Phone::control(setup, key).await.requests(request).await;
    assert_ne!(done["result"], "error", "{done}");
}

/// Jack begins its numbers anew at each start. So its first request after the resume has the number of the one
/// that was open before.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts a real Jack that takes a line"]
async fn real_approvals_an_old_number_does_not_allow_a_new_command() {
    let commands = ["touch old.txt", "touch new.txt", "touch allowed.txt"];
    let script = vec![
        run(commands[0]),
        run(commands[1]),
        None,
        run(commands[2]),
        None,
    ];
    let Some((setup, key, session)) = real(script).await else {
        return;
    };
    let shop = setup.root.join("alex/shop-api");
    let mut phone = Phone::follow_as(&setup, &key, &session).await;
    phone.says("Try the first one").await;
    let old = phone.request(1).await;
    assert_eq!(old["input"]["command"], commands[0]);
    control(&setup, &key, "stop_session", &session).await;
    control(&setup, &key, "resume_session", &session).await;
    phone.says("Try the next one").await;
    let new = phone.request(2).await;
    assert_eq!(new["input"]["command"], commands[1]);
    assert_ne!(new["request_id"], old["request_id"]);

    let late = phone.decides(&old, "allow").await;
    assert_eq!(late["code"], "not_pending", "{late}");
    assert_eq!(phone.resolved(&old).await["decision"], "deny");
    let other = Phone::follow_as(&setup, &key, &session).await;
    assert_eq!(other.pending(), from_ref(&new));
    assert_eq!(phone.decides(&new, "deny").await, accepted());
    phone
        .until(1, |msg| {
            msg["type"] == "result" && msg["result"] == "Finished."
        })
        .await;
    for file in ["old.txt", "new.txt"] {
        assert!(!shop.join(file).exists(), "{file}");
    }

    // With the right one, this Jack does what was approved.
    phone.says("Try the last one").await;
    let last = phone.request(3).await;
    assert_eq!(phone.decides(&last, "allow").await, accepted());
    assert_eq!(phone.resolved(&last).await["by"], "Phone 1");
    eventually("the file of the approved command", || {
        shop.join("allowed.txt").exists().then_some(())
    });
    control(&setup, &key, "stop_session", &session).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts a real Jack that takes a line"]
async fn real_approvals_kill_9_denies_an_open_request() {
    let Some((mut setup, key, session)) = real(vec![run("touch new.txt"), None]).await else {
        return;
    };
    let mut phone = Phone::follow_as(&setup, &key, &session).await;
    phone.says("Try it").await;
    let request = phone.request(1).await;
    let jack = setup.real_jack(&session);
    let since = started(jack);
    assert!(since.is_some());

    setup.kill_daemon();
    // It ends by itself: no daemon runs that could end it.
    eventually("the end of Jack", || (started(jack) != since).then_some(()));
    let file = setup.root.join("alex/shop-api/new.txt");
    assert!(!file.exists());

    setup.start_daemon();
    let mut phone = Phone::follow_as(&setup, &key, &session).await;
    assert_eq!(phone.pending(), [Value::Null; 0]);
    let end = phone.resolved(&request).await;
    assert_eq!(
        (&end["decision"], &end["by"]),
        (&json!("deny"), &json!("@daemon"))
    );
    let late = phone.decides(&request, "allow").await;
    assert_eq!(late["code"], "not_pending", "{late}");
    assert!(!file.exists());
}

/// Jack moves each of them to the background after about 15 seconds. The second one in a row that begins with such a
/// long `sleep` is a wait for it, and it makes a loop of its own out of the rest of that command.
const WAITS: [&str; 2] = [
    "sleep 41; echo one >> one.txt",
    "sleep 42; echo two >> two.txt",
];
const LOOP: &str = "while true; do echo two >> two.txt";
/// It goes to the background too, and is no wait that begins with a `sleep`.
const OTHER: &str = "for n in 1 2; do sleep 14; echo other >> other.txt; done";
const INTERRUPTED: &str = "sleep 43; echo three >> three.txt";
/// A command that says the same each time. Jack takes the second one in a row for a look at something that has to
/// change, and runs it again and again for up to a minute.
const SAME: &str = "echo run >> runs.txt; echo same";
/// The daemon turns these off.
const WAIT_CONVERT: &str = "JACK_WAIT_CONVERT";
const POLL_BACKOFF: &str = "JACK_POLL_BACKOFF";

/// The shells that a Jack has started, by their process numbers: when each began, and its command.
type Shells = Arc<Mutex<BTreeMap<u32, (Option<(u64, u64)>, String)>>>;

/// A session in which Jack has a switch or not.
struct Switched {
    setup: Setup,
    phone: Phone,
    shells: Shells,
}

impl Switched {
    /// `None` without a Jack that takes a line. If it is not `on_its_way`, the daemon's switch doesn't reach Jack.
    /// The first `yeses` commands are approved.
    async fn begin(
        switch: &'static str,
        on_its_way: bool,
        commands: &[&str],
        yeses: usize,
    ) -> Option<Self> {
        // After them the turn ends.
        let model = Model::new(commands.iter().map(|command| run(command)));
        let mut setup = Setup::with_real_jack(&model).await?;
        // None of these may turn it on again: the daemon's own environment, and the settings that Jack reads.
        setup.model.push((switch, "1"));
        let settings = json!({ "env": { switch: "1" } }).to_string();
        let project = setup.root.join("alex/shop-api/.jack");
        std::fs::create_dir(&project).unwrap();
        for file in [
            setup.root.join("alex/.jack/settings.json"),
            project.join("settings.json"),
            project.join("settings.local.json"),
        ] {
            std::fs::write(file, &settings).unwrap();
        }
        if !on_its_way {
            let program = setup.root.join("bin/jack");
            let real = setup.root.join("bin/real-jack");
            symlink(std::fs::read_link(&program).unwrap(), &real).unwrap();
            std::fs::remove_file(&program).unwrap();
            let real = real.to_str().unwrap();
            let without = format!("#!/bin/sh\nunset {switch}\nexec '{real}' \"$@\"\n");
            std::fs::write(&program, without).unwrap();
            std::fs::set_permissions(&program, PermissionsExt::from_mode(0o700)).unwrap();
        }
        // The daemon starts anew for this, with the environment from above.
        let key = setup.trust(&["Phone 1"]).remove(0);
        let session = start_as(&setup, &key).await;
        let shells = shells_of(setup.real_jack(&session));
        let mut phone = Phone::follow_as(&setup, &key, &session).await;
        phone.says("Go on").await;
        // From here on it ends what Jack starts, also after a panic.
        let mut begun = Self {
            setup,
            phone,
            shells,
        };
        for (n, command) in commands[..yeses].iter().enumerate() {
            approve(&mut begun.phone, n + 1, command).await;
        }
        Some(begun)
    }

    /// What still runs of this session: the shells that Jack was seen to start, and each process that works in the
    /// folder of this test. That is Jack too. Nobody else knows the folder.
    fn left(&self) -> Vec<u32> {
        let mut left = working_in(&self.setup.root);
        for (pid, (since, _)) in self.shells.lock().unwrap().iter() {
            if since.is_some() && started(*pid) == *since && !left.contains(pid) {
                left.push(*pid);
            }
        }
        left
    }

    /// A shell of Jack outlives Jack and the daemon, and a loop would run for ever.
    fn clean(&mut self) {
        self.setup.kill_daemon();
        for _ in 0..500 {
            let left = self.left();
            if left.is_empty() {
                break;
            }
            for pid in left {
                // SAFETY: only sends signals. A shell of Jack leads a group of its own, and what isn't the first of a
                // group has none with its number.
                unsafe {
                    libc::kill(-(pid as i32), libc::SIGKILL);
                    libc::kill(pid as i32, libc::SIGKILL);
                }
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    /// The end of a test. Nothing may be left.
    fn end(mut self) {
        self.clean();
        assert_eq!(self.left(), [0; 0]);
    }

    /// How many lines the file has: each run of its command adds one.
    fn runs(&self, file: &str) -> usize {
        let file = self.setup.root.join("alex/shop-api").join(file);
        std::fs::read_to_string(file).map_or(0, |text| text.lines().count())
    }

    fn shells(&self) -> Vec<String> {
        let shells = self.shells.lock().unwrap();
        shells
            .values()
            .map(|(_, command)| command.clone())
            .collect()
    }

    /// The commands that somebody has approved, as the audit log has them.
    fn approved(&self) -> Vec<Value> {
        let log = std::fs::read_to_string(self.setup.root.join("state/audit.log")).unwrap();
        let entries = log
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap());
        let approved = entries.filter(|entry| entry["action"] == "approved");
        approved.map(|e| e["input"]["command"].clone()).collect()
    }
}

impl Drop for Switched {
    fn drop(&mut self) {
        self.clean();
    }
}

/// The processes whose working folder is this one or below it.
fn working_in(folder: &Path) -> Vec<u32> {
    let mut pids = vec![0i32; 1 << 16];
    let size = std::mem::size_of_val(&pids[..]) as i32;
    // SAFETY: the buffer is valid for `size` bytes.
    let count = unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size) };
    pids.truncate(usize::try_from(count).unwrap());
    let works_there = |pid: &i32| {
        // SAFETY: the struct has only numbers, for which zero is valid.
        let mut info: libc::proc_vnodepathinfo = unsafe { std::mem::zeroed() };
        let size = std::mem::size_of_val(&info) as i32;
        let buffer = (&raw mut info).cast();
        // SAFETY: the buffer is valid for `size` bytes.
        let filled =
            unsafe { libc::proc_pidinfo(*pid, libc::PROC_PIDVNODEPATHINFO, 0, buffer, size) };
        // SAFETY: the system ends the path with a zero, and without an answer all of it is zero.
        let path = unsafe { CStr::from_ptr(info.pvi_cdir.vip_path.as_ptr().cast()) };
        filled == size && Path::new(OsStr::from_bytes(path.to_bytes())).starts_with(folder)
    };
    pids.retain(|pid| *pid > 0 && works_there(pid));
    pids.into_iter().map(|pid| pid as u32).collect()
}

async fn approve(phone: &mut Phone, number: usize, command: &str) {
    let request = phone.request(number).await;
    assert_eq!(request["input"]["command"], command);
    assert_eq!(phone.decides(&request, "allow").await, accepted());
}

/// Looks several times a second which shells this Jack has started, as long as somebody has the list. It can miss
/// one that ends at once. Those of this test run for many seconds.
fn shells_of(jack: u32) -> Shells {
    let shells = Shells::default();
    let list = Arc::downgrade(&shells);
    std::thread::spawn(move || {
        while let Some(shells) = list.upgrade() {
            let mut ps = Command::new("/bin/ps");
            let all = ps.args(["-axww", "-o", "pid=,ppid=,command="]).output();
            for line in String::from_utf8_lossy(&all.unwrap().stdout).lines() {
                let mut parts = line.split_whitespace();
                let mut number = || parts.next().and_then(|n| n.parse::<u32>().ok());
                let (pid, parent) = (number(), number());
                // The guard is no command of a session, and Jack starts it with `/bin/sh`.
                if parent == Some(jack) && line.contains(" /bin/bash -c ") {
                    let pid = pid.unwrap();
                    let mut shells = shells.lock().unwrap();
                    shells
                        .entry(pid)
                        .or_insert_with(|| (started(pid), line.into()));
                }
            }
            drop(shells);
            std::thread::sleep(Duration::from_millis(200));
        }
    });
    shells
}

/// Two sessions side by side, and Jack gets the switch in only one of them. The loop in the other one shows that
/// these commands bring it about, and when its time has come.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts a real Jack that takes a line"]
async fn real_bridge_an_approved_wait_is_not_run_again() {
    let commands = [WAITS[0], WAITS[1], OTHER, INTERRUPTED];
    let (switched, rewriting) = tokio::join!(
        Switched::begin(WAIT_CONVERT, true, &commands, WAITS.len()),
        Switched::begin(WAIT_CONVERT, false, &commands, WAITS.len()),
    );
    let (Some(mut switched), Some(rewriting)) = (switched, rewriting) else {
        return;
    };
    // Jack ends the turn when it makes a loop. Otherwise the model is asked again, and wants the next command.
    let goes_on = |frame: &Value| is_request(frame) || frame["msg"]["type"] == "result";
    let next = switched.phone.until_frames(3, goes_on).await;
    assert!(
        is_request(&next),
        "Jack has ended the turn: {:#?}",
        switched.shells()
    );
    approve(&mut switched.phone, 3, OTHER).await;
    // The interrupt ends the command that Jack waits for, and not those in the background.
    approve(&mut switched.phone, 4, INTERRUPTED).await;
    eventually("the last command", || {
        (switched.shells().len() == 4).then_some(())
    });
    assert_eq!(switched.phone.interrupts().await, accepted());
    let interrupted = |msg: &Value| msg["type"] == "result" && msg["stop_reason"] == "interrupted";
    switched.phone.until(1, interrupted).await;
    assert!(switched.runs("two.txt") == 0 && switched.runs("other.txt") < 2);

    // One line is of the command itself, and the loop has gone round more than once.
    eventually("the loop", || (rewriting.runs("two.txt") > 2).then_some(()));
    let shells = rewriting.shells();
    let loops = shells.iter().filter(|shell| shell.contains(LOOP)).count();
    assert_eq!((loops, shells.len()), (1, 3), "{shells:#?}");
    assert_eq!(rewriting.approved(), WAITS);

    eventually("the end of the other commands", || {
        (switched.runs("two.txt") > 0 && switched.runs("other.txt") > 1).then_some(())
    });
    assert_eq!((switched.runs("one.txt"), switched.runs("two.txt")), (1, 1));
    assert_eq!(switched.runs("other.txt"), 2);
    assert_eq!(switched.runs("three.txt"), 0);
    // As many shells as approved commands, and none of them is a loop.
    let shells = switched.shells();
    assert!(!shells.iter().any(|shell| shell.contains("while true")));
    assert_eq!(shells.len(), 4, "{shells:#?}");
    assert_eq!(switched.approved(), commands);
    switched.end();
    rewriting.end();
}

/// Side by side again. The runs in the session without the switch show when Jack had the time to run it again.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts a real Jack that takes a line"]
async fn real_bridge_one_yes_runs_a_command_once() {
    let commands = [SAME, SAME];
    let (switched, repeating) = tokio::join!(
        Switched::begin(POLL_BACKOFF, true, &commands, 2),
        Switched::begin(POLL_BACKOFF, false, &commands, 2),
    );
    let (Some(mut switched), Some(mut repeating)) = (switched, repeating) else {
        return;
    };
    switched.phone.until_turns(1).await;
    assert_eq!(switched.runs("runs.txt"), 2);
    // Jack gives up only after a minute, and then the turn ends.
    eventually("more runs", || {
        (repeating.runs("runs.txt") > 4).then_some(())
    });
    assert_eq!(repeating.approved(), commands);
    repeating.phone.until_turns(1).await;
    assert_eq!(switched.runs("runs.txt"), 2);
    assert_eq!(switched.approved(), commands);
    switched.end();
    repeating.end();
}

/// A command in the background ends, and Jack goes on by itself. This Jack refuses an interrupt then.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts a real Jack that takes a line"]
async fn real_bridge_an_interrupt_in_jacks_own_turn_says_what_happened() {
    let input = json!({ "command": "sleep 2", "description": "Wait", "run_in_background": true });
    let script = vec![Some(("Bash", input)), None, run("touch own.txt"), None];
    let Some((setup, key, session)) = real(script).await else {
        return;
    };
    let mut phone = Phone::follow_as(&setup, &key, &session).await;
    phone.says("Try it").await;
    let command = phone.request(1).await;
    assert_eq!(phone.decides(&command, "allow").await, accepted());
    let request = phone.request(2).await;
    assert_eq!(request["input"]["command"], "touch own.txt");
    let kinds: Vec<_> = phone.frames.iter().rev().take(3).collect();
    assert_eq!(kinds[1]["msg"]["type"], "pilot_turn_started", "{kinds:?}");
    assert_eq!(kinds[2]["msg"]["type"], "result", "{kinds:?}");

    let refused = phone.interrupts().await;
    assert_eq!(refused["code"], "cannot_interrupt", "{refused}");
    let why = refused["message"].as_str().unwrap();
    assert!(why.starts_with("Jack did not take this stop."), "{why}");
    assert!(why.contains("The open request was denied."), "{why}");
    let end = phone.resolved(&request).await;
    assert_eq!(
        (&end["decision"], &end["by"]),
        (&json!("deny"), &json!("Phone 1"))
    );
    phone.until_turns(2).await;
    assert!(!setup.root.join("alex/shop-api/own.txt").exists());
    // And nothing runs now.
    assert_eq!(phone.interrupts().await, accepted());
    println!("a real session ran");
}
