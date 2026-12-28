//! Requests that wait for a person, where a test needs the clock, the files or the parts themselves.
//! `tests/approvals.rs` has what a client sees.

use std::os::unix::fs::symlink;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};

use jack_pilot_proto::wire::{resolved_by, AgentFrame, Decision, PendingRequest};
use serde_json::{json, Value};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::UnixStream;

use super::approvals::{belongs_to_git, check, Reply, MAX_OPEN};
use super::tests::{again, frames, turn_is_over, within, Setup, CHILD_DIR, TIMES};
use super::{Error, ErrorKind, Session};
use crate::devices::Device;
use crate::jack::bridge::id_of;
use crate::state::tests::private_tempdir;

/// How far the clock of this process is ahead, in nanoseconds.
static AHEAD: AtomicU64 = AtomicU64::new(0);

/// Takes the place of the system's function in this test program, for `Instant` and so for every timer. The
/// clock is the right one until a test moves it, which only happens in a process of its own.
#[no_mangle]
extern "C" fn clock_gettime(clock: libc::clockid_t, to: *mut libc::timespec) -> libc::c_int {
    extern "C" {
        fn clock_gettime_nsec_np(clock: libc::clockid_t) -> u64;
    }
    // SAFETY: it takes any number for a clock, and says 0 to one that it does not know.
    let now = unsafe { clock_gettime_nsec_np(clock) };
    if now == 0 || to.is_null() {
        return -1;
    }
    let now = now + AHEAD.load(Ordering::SeqCst);
    let time = libc::timespec {
        tv_sec: (now / 1_000_000_000) as libc::time_t,
        tv_nsec: (now % 1_000_000_000) as libc::c_long,
    };
    // SAFETY: the caller gives a valid place, as for the system's function.
    unsafe { to.write(time) };
    0
}

const HOUR: Duration = Duration::from_secs(60 * 60);

fn device(name: &str) -> Device {
    let key = jack_pilot_proto::Identity::generate().unwrap();
    Device::new(key.fingerprint, name.into(), "alex".into())
}

fn open(session: &Session) -> Vec<PendingRequest> {
    session.follow(0).unwrap().0.open
}

