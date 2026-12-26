//! The promise that nothing gets lost: the real daemon and the real terminal client with a stand-in for
//! Jack, where the client, the network or the daemon fails in the middle of a turn. In the end, everything
//! that the client ever showed is compared with the daemon's own log of the session.
//!
//! No test waits for a time to pass. Jack stands still in the middle of a turn until the test lets it go
//! on, and the network holds bytes back or ends at an exact one.

mod common;

use std::time::{Duration, Instant};

use common::*;
use serde_json::{json, Value};

/// Too long to pass the network at once: the client gets it in many pieces.
const LONG: usize = 300_000;

fn is_said(text: &str) -> impl Fn(&Value) -> bool + '_ {
    move |m| m["msg"]["message"]["content"][0]["text"] == text
}

fn is_msg(kind: &str) -> impl Fn(&Value) -> bool + '_ {
    move |m| m["msg"]["type"] == kind
}

fn is_own(kind: &str) -> impl Fn(&Value) -> bool + '_ {
    move |m| m["client"] == kind
}

fn is_accepted(m: &Value) -> bool {
    m["type"] == "accepted"
}

fn number(message: &Value) -> u64 {
    message["seq"].as_u64().unwrap()
}

/// What is wrong, if these messages should be the whole log, each once and in order. Empty if nothing is.
fn faults(log: &[Value], shown: &[Value]) -> Vec<String> {
    let mut faults = Vec::new();
    for (place, message) in (1..).zip(log) {
        let seq = number(message);
        if seq != place {
            faults.push(format!("the log has number {seq} in place {place}"));
        }
        let same: Vec<_> = shown.iter().filter(|m| number(m) == seq).collect();
        match same.len() {
            0 => faults.push(format!("number {seq} is missing")),
            1 => {}
            count => faults.push(format!("number {seq} was shown {count} times")),
        }
        if let Some(other) = same.iter().find(|m| **m != message) {
            let [other, message] = [other, message].map(|m| m.to_string());
            faults.push(format!(
                "number {seq} is {other:.200} and not {message:.200}"
            ));
        }
    }
    for message in shown {
        if !log.iter().any(|m| m["seq"] == message["seq"]) {
            faults.push(format!("number {} is not in the log", number(message)));
        }
    }
    for two in shown.windows(2) {
        let [before, after] = [&two[0], &two[1]].map(number);
        if after < before {
            faults.push(format!("number {after} came after number {before}"));
        }
    }
    faults
}

/// Waits until this client has shown everything that is in the log now, or for as long as it could take.
/// Then it checks all that was shown, `before` by the clients before it. So a fault has its number, and is
/// not only something that never came.
fn assert_all_shown(setup: &Setup, session: &str, before: &[Value], chat: &Client) {
    let deadline = Instant::now() + PATIENCE;
    let mut last = number(setup.log(session).last().unwrap());
    let shown = loop {
        let shown = chat.frames();
        let there = shown.last().is_some_and(|m| number(m) >= last);
        if there || Instant::now() > deadline {
            break [before, &shown].concat();
        }
        std::thread::sleep(Duration::from_millis(5));
    };
    // More can be there by now, and nothing is shown before it is in the log.
    last = last.max(shown.last().map_or(0, number));
    let mut log = setup.log(session);
    log.retain(|m| number(m) <= last);
    let faults = faults(&log, &shown);
    assert!(faults.is_empty(), "{}", faults.join("\n"));
}

/// That the clients showed the whole log, and that Jack got these prompts, each once.
fn assert_nothing_missed(setup: &Setup, session: &str, shown: &[Value], prompts: &[&str]) {
    let log = setup.log(session);
    let faults = faults(&log, shown);
    assert!(faults.is_empty(), "{}", faults.join("\n"));
    let logged = log.iter().filter(|m| is_msg("pilot_prompt")(m));
    let logged: Vec<_> = logged.map(|m| m["msg"]["text"].as_str().unwrap()).collect();
    assert_eq!(logged, prompts, "the prompts in the log");
    assert_eq!(setup.received(), prompts, "the prompts that Jack got");
}

/// Waits until the client has on its disk what it has shown, and that no prompt is left.
fn until_all_is_kept(setup: &Setup, session: &str, chat: &Client) {
    let last = number(chat.frames().last().unwrap());
    setup.until_kept(session, &format!("only the number {last}"), |notes| {
        notes["seen"] == last && notes["prompts"] == json!([])
    });
}

