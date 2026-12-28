//! The private line between a session and its Jack, as a person sees it: the real daemon and the real
//! terminal client with a stand-in for Jack. What needs the process or its open files is in
//! `src/session/bridge_tests.rs`.

mod common;

use common::*;
use serde_json::{json, Value};

/// What a session has in the log of the daemon, without what the daemon itself added: the text of Jack's
/// answers, what it wanted to do, what became of that, and the ends of its turns.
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
    setup.log(session).into_iter().filter_map(tell).collect()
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
const DENIED: &str = "denied by @daemon";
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
    turns(&setup, &session, 2);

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
        turns(&setup, &session, 3);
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