async fn next_request(session: &Session) -> PendingRequest {
    within(async {
        loop {
            if let Some(request) = open(session).pop() {
                return request;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
}

async fn decide(
    session: &Session,
    request: &PendingRequest,
    decision: Decision,
) -> Result<(), Error> {
    let (id, reply) = (id_of(request).to_string(), Reply::Decision(decision));
    within(session.answer(id, reply, device("Phone 1"), || true)).await
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "only a part of the test after this one"]
async fn approvals_a_day_for_the_next_test() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    // With this clock, what the runtime does at its end can wait for ever.
    let show = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |why| {
        show(why);
        std::process::exit(1);
    }));
    let script = json!([[{ "ask": "touch new.txt" }, { "say": "done" }]]);
    let setup = Setup::in_folder(dir.as_ref(), script, TIMES);
    let session = setup.start().await;
    setup.prompt(&session, "go").await.unwrap();
    let request = next_request(&session).await;
    let before = frames(&session).1;

    // Something else that waits shows that the timers have seen the day go by.
    let canary = tokio::spawn(tokio::time::sleep(23 * HOUR));
    tokio::time::sleep(Duration::from_millis(50)).await;
    assert!(!canary.is_finished());
    let start = Instant::now();
    let (mut to, mut from) = UnixStream::pair().unwrap();
    for hour in 1..=24 {
        AHEAD.store((hour * HOUR).as_nanos() as u64, Ordering::SeqCst);
        // The runtime sleeps for as long as it found out before the clock moved. Something to read wakes it up,
        // and then it looks at the clock again.
        to.write_all(b"x").await.unwrap();
        assert_eq!(from.read(&mut [0; 8]).await.unwrap(), 1);
        // Whoever waited for this hour gets a turn.
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(start.elapsed() >= 24 * HOUR);
    canary.await.unwrap();
    tokio::time::sleep(Duration::from_millis(500)).await;

    assert_eq!(open(&session), std::slice::from_ref(&request));
    assert_eq!(frames(&session).1, before);
    assert!(!setup.root.join("answers").exists(), "Jack got something");
    decide(&session, &request, Decision::Allow).await.unwrap();
    within(turn_is_over(&session)).await;
    let all = frames(&session).1;
    let result = all.iter().find(|m| m["msg"]["type"] == "tool_result");
    assert_eq!(result.unwrap()["msg"]["output"], "allowed");
    setup.stop(&session).await.unwrap();
    println!("a day went by");
}

/// Nobody is connected, and no limit of the daemon's or of Jack's answers for them. In a process of its own,
/// because the clock is the same for all of it.
#[test]
fn approvals_a_request_waits_24_hours_without_clients() {
    let dir = private_tempdir();
    let name = "session::approvals_tests::approvals_a_day_for_the_next_test";
    let out = again(name, dir.path()).output().unwrap();
    let said = [out.stdout, out.stderr].map(|s| String::from_utf8_lossy(&s).into_owned());
    assert!(out.status.success(), "{}{}", said[0], said[1]);
    assert!(said[0].contains("a day went by"), "{}", said[0]);
}

/// The device was removed while the disk took its time.
#[tokio::test(flavor = "multi_thread")]
async fn approvals_a_device_that_is_removed_meanwhile_does_not_count() {
    let script = json!([[{ "ask": "touch new.txt" }, { "say": "done" }]]);
    let setup = Setup::new(script, TIMES);
    let session = setup.start().await;
    setup.prompt(&session, "go").await.unwrap();
    let request = next_request(&session).await;
    let id = id_of(&request).to_string();
    // The first look is before the entry, the second one after it.
    let looks = Arc::new(AtomicU64::new(0));
    let is_paired = {
        let looks = looks.clone();
        move || looks.fetch_add(1, Ordering::SeqCst) == 0
    };
    let reply = Reply::Decision(Decision::Allow);
    let refused = within(session.answer(id, reply, device("Phone 1"), is_paired)).await;
    assert_eq!(refused.unwrap_err().kind, ErrorKind::NotPending);
    assert_eq!(looks.load(Ordering::SeqCst), 2);
    assert_eq!(open(&session).len(), 1);
    assert!(!setup.root.join("answers").exists(), "Jack got something");
    let log = std::fs::read_to_string(setup.root.join("state/audit.log")).unwrap();
    let last: Value = serde_json::from_str(log.lines().last().unwrap()).unwrap();
    assert_eq!(last["action"], "answer_failed");

    // Another one can still answer.
    decide(&session, &request, Decision::Deny).await.unwrap();
    within(turn_is_over(&session)).await;
    setup.stop(&session).await.unwrap();
}

/// What a crash leaves: the log says that a request is open, and nobody waits for it.
#[tokio::test(flavor = "multi_thread")]
async fn approvals_a_request_without_an_end_is_closed_at_the_next_start() {
    let script = json!([[{ "ask": "touch new.txt" }, { "say": "done" }]]);
    let mut setup = Setup::new(script, TIMES);
    let session = setup.start().await;
    setup.prompt(&session, "go").await.unwrap();
    let request = next_request(&session).await;
    let folder = setup.root.join("state/sessions");
    let log = folder.join(session.id().to_string());
    let file = std::fs::read_dir(&log).unwrap().map(|f| f.unwrap().path());
    let file = file
        .into_iter()
        .find(|f| f.extension() == Some("log".as_ref()));
    let file = file.unwrap();
    // As it is in the middle of the request.
    let left = std::fs::read(&file).unwrap();
    setup.stop(&session).await.unwrap();
    let (dir, root) = (setup._dir.take(), setup.root.clone());
    // With them goes the lock on the state folder.
    drop((session, setup));

    std::fs::write(&file, left).unwrap();
    let mut setup = Setup::again(&root, TIMES);
    setup._dir = dir;
    let session = setup.manager.list().remove(0);
    assert_eq!(open(&session), []);
    let all = frames(&session).1;
    let end = all.iter().find(|m| m["type"] == "permission_resolved");
    let end = end.expect("the request has no end");
    assert_eq!(end["request_id"], id_of(&request));
    assert_eq!(
        (&end["decision"], &end["by"]),
        (&json!("deny"), &json!(resolved_by::DAEMON))
    );
    let _: AgentFrame = serde_json::from_value(end.clone()).unwrap();
}

/// Jack can ask several things at once, and a client that connects gets all of them in one message.
#[test]
fn approvals_only_what_can_be_shown_waits() {
    let request = |input: Value| {
        let request = json!({
            "type": "permission_request", "request_id": "r-1", "tool": "Bash", "input": input,
            "reason": "It has to ask.", "timeout_ms": 120_000, "seq": 1, "ts": 1,
        });
        serde_json::from_value::<PendingRequest>(request).unwrap()
    };
    let small = request(json!({ "command": "touch new.txt" }));
    let (bytes, refused) = check(&small, 0);
    assert_eq!(refused, None);
    assert_eq!(bytes, serde_json::to_string(&small).unwrap().len());
    assert_eq!(check(&small, MAX_OPEN - bytes).1, None);
    let too_much = Some("too much waits for an answer already");
    assert_eq!(check(&small, MAX_OPEN - bytes + 1).1, too_much);

    let deep = (0..120).fold(json!("touch new.txt"), |inner, _| json!([inner]));
    let too_deep = Some("it is nested too deep to be shown");
    assert_eq!(check(&request(deep), 0).1, too_deep);
}

/// The guard knows only the folders that are named `.git`.
#[test]
fn approvals_find_what_belongs_to_git() {
    let dir = private_tempdir();
    let root = dir.path().canonicalize().unwrap();
    for folder in [
        "shop.store/objects",
        "shop.store/refs",
        "docs/objects",
        "docs/refs",
    ] {
        std::fs::create_dir_all(root.join(folder)).unwrap();
    }
    std::fs::write(root.join("shop.store/HEAD"), "ref: refs/heads/main\n").unwrap();
    symlink("shop.store", root.join("link")).unwrap();
    symlink("../shop.store/hooks/new", root.join("docs/there-not-yet")).unwrap();
    symlink("around", root.join("around")).unwrap();
    let belongs = |path: &str| belongs_to_git(&root.join(path));
    for (path, expected) in [
        ("shop.store/config", Some(true)),
        ("shop.store/hooks/pre-commit", Some(true)),
        ("shop.store/new/folder/file", Some(true)),
        ("link/config", Some(true)),
        ("docs/../shop.store/config", Some(true)),
        ("docs/there-not-yet", Some(true)),
        ("docs/notes.txt", Some(false)),
        ("new/folder/notes.txt", Some(false)),
        ("around/notes.txt", None),
    ] {
        assert_eq!(belongs(path), expected, "{path}");
    }
    assert_eq!(belongs_to_git(Path::new("shop.store/config")), None);
}
