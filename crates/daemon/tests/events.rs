//! What a phone hears about sessions that it does not follow: the real daemon and real connections, with a
//! stand-in for Jack.
//!
//! That something makes no event is shown by the next one that does: events come in their order.

mod common;

use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use std::time::Duration;

use common::phone::{accepted, Phone};
use common::*;
use jack_pilot_proto::Identity;
use serde_json::{json, Value};

const PHONES: [&str; 2] = ["Phone 1", "Phone 2"];

/// A daemon with this script, and two paired devices.
async fn paired(script: Value) -> (Setup, Vec<Identity>) {
    let mut setup = Setup::new(script).await;
    let keys = setup.trust(&PHONES);
    (setup, keys)
}

async fn begin(setup: &Setup, key: &Identity, name: &str) -> (String, Phone) {
    let start = json!({ "op": "start_session", "project": "shop-api", "name": name });
    let started = Phone::control(setup, key).await.requests(start).await;
    let id = started["session"]["session"].as_str();
    let id = id.unwrap_or_else(|| panic!("{started}")).to_string();
    let phone = Phone::follow_as(setup, key, &id).await;
    (id, phone)
}

async fn control(setup: &Setup, key: &Identity, op: &str, session: &str) {
    let request = json!({ "op": op, "session": session });
    let done = Phone::control(setup, key).await.requests(request).await;
    assert_ne!(done["result"], "error", "{done}");
}

/// Waits until the daemon has resumed the session, and follows it.
async fn resumed(setup: &Setup, key: &Identity, session: &str) -> Phone {
    let mut control = Phone::control(setup, key).await;
    loop {
        let list = control.requests(json!({ "op": "list_sessions" })).await;
        let all = list["sessions"].as_array().unwrap();
        let ours = all.iter().find(|s| s["session"] == session).unwrap();
        if ours["running"] == true {
            return Phone::follow_as(setup, key, session).await;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

fn id(event: &Value) -> u64 {
    event["id"].as_u64().unwrap()
}

/// The message that the event wants to be opened.
fn opened(setup: &Setup, event: &Value) -> Value {
    let log = setup.log(event["session"].as_str().unwrap());
    let found = log.into_iter().find(|m| m["seq"] == event["seq"]);
    found.unwrap_or_else(|| panic!("no such message: {event}"))
}

/// The next event is this one, of this session, and new.
async fn expect(control: &mut Phone, setup: &Setup, session: &str, kind: &str, at: &str) -> Value {
    let event = control.attention().await;
    let message = opened(setup, &event);
    let is = message["msg"]["type"].as_str().or(message["type"].as_str());
    assert_eq!(
        (event["kind"].as_str(), is),
        (Some(kind), Some(at)),
        "{event}"
    );
    assert_eq!(event["session"], session, "{event}");
    assert_eq!(event["handled"], false, "{event}");
    event
}

/// The next event is this one again, and says only that it is handled.
async fn expect_handled(control: &mut Phone, event: &Value) {
    let mut handled = event.clone();
    handled["handled"] = true.into();
    assert_eq!(control.attention().await, handled);
}

/// Ends the daemon as the Mac does, and waits until it is gone.
fn end_daemon(setup: &Setup) {
    let command = format!("run --state {}", setup.root.join("state").display());
    let found = Command::new("/usr/bin/pgrep")
        .args(["-f", &command])
        .output();
    let found = String::from_utf8(found.unwrap().stdout).unwrap();
    let pid: u32 = found.trim().parse().expect("not one daemon");
    let same = started(pid).unwrap();
    // SAFETY: only sends a signal.
    assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGTERM) }, 0);
    eventually("the end of the daemon", || {
        (started(pid) != Some(same)).then_some(())
    });
}

fn stopped(message: &Value) -> bool {
    message["msg"]["type"] == "pilot_session_stopped"
}

fn turn_lost(message: &Value) -> bool {
    message["msg"]["type"] == "pilot_turn_lost"
}

