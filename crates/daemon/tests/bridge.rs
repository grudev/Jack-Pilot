//! The private line between a session and its Jack, as a person sees it: the real daemon and the real
//! terminal client with a stand-in for Jack. What needs the process or its open files is in
//! `src/session/bridge_tests.rs`.

mod common;

use common::phone::{accepted, Phone};
use common::*;
use serde_json::{json, Value};

/// What a session has in the log of the daemon, without what the daemon itself added and without the requests:
/// the text of Jack's answers, what it wanted to do, what became of that, and the ends of its turns.
fn told(setup: &Setup, session: &str) -> Vec<String> {
    let tell = |frame: Value| {
        let msg = &frame["msg"];
        let content = &msg["message"]["content"][0];
        let text = |value: &Value| value.as_str().unwrap_or_default().to_string();
        match text(&msg["type"]).as_str() {
            "system" => Some("init".into()),
            "assistant" if content["type"] == "text" => Some(text(&content["text"])),
            "assistant" => Some(format!("wants {}", text(&content["name"]))),
            "tool_result" => Some(text(&msg["output"])),
            "result" => Some(format!("end: {}", text(&msg["result"]))),
            own if own.starts_with("pilot_") => None,
            other => panic!("{other}: {msg}"),
        }
    };
    let log = setup.log(session).into_iter();
    log.filter(|frame| frame["type"] == "frame")
        .filter_map(tell)
        .collect()
}

/// Gives Jack prompts, one after the other, and waits for the end of each turn.
fn turns(setup: &Setup, session: &str, count: usize) {
    let mut chat = setup.chat(session);
    let is_end = |frame: &Value| frame["msg"]["type"] == "result";
    for turn in 0..count {
        let before = setup.log(session).iter().filter(|m| is_end(m)).count();
        chat.types(&format!("Go on {turn}"));
        setup.until_logged(session, before + 1, "the end of a turn", is_end);
    }
}

/// The Jacks that the stand-in wrote down in this file.
fn jacks(setup: &Setup, file: &str) -> Vec<Value> {
    let text = std::fs::read_to_string(setup.root.join("bin").join(file)).unwrap_or_default();
    let jacks = text.lines().map(|line| serde_json::from_str(line).unwrap());
    jacks.collect()
}

fn args(jack: &Value) -> Vec<&str> {
    let args = jack["args"].as_array().unwrap().iter();
    args.map(|arg| arg.as_str().unwrap()).collect()
}

const ENDED: &str = "the private line to the Jack of session ";
/// By the device.
const DENIED: &str = "denied by device Test terminal";
const UNANSWERED: &str = "the permission prompt went unanswered";

#[tokio::test(flavor = "multi_thread")]
async fn bridge_each_message_is_in_the_log_once_and_in_order() {
    let alone = json!({ "type": "assistant", "message": {
        "role": "assistant", "content": [{ "type": "text", "text": "only on the line" }],
    } });
    let alone = json!({ "type": "frame", "seq": 1000, "ts": 1, "msg": alone });
    let many: Vec<_> = (0..200)
        .map(|n| json!({ "say": format!("part {n}") }))
        .collect();
    let mut first = vec![json!({ "say": "one" })];
    first.extend(many);
    first.push(json!({ "ask": "touch new.txt" }));
    first.push(json!({ "question": "Which one?" }));
    first.push(json!({ "say": "two" }));
    let script = json!([first, [{ "line": alone.to_string() }, { "say": "three" }]]);
    let mut setup = Setup::new(script).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut phone = Phone::follow(&setup, &session).await;
    phone.says("Go on").await;
    let command = phone.request(1).await;
    assert_eq!(phone.decides(&command, "deny").await, accepted());
    let question = phone.request(2).await;
    assert_eq!(phone.chooses(&question, None).await, accepted());
    phone.until_turns(1).await;
    phone.says("Go on").await;
    phone.until_turns(2).await;

    let mut expected: Vec<String> = vec!["init".into(), "one".into()];
    expected.extend((0..200).map(|n| format!("part {n}")));
    let rest = [
        "wants Bash",
        DENIED,
        "wants AskUserQuestion",
        "The user declined to answer the questions.",
        "two",
        "end: turn 1",
        "init",
        // So the line is where they come from.
        "only on the line",
        "three",
        "end: turn 2",
    ];
    expected.extend(rest.map(String::from));
    assert_eq!(told(&setup, &session), expected);
    let numbers = setup.log(&session).into_iter().map(|m| m["seq"].as_u64());
    assert!(numbers.eq((1..=setup.log(&session).len() as u64).map(Some)));
    assert!(!setup.daemon_log().contains("private line"));
}