#[tokio::test(flavor = "multi_thread")]
async fn end_to_end_a_killed_client_misses_nothing() {
    let turn = json!([{ "say": "one" }, { "wait": "go" }, { "many": 50 }, { "say": "two" }]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut chat = setup.chat(&session);
    chat.types("Fix the login");
    chat.until(1, "the start of the answer", is_said("one"));
    // Jack stands still now, so this is as sure as it is that the turn is not over.
    until_all_is_kept(&setup, &session, &chat);
    chat.kill();
    let mut shown = chat.frames();
    assert!(!setup.log(&session).iter().any(is_msg("result")));

    // The turn ends without anybody who looks.
    setup.let_go("go");
    setup.until_logged(&session, 1, "the end of a turn", is_msg("result"));
    let mut chat = setup.chat(&session);
    assert_all_shown(&setup, &session, &shown, &chat);
    until_all_is_kept(&setup, &session, &chat);

    // And before the client knows that its prompt has arrived.
    setup.door.hold();
    chat.types("Run the tests");
    setup.until_received(2);
    chat.kill();
    shown.extend(chat.frames());
    let way = setup.door.behind();
    setup.door.cut_after(0);
    setup.door.leads_to(way);
    setup.until_logged(&session, 2, "the end of a turn", is_msg("result"));
    let mut chat = setup.chat(&session);
    chat.close_input();
    assert_all_shown(&setup, &session, &shown, &chat);
    assert_eq!(chat.end(), 0);
    assert_eq!(chat.count(is_accepted), 1, "it asks again with the same id");
    shown.extend(chat.frames());
    let prompts = ["Fix the login", "Run the tests"];
    assert_nothing_missed(&setup, &session, &shown, &prompts);
}

/// Then a few messages can come twice, because their numbers were not on the disk yet. None is missing.
#[tokio::test(flavor = "multi_thread")]
async fn end_to_end_a_client_killed_while_it_shows_misses_nothing() {
    let turn = json!([{ "many": 1000 }, { "wait": "go" }, { "say": "two" }]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut chat = setup.chat(&session);
    chat.types("Fix the login");
    chat.until(1, "the start of the answer", is_said("0"));
    chat.kill();
    let mut shown = chat.frames();
    let kept = setup.notes(&session)["seen"].as_u64().unwrap();
    assert!(kept <= number(shown.last().unwrap()));

    // However far it got, there is something left to show.
    setup.let_go("go");
    setup.until_logged(&session, 1, "the end of a turn", is_msg("result"));
    // It goes on after the last number on its disk. What was shown after that comes again, and is the same.
    let twice = shown.split_off(usize::try_from(kept).unwrap());
    let mut chat = setup.chat(&session);
    assert_all_shown(&setup, &session, &shown, &chat);
    chat.close_input();
    assert_eq!(chat.end(), 0);
    let next = chat.frames();
    assert_eq!(next[..twice.len()], twice);
    shown.extend(next);
    assert_nothing_missed(&setup, &session, &shown, &["Fix the login"]);
}

#[tokio::test(flavor = "multi_thread")]
async fn end_to_end_a_cut_network_misses_nothing() {
    let turn = json!([{ "say": "one" }, { "wait": "go" }, { "long": LONG }, { "say": "two" }]);
    let mut setup = Setup::new(json!([turn])).await;
    setup.pair();
    let session = setup.start_session("login-fix");
    let way = setup.door.behind();
    let mut chat = setup.chat(&session);
    chat.until(1, "a connection", |m| m["type"] == "ready");

    // Jack has the prompt, and the client does not know it.
    setup.door.hold();
    chat.types("Fix the login");
    setup.until_received(1);
    setup.door.cut_after(0);
    chat.until(1, "a wait", is_own("waiting"));
    assert_eq!(chat.count(is_accepted), 0);
    setup.door.leads_to(way.clone());
    setup.until_logged(&session, 1, "the start of the answer", is_said("one"));
    assert_all_shown(&setup, &session, &[], &chat);
    chat.until(1, "a confirmation", is_accepted);

    // In the middle of the turn, and of a message: a third of it gets through.
    let waits = chat.count(is_own("waiting"));
    setup.door.cut_after(LONG / 3);
    setup.let_go("go");
    chat.until(waits + 1, "a wait", is_own("waiting"));
    setup.until_logged(&session, 1, "the end of a turn", is_msg("result"));
    let long = "x".repeat(LONG);
    assert!(setup.log(&session).iter().any(is_said(&long)));
    assert_eq!(chat.count(is_said(&long)), 0, "it came through the cut");
    setup.door.leads_to(way);
    assert_all_shown(&setup, &session, &[], &chat);

    chat.types("Run the tests");
    chat.close_input();
    setup.until_logged(&session, 2, "the end of a turn", is_msg("result"));
    assert_all_shown(&setup, &session, &[], &chat);
    assert_eq!(chat.end(), 0);
    let prompts = ["Fix the login", "Run the tests"];
    assert_nothing_missed(&setup, &session, &chat.frames(), &prompts);
    // It has the daemon's own list by now, and still went through the door: the port is not in the list.
    let file = std::fs::read(setup.client_dir().join("daemon.json")).unwrap();
    let daemon: Value = serde_json::from_slice(&file).unwrap();
    assert_eq!(daemon["addrs"], json!(["127.0.0.1"]));
    assert_eq!(daemon["port"], setup.door.port);
}

#[tokio::test(flavor = "multi_thread")]
async fn end_to_end_a_killed_daemon_loses_only_the_turn() {
    // Once the client knows that its prompt has arrived, and once it does not.
    for confirmed in [true, false] {
        let turn = json!([{ "say": "one" }, { "wait": "never" }]);
        let mut setup = Setup::new(json!({ "first": [turn], "resumed": [] })).await;
        setup.pair();
        let session = setup.start_session("login-fix");
        let mut chat = setup.chat(&session);
        chat.until(1, "a connection", |m| m["type"] == "ready");
        if !confirmed {
            setup.door.hold();
        }
        chat.types("Fix the login");
        if confirmed {
            chat.until(1, "a confirmation", is_accepted);
            chat.until(1, "the start of the answer", is_said("one"));
        }
        setup.until_logged(&session, 1, "the start of the answer", is_said("one"));
        let before = setup.log(&session);
        let jack = setup.jacks(&session)[0];
        let since = started(jack);
        setup.kill_daemon();
        setup.door.cut_after(0);
        assert!(since.is_some());
        assert_eq!(started(jack), since, "Jack is not busy any more");
        assert_eq!(chat.count(is_accepted), usize::from(confirmed));

        setup.start_daemon();
        let again = |m: &Value| is_msg("pilot_session_started")(m) && m["msg"]["resumed"] == true;
        setup.until_logged(&session, 1, "a new start", again);
        assert_all_shown(&setup, &session, &[], &chat);
        assert_ne!(started(jack), since, "the old Jack still runs");
        chat.types("Go on");
        chat.close_input();
        setup.until_logged(&session, 1, "the end of a turn", is_msg("result"));
        assert_all_shown(&setup, &session, &[], &chat);
        assert_eq!(chat.end(), 0);

        let shown = chat.frames();
        assert_nothing_missed(&setup, &session, &shown, &["Fix the login", "Go on"]);
        // What there was, then that the turn is lost, and then what is new.
        assert_eq!(shown[..before.len()], before);
        let kinds = shown[before.len()..].iter().map(|m| &m["msg"]["type"]);
        let kinds: Vec<_> = kinds.take(3).collect();
        let lost = [
            "pilot_turn_lost",
            "pilot_session_stopped",
            "pilot_session_started",
        ];
        assert_eq!(kinds, lost);
        assert_eq!(chat.count(is_msg("pilot_turn_lost")), 1);
        // A confirmed prompt is never sent again. The other one is, with the id that the daemon knows.
        let messages = chat.messages();
        let sent = messages.iter().filter(|m| is_own("sending")(m));
        let mut sent: Vec<_> = sent.map(|m| m["id"].as_str().unwrap()).collect();
        assert_eq!(sent.len() > 2, !confirmed, "{sent:?}");
        sent.dedup();
        assert_eq!(sent.len(), 2, "{sent:?}");
        // One new Jack, and no other.
        let jacks = setup.jacks(&session);
        assert_eq!(jacks.len(), 2);
        assert!(started(jacks[1]).is_some());
    }
}

#[test]
fn end_to_end_names_the_number_that_is_wrong() {
    let message = |seq: u64| json!({ "type": "frame", "seq": seq, "msg": { "type": "x" } });
    let log: Vec<_> = (1..=4).map(message).collect();
    let said = |shown: &[u64]| {
        let shown: Vec<_> = shown.iter().copied().map(message).collect();
        faults(&log, &shown).join(", ")
    };
    assert_eq!(said(&[1, 2, 3, 4]), "");
    assert_eq!(said(&[1, 2, 4]), "number 3 is missing");
    assert_eq!(said(&[1, 2, 3]), "number 4 is missing");
    assert_eq!(said(&[1, 2, 2, 3, 4]), "number 2 was shown 2 times");
    assert_eq!(said(&[1, 3, 2, 4]), "number 2 came after number 3");
    assert_eq!(said(&[1, 2, 3, 4, 5]), "number 5 is not in the log");
    let mut other = log.clone();
    other[1]["msg"]["type"] = "y".into();
    let said = faults(&log, &other);
    assert_eq!(said.len(), 1);
    assert!(said[0].starts_with("number 2 is {"), "{said:?}");
}