#[tokio::test(flavor = "multi_thread")]
async fn events_cover_done_problem_and_question() {
    let gap = json!({ "subtype": "evidence_gap", "is_error": true, "result": "It works" });
    let script = json!({
        "first": [
            [{ "say": "Hello" }],
            [{ "background": "One more thing" }],
            [{ "result": gap }],
            [{ "ask": "touch a.txt" }],
            [{ "question": "Which one?" }],
            [{ "exit": 1 }],
        ],
        "resumed": [[{ "say": "I am back" }, { "wait": "never" }]],
    });
    let (mut setup, keys) = paired(script).await;
    let mut news = Phone::control(&setup, &keys[1]).await;
    let (session, mut phone) = begin(&setup, &keys[0], "login-fix").await;
    let mut all = Vec::new();

    phone.says("Say hello").await;
    all.push(expect(&mut news, &setup, &session, "done", "result").await);
    // Work in the background ends with a result of its own.
    phone.says("And more").await;
    for _ in 0..2 {
        all.push(expect(&mut news, &setup, &session, "done", "result").await);
    }
    phone.says("Prove it").await;
    all.push(expect(&mut news, &setup, &session, "problem", "result").await);

    phone.says("Make a file").await;
    let asked = expect(
        &mut news,
        &setup,
        &session,
        "question",
        "permission_request",
    )
    .await;
    let request = phone.request(1).await;
    assert_eq!(request["seq"], asked["seq"]);
    assert_eq!(phone.decides(&request, "allow").await, accepted());
    expect_handled(&mut news, &asked).await;
    all.push(asked);
    all.push(expect(&mut news, &setup, &session, "done", "result").await);

    phone.says("Ask me").await;
    let asked = expect(&mut news, &setup, &session, "question", "question_request").await;
    let request = phone.request(2).await;
    assert_eq!(phone.chooses(&request, None).await, accepted());
    expect_handled(&mut news, &asked).await;
    all.push(asked);
    all.push(expect(&mut news, &setup, &session, "done", "result").await);

    // Jack ends by itself, in the middle of a turn.
    phone.says("Fall over").await;
    all.push(expect(&mut news, &setup, &session, "problem", "pilot_turn_lost").await);
    setup.until_logged(&session, 1, "the end", stopped);

    // The daemon is killed in the middle of a turn, so the next one finds that it is lost.
    control(&setup, &keys[0], "resume_session", &session).await;
    let mut phone = Phone::follow_as(&setup, &keys[0], &session).await;
    phone.says("Go on").await;
    phone.until_said("I am back").await;
    setup.start_daemon();
    let mut news = Phone::control_after(&setup, &keys[1], all.last().map(id)).await;
    all.push(expect(&mut news, &setup, &session, "problem", "pilot_turn_lost").await);

    assert!(all.iter().map(id).is_sorted_by(|a, b| a < b), "{all:?}");
    assert!(all.iter().all(|event| event["name"] == "login-fix"));
    let seqs = all.iter().map(|event| event["seq"].as_u64().unwrap());
    assert!(seqs.is_sorted_by(|a, b| a < b), "{all:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn events_none_for_an_interrupted_turn() {
    let script = json!({
        "first": [
            [{ "say": "Working" }, { "wait": "one" }, { "say": "Never said" }],
            [{ "say": "Hello" }],
            [{ "say": "Working again" }, { "wait": "never" }],
        ],
        "resumed": [[{ "say": "Hello again" }]],
    });
    let (mut setup, keys) = paired(script).await;
    let mut news = Phone::control(&setup, &keys[1]).await;
    let (session, mut phone) = begin(&setup, &keys[0], "login-fix").await;

    phone.says("Work").await;
    phone.until_said("Working").await;
    assert_eq!(phone.interrupts().await, accepted());
    setup.let_go("one");
    phone.until_turns(1).await;
    let result = phone
        .until_frames(1, |f| f["msg"]["type"] == "result")
        .await;
    assert_eq!(result["msg"]["is_error"], true, "{result}");
    phone.says("Say hello").await;
    let event = expect(&mut news, &setup, &session, "done", "result").await;
    assert!(event["seq"].as_u64() > result["seq"].as_u64());

    // Nor if a person stops the session, although Jack ends that turn with an error.
    phone.says("Work again").await;
    phone.until_said("Working again").await;
    control(&setup, &keys[0], "stop_session", &session).await;
    setup.until_logged(&session, 1, "the end", stopped);
    std::fs::remove_file(setup.root.join("bin/one")).unwrap();
    let (session, mut phone) = begin(&setup, &keys[0], "cart-page").await;
    phone.says("Work").await;
    phone.until_said("Working").await;

    // Nor if somebody ends the daemon: the next one finds the lost turn, and it is no news.
    end_daemon(&setup);
    setup.start_daemon();
    setup.until_logged(&session, 1, "a lost turn", turn_lost);
    let mut news = Phone::control_after(&setup, &keys[1], Some(id(&event))).await;
    let mut phone = resumed(&setup, &keys[0], &session).await;
    phone.says("Say hello").await;
    let next = expect(&mut news, &setup, &session, "done", "result").await;
    let lost = setup.log(&session).into_iter().find(turn_lost).unwrap();
    assert!(next["seq"].as_u64() > lost["seq"].as_u64());
}

#[tokio::test(flavor = "multi_thread")]
async fn events_a_reconnect_catches_up_without_repeats() {
    let turn = json!([{ "say": "Hello" }]);
    let ask = json!([{ "ask": "touch a.txt" }]);
    let script = json!({
        "first": [turn, turn, turn, turn, ask, ask],
        "resumed": [turn, turn],
    });
    let (mut setup, keys) = paired(script).await;
    let mut news = Phone::control(&setup, &keys[1]).await;
    let mut always = Phone::control(&setup, &keys[0]).await;
    let (session, mut phone) = begin(&setup, &keys[0], "login-fix").await;
    let mut seen = Vec::new();

    phone.says("1").await;
    let first = expect(&mut news, &setup, &session, "done", "result").await;
    seen.push(always.attention().await);
    assert_eq!(seen[0], first);
    drop(news);
    for prompt in ["2", "3"] {
        phone.says(prompt).await;
        seen.push(always.attention().await);
    }

    // First what it missed, then what is new.
    let mut news = Phone::control_after(&setup, &keys[1], Some(id(&first))).await;
    let mut fresh = Phone::control(&setup, &keys[1]).await;
    for missed in &seen[1..] {
        assert_eq!(news.attention().await, *missed);
    }
    phone.says("4").await;
    seen.push(always.attention().await);
    assert_eq!(news.attention().await, seen[3]);
    // Without a last event there is nothing old.
    assert_eq!(fresh.attention().await, seen[3]);
    drop(fresh);

    // A question that was answered meanwhile comes as handled, whether the client knows it or not.
    phone.says("5").await;
    let asked = always.attention().await;
    assert_eq!(news.attention().await, asked);
    drop(news);
    let request = phone.request(1).await;
    assert_eq!(phone.decides(&request, "deny").await, accepted());
    expect_handled(&mut always, &asked).await;
    let done = always.attention().await;
    for last in [id(&asked), id(&seen[3])] {
        let mut news = Phone::control_after(&setup, &keys[1], Some(last)).await;
        expect_handled(&mut news, &asked).await;
        assert_eq!(news.attention().await, done);
    }

    // The daemon is killed while a question is open. After that nobody can answer it.
    phone.says("6").await;
    let open = always.attention().await;
    assert_eq!(open["kind"], "question");
    setup.start_daemon();
    let mut news = Phone::control_after(&setup, &keys[1], Some(id(&done))).await;
    expect_handled(&mut news, &open).await;
    let lost = expect(&mut news, &setup, &session, "problem", "pilot_turn_lost").await;
    assert!(id(&lost) > id(&open), "{lost}");

    // Whoever has the newest gets only what comes, and whoever has one of another list gets all.
    let mut newest = Phone::control_after(&setup, &keys[1], Some(id(&lost))).await;
    let mut lost_track = Phone::control_after(&setup, &keys[0], Some(7)).await;
    let mut phone = resumed(&setup, &keys[0], &session).await;
    phone.says("7").await;
    let last = expect(&mut newest, &setup, &session, "done", "result").await;
    assert!(id(&last) > id(&lost), "{last}");
    assert_eq!(news.attention().await, last);
    let [asked, open] = [asked, open].map(|mut event| {
        event["handled"] = true.into();
        event
    });
    for event in seen.iter().chain([&asked, &done, &open, &lost, &last]) {
        assert_eq!(lost_track.attention().await, *event);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn events_an_answered_question_is_handled() {
    let ask = json!([{ "ask": "touch a.txt" }]);
    let question = json!([{ "question": "Which one?" }]);
    let (setup, keys) = paired(json!([ask, question, ask, ask])).await;
    let mut news = [
        Phone::control(&setup, &keys[0]).await,
        Phone::control(&setup, &keys[1]).await,
    ];
    let (session, mut phone) = begin(&setup, &keys[0], "login-fix").await;
    for round in 1..=4 {
        phone.says("Ask me").await;
        let mut asked = Vec::new();
        for news in &mut news {
            let event = news.attention().await;
            assert_eq!(event["kind"], "question", "{event}");
            assert_eq!(event["handled"], false, "{event}");
            asked.push(event);
        }
        assert_eq!(asked[0], asked[1]);
        let request = phone.request(round).await;
        match round {
            1 => assert_eq!(phone.decides(&request, "allow").await, accepted()),
            2 => {
                let answer = json!({ "q0": ["Yes"] });
                assert_eq!(phone.chooses(&request, Some(answer)).await, accepted());
            }
            // Nobody answers these two, and still nobody can answer them any more.
            3 => assert_eq!(phone.interrupts().await, accepted()),
            _ => control(&setup, &keys[0], "stop_session", &session).await,
        }
        for news in &mut news {
            expect_handled(news, &asked[0]).await;
            if round < 3 {
                expect(news, &setup, &session, "done", "result").await;
            }
        }
        if round < 4 {
            phone.until_turns(round).await;
        }
    }
}

/// A question can wait for days, while other sessions go on.
#[tokio::test(flavor = "multi_thread")]
async fn events_an_old_question_is_still_handled() {
    /// More than the daemon keeps.
    const NEWER: usize = 120;
    let result = json!({ "type": "result", "subtype": "success", "is_error": false, "result": "" });
    let many = vec![json!({ "raw": result.to_string() }); NEWER];
    let (setup, keys) = paired(json!([[{ "ask": "touch a.txt" }], many])).await;
    let mut news = Phone::control(&setup, &keys[1]).await;
    let (session, mut phone) = begin(&setup, &keys[0], "login-fix").await;
    phone.says("Make a file").await;
    let asked = expect(
        &mut news,
        &setup,
        &session,
        "question",
        "permission_request",
    )
    .await;
    let old = phone.request(1).await;

    let (other, mut busy) = begin(&setup, &keys[0], "cart-page").await;
    busy.says("Make a file").await;
    let event = expect(&mut news, &setup, &other, "question", "permission_request").await;
    let request = busy.request(1).await;
    assert_eq!(busy.decides(&request, "allow").await, accepted());
    expect_handled(&mut news, &event).await;
    busy.says("Go on").await;
    let is_result = |frame: &Value| frame["msg"]["type"] == "result";
    let last = busy.until_frames(NEWER + 2, is_result).await;
    // They come all at once here, so the oldest can be gone before anybody has looked.
    while news.attention().await["seq"] != last["seq"] {}

    assert_eq!(phone.decides(&old, "allow").await, accepted());
    expect_handled(&mut news, &asked).await;
    let mut away = Phone::control_after(&setup, &keys[1], Some(id(&asked))).await;
    expect_handled(&mut away, &asked).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn events_hold_nothing_but_the_name() {
    const COMMAND: &str = "touch secret-command.txt";
    let texts = [
        "secret-prompt",
        "secret-command",
        "secret-question",
        "secret-option",
        "secret-answer",
        "secret-result",
        "secret-error",
        // The project and its folder.
        "shop-api",
        "alex",
    ];
    let failed = json!({ "subtype": "error", "is_error": true, "result": "secret-error" });
    let script = json!([
        [{ "say": "secret-answer" }, { "result": { "result": "secret-result" } }],
        [{ "ask": COMMAND }],
        [{ "questions": [["secret-question", false, ["secret-option", "No"]]] }],
        [{ "result": failed }],
        [{ "exit": 1 }],
    ]);
    let (setup, keys) = paired(script).await;
    let mut news = Phone::control(&setup, &keys[1]).await;
    let (session, mut phone) = begin(&setup, &keys[0], "login-fix").await;
    let mut events = Vec::new();
    for turn in 1..=5 {
        phone.says("secret-prompt").await;
        if let 2 | 3 = turn {
            events.push(news.attention().await);
            let request = phone.request(turn - 1).await;
            let answered = match turn {
                2 => phone.decides(&request, "allow").await,
                _ => {
                    let answer = json!({ "q0": ["secret-option"] });
                    phone.chooses(&request, Some(answer)).await
                }
            };
            assert_eq!(answered, accepted());
            events.push(news.attention().await);
        }
        events.push(news.attention().await);
    }
    setup.until_logged(&session, 1, "the end", stopped);
    // All of them were there to be found.
    let log = json!(setup.log(&session)).to_string();
    for text in &texts[..6] {
        assert!(log.contains(text), "{text} is not in the session");
    }

    let kinds: Vec<_> = events.iter().map(|e| e["kind"].as_str().unwrap()).collect();
    let [done, question, problem] = ["done", "question", "problem"];
    let all = [
        done, question, question, done, question, question, done, problem, problem,
    ];
    assert_eq!(kinds, all);
    for event in &events {
        let mut fields: Vec<_> = event.as_object().unwrap().keys().collect();
        fields.sort();
        let known = [
            "event", "handled", "id", "kind", "name", "seq", "session", "ts",
        ];
        assert_eq!(fields, known);
        assert_eq!(event["name"], "login-fix");
    }

    // Each event was on the disk before it was sent.
    let file = setup.root.join("state/events.json");
    let mode = file.metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    let kept = std::fs::read_to_string(file).unwrap();
    assert!(kept.contains("login-fix") && kept.contains(&session));
    let sent = json!(events).to_string();
    let log = setup.daemon_log();
    for text in &texts[..7] {
        assert!(!log.contains(text), "{text} is in the daemon's log");
    }
    for text in texts {
        assert!(!sent.contains(text), "{text} was sent");
        assert!(!kept.contains(text), "{text} is in the file");
    }
}