#[tokio::test(flavor = "multi_thread")]
async fn bridge_another_protocol_is_refused() {
    for (proto, version) in [(json!(2), "version 2"), (json!("1"), "an unknown version")] {
        let script = json!({ "first": [], "resumed": [], "proto": proto });
        let mut setup = Setup::new(script).await;
        setup.pair();
        let mut start = setup.client(&["--json", "start", "shop-api"]);
        assert_ne!(start.end(), 0);
        let said = [&start.said, &start.errors].map(text).concat();
        let expected = "This version of Jack isn't supported yet: jack 1.2.3";
        assert!(said.contains(expected), "{said}");
        // The person at the Mac finds out why.
        let log = setup.daemon_log();
        let why = format!("it speaks {version} on its private line, and the daemon only version 1");
        assert!(log.contains(&why), "{log}");

        let ran = jacks(&setup, "started");
        assert_eq!(ran.len(), 1);
        let pid = ran[0]["pid"].as_u64().unwrap().try_into().unwrap();
        assert_eq!(started(pid), None, "it still runs");
        assert_eq!(setup.received(), [""; 0]);
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn bridge_an_old_jack_still_chats() {
    // The second one says something that nobody expects.
    for (bridge, notes) in [(json!(false), 0), (json!("out of luck"), 1)] {
        let turn = json!([{ "ask": "touch new.txt" }, { "say": "done" }]);
        let script = json!({ "first": [turn], "resumed": [], "bridge": bridge });
        let mut setup = Setup::new(script).await;
        setup.pair();
        let session = setup.start_session("login-fix");
        turns(&setup, &session, 2);
        let expected = [
            "init",
            "wants Bash",
            // Its own answer, because it has nobody to ask.
            "the permission prompt has no viewer attached; denied",
            "done",
            "end: turn 1",
            "init",
            "You said: Go on 1",
            "end: turn 2",
        ];
        assert_eq!(told(&setup, &session), expected);
        let ran = jacks(&setup, "started");
        assert_eq!(ran.len(), 1);
        assert!(!args(&ran[0]).contains(&"--bridge-fd"));
        assert_eq!(ran[0]["ask"], "Bash,Monitor,WatchOutput");
        let log = setup.daemon_log();
        let said = "Jack did not say whether it takes a private line, so it gets none";
        assert_eq!(log.matches(said).count(), notes, "{log}");
        assert_eq!(log.matches("out of luck").count(), notes, "{log}");
        assert!(!log.contains(ENDED), "{log}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn bridge_a_refused_flag_starts_once_more_with_the_same_rules() {
    let turn = json!([{ "ask": "touch new.txt" }]);
    let script = json!({ "first": [turn], "resumed": [], "bridge": "refused" });
    let mut setup = Setup::new(script).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    turns(&setup, &session, 1);
    let expected = [
        "init",
        "wants Bash",
        "the permission prompt has no viewer attached; denied",
        "end: turn 1",
    ];
    assert_eq!(told(&setup, &session), expected);

    let (refused, ran) = (jacks(&setup, "refused"), jacks(&setup, "started"));
    assert_eq!((refused.len(), ran.len()), (1, 1));
    assert_ne!(refused[0]["pid"], ran[0]["pid"]);
    let mut same = args(&refused[0]);
    let option = same.iter().position(|arg| *arg == "--bridge-fd").unwrap();
    same.drain(option..option + 2);
    assert_eq!(args(&ran[0]), same);
    // The guard and the rules, by name.
    for needed in ["--plugin-dir", "--permission-mode", "default"] {
        assert!(same.contains(&needed));
    }
    for jack in [&refused[0], &ran[0]] {
        assert_eq!(jack["ask"], "Bash,Monitor,WatchOutput");
    }
    let log = setup.daemon_log();
    let note = format!("the Jack of session {session} refused the private line");
    assert_eq!(log.matches(&note).count(), 1, "{log}");
    let begun = setup.log(&session).into_iter();
    let begun = begun.filter(|m| m["msg"]["type"] == "pilot_session_started");
    assert_eq!(begun.count(), 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn bridge_the_end_of_the_line_denies_and_the_session_goes_on() {
    let request = json!({ "type": "permission_request", "request_id": "p1" });
    // Jack ends it. Or the daemon does: after a line that is no JSON, and after a request that it cannot
    // read and so could never answer.
    for (end, why) in [
        (json!({ "hang_up": true }), "Jack has ended it"),
        (json!({ "line": "{\"type\":" }), "a line in it was damaged"),
        (
            json!({ "line": request.to_string() }),
            "a line in it was damaged",
        ),
    ] {
        let ask = json!({ "ask": "touch new.txt" });
        let script = json!([
            [ask, { "say": "one" }, end, ask, { "say": "two" }],
            [ask, { "say": "three" }],
        ]);
        let mut setup = Setup::new(script).await;
        setup.pair();
        let session = setup.start_session("login-fix");
        let mut phone = Phone::follow(&setup, &session).await;
        phone.says("Go on 0").await;
        let request = phone.request(1).await;
        assert_eq!(phone.decides(&request, "deny").await, accepted());
        for turn in 1..3 {
            phone.until_turns(turn).await;
            phone.says(&format!("Go on {turn}")).await;
        }
        phone.until_turns(3).await;
        let expected = [
            "init",
            "wants Bash",
            DENIED,
            "one",
            // From here on, there are messages only on standard output.
            "wants Bash",
            UNANSWERED,
            "two",
            "end: turn 1",
            "init",
            "wants Bash",
            UNANSWERED,
            "three",
            "end: turn 2",
            "init",
            "You said: Go on 2",
            "end: turn 3",
        ];
        assert_eq!(told(&setup, &session), expected);
        let note = format!("{ENDED}{session} has ended, and Jack runs on: {why}.");
        let log = eventually("the note about the line", || {
            Some(setup.daemon_log()).filter(|log| log.contains(&note))
        });
        assert_eq!(log.matches(ENDED).count(), 1, "{log}");
    }
}

fn cannot(why: &str) -> Value {
    json!({ "type": "error", "code": "busy", "message": why })
}

const NO_LINE: &str =
    "this Jack cannot be interrupted; stop the session, or wait for the end of the turn. \
     A command that still runs may go on after that";
const LINE_ENDED: &str = "Jack cannot be interrupted any more until the session is resumed";

/// Waits until Jack is done with so many interrupts, and returns what they did.
fn interrupts(setup: &Setup, count: usize) -> Vec<Value> {
    eventually(&format!("{count} interrupts at Jack"), || {
        let all = jacks(setup, "interrupts");
        (all.len() >= count).then_some(all)
    })
}

/// The entries about interrupts in the audit log.
fn audited(setup: &Setup) -> Vec<Value> {
    let log = std::fs::read_to_string(setup.root.join("state/audit.log")).unwrap();
    let entries = log.lines().map(|line| serde_json::from_str(line).unwrap());
    entries
        .filter(|entry: &Value| entry["action"] == "interrupt")
        .collect()
}

/// What each start of a Jack said about approvals, and each end of its line, in their order.
fn approvals(frames: &[Value]) -> Vec<Value> {
    let tell = |frame: &Value| match frame["msg"]["type"].as_str() {
        Some("pilot_session_started") => Some(frame["msg"]["approvals"].clone()),
        Some("pilot_approvals_lost") => Some("lost".into()),
        _ => None,
    };
    frames.iter().filter_map(tell).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn bridge_interrupt_stops_a_turn() {
    let turn = json!([{ "say": "begun" }, { "wait": "go" }, { "say": "never" }]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut phone = Phone::follow(&setup, &session).await;
    let mut other = Phone::follow(&setup, &session).await;
    phone.says("Fix the login").await;
    phone.until_said("begun").await;

    // Without an entry in the audit log, it does not happen.
    let link = setup.root.join("link");
    std::fs::hard_link(setup.root.join("state/audit.log"), &link).unwrap();
    let refused = cannot("the Mac cannot record this now, so it was not done");
    assert_eq!(phone.interrupts().await, refused);
    std::fs::remove_file(&link).unwrap();
    assert_eq!(audited(&setup), [Value::Null; 0]);

    let stop = phone.stops(&setup, 1).await;
    // Only one came to Jack.
    let stopped = json!({ "author": format!("device {DEVICE}"), "stopped": true });
    assert_eq!(interrupts(&setup, 1), [stopped]);
    setup.let_go("go");
    assert_eq!(phone.outcome(&stop).await, accepted());
    phone.until_turns(1).await;
    let result = &phone.frames.last().unwrap()["msg"];
    assert_eq!(result["stop_reason"], "interrupted", "{result}");

    let entries = audited(&setup);
    assert_eq!(entries.len(), 1);
    let named = json!({ "id": session, "name": "login-fix" });
    assert_eq!(entries[0]["session"], named);
    assert_eq!(entries[0]["who"]["device"]["name"], DEVICE);

    // The session goes on, and everybody has seen the same.
    phone.says("Go on").await;
    phone.until_turns(2).await;
    other.until_turns(2).await;
    let expected = [
        "init",
        "begun",
        "end: ",
        "init",
        "You said: Go on",
        "end: turn 2",
    ];
    assert_eq!(told(&setup, &session), expected);
    assert_eq!(phone.frames, setup.log(&session));
    assert_eq!(other.frames, phone.frames);
}

#[tokio::test(flavor = "multi_thread")]
async fn bridge_interrupt_without_a_turn_is_accepted() {
    let turn = json!([{ "say": "begun" }, { "wait": "go" }]);
    let mut setup = Setup::new(json!([[{ "say": "one" }], turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut phone = Phone::follow(&setup, &session).await;
    assert_eq!(phone.interrupts().await, accepted());
    phone.says("One").await;
    phone.until_turns(1).await;
    let before = setup.log(&session);
    assert_eq!(phone.interrupts().await, accepted());
    assert_eq!(setup.log(&session), before);
    assert_eq!(audited(&setup), [Value::Null; 0]);

    // Jack takes everything on its line in order. So one that came before this one would be there too.
    phone.says("Two").await;
    phone.until_said("begun").await;
    let stop = phone.stops(&setup, 1).await;
    let stopped = json!({ "author": format!("device {DEVICE}"), "stopped": true });
    assert_eq!(interrupts(&setup, 1), [stopped]);
    assert_eq!(audited(&setup).len(), 1);
    setup.let_go("go");
    assert_eq!(phone.outcome(&stop).await, accepted());
    phone.until_turns(2).await;

    setup.ask(&["stop", &session]);
    let ended = phone.interrupts().await;
    assert_eq!(ended["code"], "not_running", "{ended}");
    assert_eq!(audited(&setup).len(), 1);
}

/// The turn has ended, and the daemon has not read that yet.
#[tokio::test(flavor = "multi_thread")]
async fn bridge_a_busy_answer_to_an_interrupt_is_no_interruption() {
    let turn = json!([
        { "say": "begun" }, { "over": true }, { "say": "over" }, { "wait": "go" }, { "say": "after" },
    ]);
    let mut setup = Setup::new(json!([turn, [{ "hang_up": true }]])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut phone = Phone::follow(&setup, &session).await;
    let mut other = Phone::follow(&setup, &session).await;
    phone.says("One").await;
    phone.until_said("over").await;
    let stop = phone.stops(&setup, 1).await;
    let too_late = json!({ "author": format!("device {DEVICE}"), "stopped": false });
    assert_eq!(interrupts(&setup, 1), [too_late]);
    setup.let_go("go");
    assert_eq!(phone.outcome(&stop).await, accepted());
    phone.until_turns(1).await;
    phone.says("Two").await;
    phone.until_turns(2).await;
    other.until_turns(2).await;

    let expected = [
        "init",
        "begun",
        "over",
        "after",
        "end: turn 1",
        "init",
        "end: turn 2",
    ];
    assert_eq!(told(&setup, &session), expected);
    let own = |frame: &&Value| {
        let kind = frame["msg"]["type"].as_str().unwrap();
        kind.starts_with("pilot_") && kind != "pilot_approvals_lost"
    };
    for phone in [&phone, &other] {
        let own = phone.frames.iter().filter(own).map(|f| &f["msg"]["type"]);
        let expected = ["pilot_session_started", "pilot_prompt", "pilot_prompt"];
        assert!(own.eq(expected.iter()));
    }
    // This line comes later than one about the interrupt would.
    let log = eventually("the note about the line", || {
        Some(setup.daemon_log()).filter(|log| log.contains(ENDED))
    });
    assert!(!log.contains("Jack refused something"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn bridge_clients_know_whether_approvals_work() {
    let turn = json!([{ "say": "begun" }, { "wait": "go" }, { "say": "done" }]);
    let script = |bridge: Value| json!({ "first": [turn], "resumed": [turn], "bridge": bridge });
    let mut setup = Setup::new(script(json!(true))).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut phone = Phone::follow(&setup, &session).await;

    // The next Jack doesn't know the flag. The one after it says that it does, and refuses it.
    for (count, bridge) in [(1, json!(false)), (2, json!("refused"))] {
        let next = script(bridge).to_string();
        setup.ask(&["stop", &session]);
        std::fs::write(setup.root.join("bin/script.json"), next).unwrap();
        setup.ask(&["resume", &session]);
        phone.says("Go on").await;
        phone
            .until(count, |msg| msg["message"]["content"][0]["text"] == "begun")
            .await;
        assert_eq!(phone.interrupts().await, cannot(NO_LINE));
        setup.let_go("go");
        phone.until_turns(count).await;
        std::fs::remove_file(setup.root.join("bin/go")).unwrap();
    }
    let chat = ["init", "init", "begun", "done", "end: turn 1"];
    assert_eq!(told(&setup, &session), [&chat[..], &chat[1..]].concat());
    let expected = [true, false, false].map(Value::from);
    assert_eq!(approvals(&phone.frames), expected);
    assert_eq!(
        approvals(&Phone::follow_all(&setup, &session).await),
        expected
    );
    assert_eq!(audited(&setup), [Value::Null; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn bridge_the_end_of_the_line_is_told_once() {
    let first = json!([{ "say": "one" }, { "hang_up": true }, { "wait": "go" }, { "say": "two" }]);
    let mut setup = Setup::new(json!({ "first": [first], "resumed": [] })).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut phone = Phone::follow(&setup, &session).await;
    let mut other = Phone::follow(&setup, &session).await;
    phone.says("One").await;
    let is_lost = |msg: &Value| msg["type"] == "pilot_approvals_lost";
    phone.until(1, is_lost).await;
    other.until(1, is_lost).await;
    assert_eq!(phone.interrupts().await, cannot(LINE_ENDED));
    assert_eq!(audited(&setup), [Value::Null; 0]);
    setup.let_go("go");
    phone.until_turns(1).await;
    phone.says("Two").await;
    phone.until_turns(2).await;

    // The next Jack has a line again, and that one ends together with it.
    setup.ask(&["stop", &session]);
    setup.ask(&["resume", &session]);
    phone.says("Three").await;
    phone.until_turns(3).await;
    setup.ask(&["stop", &session]);
    let is_stopped = |msg: &Value| msg["type"] == "pilot_session_stopped";
    phone.until(2, is_stopped).await;
    other.until(2, is_stopped).await;
    let chat = [
        "init",
        "one",
        "two",
        "end: turn 1",
        "init",
        "You said: Two",
        "end: turn 2",
        "init",
        "You said: Three",
        "end: turn 1",
    ];
    assert_eq!(told(&setup, &session), chat);
    let expected = [json!(true), json!("lost"), json!(true)];
    let late = Phone::follow_all(&setup, &session).await;
    for frames in [&phone.frames, &other.frames, &late] {
        assert_eq!(approvals(frames), expected);
    }
}

/// The types of the messages in the log, after the first `result`.
fn after_the_first_turn(setup: &Setup, session: &str) -> Vec<String> {
    let log = setup.log(session).into_iter();
    let kinds = log.map(|frame| {
        let kind = frame["msg"]["type"].as_str().or(frame["type"].as_str());
        kind.unwrap().to_string()
    });
    kinds.skip_while(|kind| kind != "result").skip(1).collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn own_turn_is_a_turn_until_its_result() {
    // Of the first one, only the request can be seen, as with a real Jack. The last one is seen only by its
    // result, so nobody can tell that it runs.
    let asks = json!([{ "ask": "touch new.txt" }, { "wait": "one" }]);
    let says = json!([{ "say": "more" }, { "say": "still" }, { "wait": "two" }]);
    let turn = json!([{ "say": "begun" }, { "own": asks }, { "own": says }, { "own": [] }]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut phone = Phone::follow(&setup, &session).await;
    phone.says("Go on").await;
    let request = phone.request(1).await;
    let runs = |phone: Phone| phone.ready["running"].clone();
    assert_eq!(runs(Phone::follow(&setup, &session).await), true);
    assert_eq!(phone.decides(&request, "allow").await, accepted());
    phone.resolved(&request).await;
    assert_eq!(runs(Phone::follow(&setup, &session).await), true);
    setup.let_go("one");
    phone.until_said("still").await;
    assert_eq!(runs(Phone::follow(&setup, &session).await), true);
    setup.let_go("two");
    phone.until_turns(4).await;
    assert_eq!(runs(Phone::follow(&setup, &session).await), false);
    let expected = [
        "pilot_turn_started",
        "permission_request",
        "permission_resolved",
        "result",
        "pilot_turn_started",
        "assistant",
        "assistant",
        "result",
        "result",
    ];
    assert_eq!(after_the_first_turn(&setup, &session), expected);
}

/// The person sees that it was cut off, and the session goes on.
#[tokio::test(flavor = "multi_thread")]
async fn own_turn_is_known_after_a_restart_of_the_daemon() {
    let own = json!([{ "ask": "touch new.txt" }, { "wait": "never" }]);
    let script = json!({
        "first": [[{ "say": "begun" }, { "own": own }]],
        "resumed": [[{ "say": "back" }]],
    });
    let mut setup = Setup::new(script).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut phone = Phone::follow(&setup, &session).await;
    phone.says("Go on").await;
    phone.request(1).await;
    setup.kill_daemon();
    setup.start_daemon();
    let is_start = |frame: &Value| frame["msg"]["type"] == "pilot_session_started";
    setup.until_logged(&session, 2, "a start", is_start);
    let expected = [
        "pilot_turn_started",
        "permission_request",
        "permission_resolved",
        "pilot_turn_lost",
        "pilot_session_stopped",
        "pilot_session_started",
    ];
    let kinds = after_the_first_turn(&setup, &session);
    assert_eq!(kinds[..expected.len()], expected);
    let mut phone = Phone::follow(&setup, &session).await;
    assert_eq!(phone.ready["running"], false);
    phone.says("Go on").await;
    phone.until_said("back").await;
    phone.until_turns(2).await;
}

/// Jack is not busy any more a moment before the end of each turn, and then it refuses.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupt_refused_right_before_the_result_is_accepted() {
    let turn = json!([{ "over": true }, { "say": "over" }, { "wait": "go" }]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut phone = Phone::follow(&setup, &session).await;
    phone.says("Go on").await;
    phone.until_said("over").await;
    let stop = phone.stops(&setup, 1).await;
    let refused = json!({ "author": format!("device {DEVICE}"), "stopped": false });
    assert_eq!(interrupts(&setup, 1), [refused]);
    setup.let_go("go");
    assert_eq!(phone.outcome(&stop).await, accepted());
    phone.until_turns(1).await;
}

#[tokio::test(flavor = "multi_thread")]
async fn an_interrupt_of_a_turn_that_ends_by_itself_is_not_called_interrupted() {
    let turn = json!([{ "deaf": true }, { "say": "deaf" }, { "wait": "go" }, { "say": "after" }]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut phone = Phone::follow(&setup, &session).await;
    phone.says("Go on").await;
    phone.until_said("deaf").await;
    let mut client = setup.client(&["interrupt", &session]);
    setup.until_asked_to_stop(1);
    let stop = phone.begin(json!({ "type": "interrupt" })).await;
    eventually("both in the audit log", || {
        (audited(&setup).len() == 2).then_some(())
    });
    setup.let_go("go");
    assert_eq!(phone.outcome(&stop).await, accepted());
    assert_eq!(client.end(), 0);
    let said = text(&client.said);
    assert_eq!(said, "The turn is over, or none was running.\n");
    phone.until_turns(1).await;
    let result = &phone.frames.last().unwrap()["msg"];
    assert_eq!(result["result"], "turn 1", "{result}");
    assert_eq!(result["stop_reason"], Value::Null, "{result}");
    assert_eq!(
        told(&setup, &session),
        ["init", "deaf", "after", "end: turn 1"]
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn an_interrupt_without_a_turn_claims_nothing() {
    let mut setup = Setup::new(json!([])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut phone = Phone::follow(&setup, &session).await;
    let before = setup.log(&session);
    assert_eq!(phone.interrupts().await, accepted());
    let mut client = setup.client(&["interrupt", &session]);
    assert_eq!(client.end(), 0);
    let said = text(&client.said);
    assert_eq!(said, "The turn is over, or none was running.\n");
    assert_eq!(setup.log(&session), before);
    assert_eq!(audited(&setup), [Value::Null; 0]);

    // Jack takes everything on its line in order. So an earlier one would be there too.
    phone.says("Go on").await;
    phone.until_turns(1).await;
    assert_eq!(phone.interrupts().await, accepted());
    assert_eq!(setup.asked_to_stop(), 0);
}

/// The turn of a prompt runs for the daemon a moment before Jack begins to work on it, and until then Jack refuses.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupt_before_jack_has_begun_the_turn_can_be_sent_again() {
    let turn = json!([
        { "over": true }, { "say": "soon" }, { "wait": "begin" }, { "over": false }, { "say": "begun" }, { "wait": "go" },
    ]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut phone = Phone::follow(&setup, &session).await;
    phone.says("Go on").await;
    // Only the stand-in says something by then. It is how the test knows that Jack refuses now.
    phone.until_said("soon").await;
    let refused = phone.interrupts().await;
    assert_eq!(refused["code"], "cannot_interrupt", "{refused}");
    let expected = "Jack did not take this stop. This turn goes on, and Jack may ask again. If it had only just \
                    begun, another stop may work. Stopping the session ends the turn, but commands that still run \
                    may go on.";
    assert_eq!(refused["message"], expected);

    setup.let_go("begin");
    phone.until_said("begun").await;
    let stop = phone.stops(&setup, 2).await;
    let by = format!("device {DEVICE}");
    let both = [false, true].map(|stopped| json!({ "author": by, "stopped": stopped }));
    assert_eq!(interrupts(&setup, 2), both);
    setup.let_go("go");
    assert_eq!(phone.outcome(&stop).await, accepted());
    phone.until_turns(1).await;
    let result = &phone.frames.last().unwrap()["msg"];
    assert_eq!(result["stop_reason"], "interrupted", "{result}");
}

/// Nobody can know then what Jack has done with it.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupt_is_refused_as_busy_if_the_line_ends_while_it_waits() {
    let turn = json!([
        { "deaf": true }, { "say": "deaf" }, { "wait": "end" }, { "hang_up": true }, { "wait": "go" },
    ]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut phone = Phone::follow(&setup, &session).await;
    phone.says("Go on").await;
    phone.until_said("deaf").await;
    let stop = phone.stops(&setup, 1).await;
    setup.let_go("end");
    let said = phone.outcome(&stop).await;
    let text = "Jack cannot be interrupted any more until the session is resumed";
    assert_eq!(
        said,
        json!({ "type": "error", "code": "busy", "message": text })
    );
    setup.let_go("go");
    phone.until_turns(1).await;
}

/// Jack names no message when it refuses an interrupt. One that does is understood by that alone.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupt_that_jack_refuses_by_its_id_has_no_effect() {
    let error = json!({ "type": "error", "code": "not_now", "ref": "interrupt", "message": "no" });
    let turn = json!([
        { "deaf": true }, { "say": "deaf" }, { "wait": "refuse" }, { "line": error.to_string() }, { "wait": "go" },
    ]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut phone = Phone::follow(&setup, &session).await;
    phone.says("Go on").await;
    phone.until_said("deaf").await;
    let stop = phone.stops(&setup, 1).await;
    setup.let_go("refuse");
    let said = phone.outcome(&stop).await;
    assert_eq!(said["code"], "cannot_interrupt", "{said}");
    let why = said["message"].as_str().unwrap();
    assert!(why.starts_with("Jack did not take this stop."), "{why}");
    setup.let_go("go");
    phone.until_turns(1).await;
}
