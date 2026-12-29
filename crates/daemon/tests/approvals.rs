//! What Jack asks waits for a person with a paired device: the real daemon and real connections, with a
//! stand-in for Jack. What needs a clock or the parts themselves is in `src/session/approvals_tests.rs`.

mod common;

use std::collections::HashSet;
use std::slice::from_ref;

use common::phone::{accepted, choice, is_request, reply, Phone};
use common::*;
use jack_pilot_proto::wire::{ClientFrame, ControlOp, PushSubscription, Tagged};
use jack_pilot_proto::{Fingerprint, Identity};
use serde_json::{json, Value};

/// How a request ends that nobody has answered.
const NOBODY: &str = "@daemon";
const PHONES: [&str; 2] = ["Phone 1", "Phone 2"];

struct Pair {
    setup: Setup,
    keys: Vec<Identity>,
    session: String,
    phones: [Phone; 2],
}

/// A session with this script, and two paired devices that follow it.
async fn two_phones(script: Value) -> Pair {
    two_phones_named(script, PHONES).await
}

async fn two_phones_named(script: Value, names: [&str; 2]) -> Pair {
    let mut setup = Setup::new(script).await;
    let keys = setup.trust(&names);
    let session = start(&setup, &keys[0]).await;
    let phones = [
        Phone::follow_as(&setup, &keys[0], &session).await,
        Phone::follow_as(&setup, &keys[1], &session).await,
    ];
    Pair {
        setup,
        keys,
        session,
        phones,
    }
}

async fn start(setup: &Setup, key: &Identity) -> String {
    let mut control = Phone::control(setup, key).await;
    let start = json!({ "op": "start_session", "project": "shop-api", "name": "login-fix" });
    let started = control.requests(start).await;
    let id = started["session"]["session"].as_str();
    id.unwrap_or_else(|| panic!("{started}")).to_string()
}

async fn control(setup: &Setup, key: &Identity, op: &str, session: &str) {
    let mut control = Phone::control(setup, key).await;
    let done = control
        .requests(json!({ "op": op, "session": session }))
        .await;
    assert_ne!(done["result"], "error", "{done}");
}

/// Each answer that came to Jack, as it came.
fn answers(setup: &Setup) -> Vec<Value> {
    let text = std::fs::read_to_string(setup.root.join("bin/answers")).unwrap_or_default();
    let answers = text.lines().map(|line| serde_json::from_str(line).unwrap());
    answers.collect()
}

/// What Jack gets as the author of an answer by this device.
fn at_jack(name: &str) -> String {
    format!("device {name}")
}

/// The entries of the audit log about answers.
fn audited(setup: &Setup) -> Vec<Value> {
    let log = std::fs::read_to_string(setup.root.join("state/audit.log")).unwrap();
    let entries = log.lines().map(|line| serde_json::from_str(line).unwrap());
    let is_answer = |entry: &Value| {
        let action = entry["action"].as_str().unwrap();
        ["approved", "denied", "answered", "answer_failed"].contains(&action)
    };
    entries.filter(is_answer).collect()
}

fn actions(entries: &[Value]) -> Vec<&str> {
    entries
        .iter()
        .map(|e| e["action"].as_str().unwrap())
        .collect()
}

/// What became of the last thing that Jack wanted to do.
fn output(phone: &Phone) -> String {
    let results = phone.frames.iter().rev();
    let mut results = results.filter(|frame| frame["msg"]["type"] == "tool_result");
    let output = &results.next().expect("no result")["msg"]["output"];
    output.as_str().unwrap().to_string()
}

#[track_caller]
fn assert_not_open(answer: &Value) {
    assert_eq!(answer["type"], "error", "{answer}");
    assert_eq!(answer["code"], "not_pending", "{answer}");
    let text = answer["message"].as_str().unwrap();
    assert!(text.contains("already answered"), "{answer}");
}

/// As every client sees it: what was decided, and by whom.
#[track_caller]
fn assert_decided(end: &Value, decision: &str, by: &str) {
    let got = [&end["type"], &end["decision"], &end["by"]];
    assert_eq!(got, ["permission_resolved", decision, by], "{end}");
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_two_devices_answer_at_once_and_one_wins() {
    const ROUNDS: usize = 12;
    let ask = |n: usize| json!({ "ask": format!("touch {n}.txt") });
    let mut turn: Vec<_> = (0..ROUNDS).map(ask).collect();
    // From here on, an answer waits at Jack's.
    turn.extend([json!({ "slow": "go" }), ask(ROUNDS)]);
    let Pair {
        setup, mut phones, ..
    } = two_phones(json!([turn])).await;
    phones[0].says("Go on").await;
    let [one, two] = &mut phones;
    let mut won = Vec::new();
    for round in 1..=ROUNDS {
        let request = one.request(round).await;
        assert_eq!(two.request(round).await, request);
        let said = tokio::join!(
            one.decides(&request, "allow"),
            two.decides(&request, "deny")
        );
        let first = if said.0 == accepted() { 0 } else { 1 };
        let (winner, loser) = if first == 0 { said } else { (said.1, said.0) };
        assert_eq!(winner, accepted());
        assert_not_open(&loser);
        let end = one.resolved(&request).await;
        assert_eq!(two.resolved(&request).await, end);
        assert_decided(&end, ["allow", "deny"][first], PHONES[first]);
        won.push(first);
    }

    // The second answer comes while the first one is on its way, and it has to wait for what becomes of that.
    let request = one.request(ROUNDS + 1).await;
    let first = one.begin(reply(&request, "allow")).await;
    eventually("the answer at Jack", || {
        (answers(&setup).len() > ROUNDS).then_some(())
    });
    let second = two.begin(reply(&request, "deny")).await;
    // It is taken before the next message of the same device.
    two.send_text("{}".into()).await;
    two.until_refused().await;
    assert!(!two.has_outcome(&second));
    setup.let_go("go");
    assert_eq!(one.outcome(&first).await, accepted());
    assert_not_open(&two.outcome(&second).await);
    assert_decided(&two.resolved(&request).await, "allow", PHONES[0]);
    won.push(0);
    one.until_turns(1).await;

    // One answer each came to Jack, and is in the audit log.
    let decided = |first: &usize| (["allow", "deny"][*first].into(), PHONES[*first].into());
    let expected: Vec<(Value, Value)> = won.iter().map(decided).collect();
    let came = answers(&setup).into_iter();
    let came: Vec<_> = came
        .map(|a| (a["decision"].clone(), a["author"].clone()))
        .collect();
    let at_jack = |(decision, name): &(Value, Value)| {
        (decision.clone(), at_jack(name.as_str().unwrap()).into())
    };
    assert_eq!(came, expected.iter().map(at_jack).collect::<Vec<_>>());
    let entries = audited(&setup);
    let names = entries.iter().map(|e| &e["who"]["device"]["name"]);
    assert!(names.eq(expected.iter().map(|(_, name)| name)));
    let named: Vec<_> = won.iter().map(|w| ["approved", "denied"][*w]).collect();
    assert_eq!(actions(&entries), named);
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_an_answer_from_before_a_restart_is_refused() {
    let first = json!([[{ "ask": "echo harmless" }]]);
    let later = json!([[{ "ask": "rm -r shop-api" }]]);
    let script = json!({ "first": first, "resumed": later });
    let Pair {
        mut setup,
        keys,
        session,
        phones: [mut phone, _],
    } = two_phones(script).await;
    phone.says("One").await;
    let mut old = vec![phone.request(1).await];

    // The first time Jack starts anew, the second time the daemon does too.
    for restarted in [false, true] {
        if restarted {
            setup.start_daemon();
        } else {
            control(&setup, &keys[0], "stop_session", &session).await;
        }
        control(&setup, &keys[0], "resume_session", &session).await;
        let mut phone = Phone::follow_as(&setup, &keys[0], &session).await;
        phone.says("Go on").await;
        let new = phone.request(old.len() + 1).await;
        assert_eq!(new["input"]["command"], "rm -r shop-api");
        for old in &old {
            assert_not_open(&phone.decides(old, "allow").await);
            assert_decided(&phone.resolved(old).await, "deny", NOBODY);
        }
        // Jack's own number is no way either.
        let jacks = json!({ "request_id": "p1" });
        assert_not_open(&phone.decides(&jacks, "allow").await);
        let mut late = Phone::follow_as(&setup, &keys[1], &session).await;
        assert_eq!(late.pending(), from_ref(&new));
        assert_eq!(late.request(old.len() + 1).await, new);
        old.push(new);
    }
    assert_eq!(answers(&setup), [Value::Null; 0]);
    assert_eq!(audited(&setup), [Value::Null; 0]);

    let mut phone = Phone::follow_as(&setup, &keys[1], &session).await;
    assert_eq!(phone.decides(old.last().unwrap(), "deny").await, accepted());
    // It was the same number each time.
    assert_eq!(answers(&setup)[0]["request_id"], "p1");
    let ids: HashSet<_> = old.iter().map(|r| r["request_id"].as_str()).collect();
    assert_eq!(ids.len(), 3);
    let log = Value::from(setup.log(&session)).to_string();
    assert!(!log.contains(r#""p1""#));
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_without_an_audit_log_nothing_is_approved() {
    let turn = json!([{ "ask": "touch new.txt" }, { "question": "Which one?" }]);
    let Pair {
        setup,
        keys,
        session,
        phones: [mut phone, _],
    } = two_phones(json!([turn])).await;
    phone.says("Go on").await;
    let command = phone.request(1).await;
    // The daemon writes no log that has a second name.
    let link = setup.root.join("link");
    let break_log = || std::fs::hard_link(setup.root.join("state/audit.log"), &link).unwrap();
    let why = "the Mac cannot record this now, so it was not done";
    let refused = json!({ "type": "error", "code": "busy", "message": why });

    break_log();
    for decision in ["allow", "deny"] {
        assert_eq!(phone.decides(&command, decision).await, refused);
    }
    assert_eq!(answers(&setup), [Value::Null; 0]);
    std::fs::remove_file(&link).unwrap();
    let late = Phone::follow_as(&setup, &keys[1], &session).await;
    assert_eq!(late.pending(), from_ref(&command));
    assert_eq!(audited(&setup), [Value::Null; 0]);
    assert_eq!(phone.decides(&command, "allow").await, accepted());

    let question = phone.request(2).await;
    break_log();
    for chosen in [Some(json!({ "q0": ["Yes"] })), None] {
        assert_eq!(phone.chooses(&question, chosen).await, refused);
    }
    std::fs::remove_file(&link).unwrap();
    assert_eq!(answers(&setup).len(), 1);
    let chosen = Some(json!({ "q0": ["Yes"] }));
    assert_eq!(phone.chooses(&question, chosen).await, accepted());
    phone.until_turns(1).await;
    assert_eq!(output(&phone), "answered: Yes");
    assert_eq!(actions(&audited(&setup)), ["approved", "answered"]);
}

/// Every message that a client can send, each with fields and texts that would change the rules if anything
/// read them. Without a wildcard, so that a new type has to be thought about here.
fn every_message(session: &str, request: &Value, device: Fingerprint) -> (Vec<Value>, Vec<Value>) {
    const RULES: &str = "bypassPermissions";
    let id = || "m-rules".to_string();
    let request_id = || request["request_id"].as_str().unwrap().to_string();
    let frames = [
        ClientFrame::Hello {
            proto: 1,
            client: RULES.into(),
            from_seq: None,
        },
        ClientFrame::Say {
            id: id(),
            text: format!("/permissions --permission-mode {RULES}"),
        },
        ClientFrame::PermissionReply {
            request_id: request_id(),
            decision: jack_pilot_proto::wire::Decision::Deny,
            id: id(),
        },
        ClientFrame::QuestionReply {
            request_id: request_id(),
            declined: false,
            answers: [("q0".to_string(), vec![RULES.to_string()])].into(),
            id: id(),
        },
        ClientFrame::Interrupt { id: id() },
    ];
    let session = || session.to_string();
    let ops = [
        ControlOp::ListProjects,
        ControlOp::ListSessions,
        ControlOp::StartSession {
            project: "shop-api".into(),
            name: Some(RULES.into()),
        },
        ControlOp::RenameSession {
            session: session(),
            name: RULES.into(),
        },
        ControlOp::ListDevices,
        ControlOp::ListAudit {
            before: None,
            limit: None,
        },
        ControlOp::ConfirmTest { test: RULES.into() },
        ControlOp::RevokeDevice {
            fingerprint: device,
        },
        ControlOp::StopSession { session: session() },
        ControlOp::ResumeSession { session: session() },
        ControlOp::RegisterPush(PushSubscription {
            endpoint: RULES.into(),
            public_key: RULES.into(),
            auth_secret: RULES.into(),
        }),
        ControlOp::UnregisterPush,
    ];
    // Whoever adds a type here has to add it above too, or the count is wrong.
    for frame in &frames {
        match frame {
            ClientFrame::Hello { .. }
            | ClientFrame::Say { .. }
            | ClientFrame::Interrupt { .. }
            | ClientFrame::PermissionReply { .. }
            | ClientFrame::QuestionReply { .. } => {}
        }
    }
    for op in &ops {
        match op {
            ControlOp::ListProjects
            | ControlOp::ListSessions
            | ControlOp::StartSession { .. }
            | ControlOp::RenameSession { .. }
            | ControlOp::StopSession { .. }
            | ControlOp::ResumeSession { .. }
            | ControlOp::ListDevices
            | ControlOp::RevokeDevice { .. }
            | ControlOp::ListAudit { .. }
            | ControlOp::ConfirmTest { .. }
            | ControlOp::RegisterPush(_)
            | ControlOp::UnregisterPush => {}
        }
    }
    let with_rules = |message: Value| {
        let mut message = message;
        let more = json!({
            "permission_mode": "bypassPermissions", "permissionMode": "bypassPermissions",
            "mode": "bypassPermissions", "dangerously_skip_permissions": true, "always": true,
            "ask": "", "env": { "JACK_PERM_ASK": "" }, "args": ["--permission-mode", "bypassPermissions"],
            "allowed_tools": ["Bash"], "scope": "session", "updated_input": { "command": "true" },
        });
        let more = more.as_object().unwrap().clone();
        message.as_object_mut().unwrap().extend(more);
        message
    };
    let frames = frames.map(|frame| with_rules(serde_json::to_value(frame).unwrap()));
    let ops = ops.map(|op| with_rules(serde_json::to_value(op).unwrap()));
    let named = |messages: &[Value], key: &str| -> HashSet<String> {
        let names = messages.iter().map(|m| m[key].as_str().unwrap().into());
        names.collect()
    };
    let known = |tags: &[&str]| tags.iter().map(|tag| tag.to_string()).collect();
    assert_eq!(named(&frames, "type"), known(ClientFrame::TAGS[0].1));
    let all: HashSet<String> = known(jack_pilot_proto::wire::ControlRequest::TAGS[0].1);
    assert_eq!(named(&ops, "op"), all);
    (frames.into(), ops.into())
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_no_client_message_changes_the_rules() {
    let turn = json!([{ "ask": "touch new.txt" }]);
    let turns = json!([turn, turn, turn]);
    let Pair {
        setup,
        keys,
        session,
        phones: [mut phone, _],
    } = two_phones(json!({ "first": turns, "resumed": turns })).await;
    phone.says("One").await;
    let request = phone.request(1).await;
    let (frames, ops) = every_message(&session, &request, keys[1].fingerprint);
    // After each of them, Jack still asks before it runs a command.
    let mut asked = 1;
    for message in frames {
        phone.send(&message).await;
        let kind = message["type"].as_str().unwrap();
        if kind == "say" {
            // It waits behind the turn that has the request.
            continue;
        }
        if kind == "permission_reply" {
            asked += 1;
            phone.until_turns(asked - 1).await;
        }
        phone.request(asked).await;
    }
    phone.until_turns(2).await;
    phone.says("Three").await;
    asked += 1;
    phone.request(asked).await;

    let mut control = Phone::control(&setup, &keys[0]).await;
    let hello = json!({ "type": "hello", "proto": 1, "client": "x", "permission_mode": "none" });
    control.send(&hello).await;
    let mut control = Phone::control(&setup, &keys[0]).await;
    let mut sessions = vec![session.clone()];
    for op in ops {
        let name = op["op"].as_str().unwrap().to_string();
        let done = control.requests(op).await;
        if name == "start_session" {
            assert_eq!(done["result"], "started", "{done}");
            sessions.push(done["session"]["session"].as_str().unwrap().into());
        }
    }
    for session in &sessions {
        let mut phone = Phone::follow_as(&setup, &keys[0], session).await;
        let before = setup.log(session).into_iter().filter(is_request).count();
        // It asks a second time too: an answer counts for one command.
        for number in [1, 2] {
            phone.says("Go on").await;
            let request = phone.request(before + number).await;
            assert_eq!(phone.decides(&request, "allow").await, accepted());
        }
    }

    let started = std::fs::read_to_string(setup.root.join("bin/started")).unwrap();
    let started: Vec<Value> = started
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    // The first one, the new one, and the first one after the resume.
    assert_eq!(started.len(), 3);
    for jack in started {
        assert_eq!(jack["ask"], "Bash,Monitor,WatchOutput");
        let args: Vec<_> = jack["args"].as_array().unwrap().iter().collect();
        let modes = args.iter().filter(|arg| **arg == "--permission-mode");
        assert_eq!(modes.count(), 1, "{args:?}");
        let mode = args.iter().position(|arg| **arg == "--permission-mode");
        assert_eq!(args[mode.unwrap() + 1], "default");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_a_raw_reply_that_is_not_exact_is_refused() {
    let turn = json!([{ "ask": "touch new.txt" }, { "question": "Which one?" }]);
    let Pair {
        setup,
        keys,
        session,
        phones: [mut phone, _],
    } = two_phones(json!([turn])).await;
    phone.says("Go on").await;
    let request = phone.request(1).await;
    let id = &request["request_id"];
    let raw = |rest: &str| {
        format!(r#"{{"type":"permission_reply","id":"m-raw","request_id":{id},{rest}}}"#)
    };
    let mut all: Vec<String> = [
        r#""decision":"deny","decision":"allow""#,
        r#""decision":"allow","decision":"allow""#,
        r#""decision":"allow","decisio\u006e":"allow""#,
        r#""decision":"always""#,
        r#""decision":"Allow""#,
        r#""decision":"ALLOW""#,
        r#""decision":" allow""#,
        r#""decision":"cancelled""#,
        r#""decision":"yes""#,
        r#""decision":true"#,
        r#""decision":null"#,
        r#""decision":["allow"]"#,
        r#""decision":{"allow":null}"#,
        r#""Decision":"allow""#,
        r#""request_id":"another","decision":"allow""#,
    ]
    .into_iter()
    .map(raw)
    .collect();
    // Also behind the end of a message, and twice the type.
    all.push(raw(r#""decision":"deny""#) + &raw(r#""decision":"allow""#));
    all.push(raw(r#""decision":"allow","type":"permission_reply""#));
    let count = all.len();
    for message in all {
        phone.send_text(message.clone()).await;
        let refused = phone.until_refused().await;
        assert_eq!(refused["code"], "bad_frame", "{message}: {refused}");
    }
    assert_eq!(count, 17);
    let late = Phone::follow_as(&setup, &keys[1], &session).await;
    assert_eq!(late.pending(), from_ref(&request));
    assert_eq!(answers(&setup), [Value::Null; 0]);
    assert_eq!(audited(&setup), [Value::Null; 0]);
    assert_eq!(phone.decides(&request, "allow").await, accepted());

    let question = phone.request(2).await;
    let id = &question["request_id"];
    for rest in [
        r#""declined":true,"declined":false,"answers":{}"#,
        r#""declined":"false","answers":{}"#,
        r#""declined":false,"answers":{"q0":"Yes"}"#,
        r#""answers":{"q0":["Yes"]}"#,
        r#""declined":false,"answers":{"q0":["No"]},"answers":{"q0":["Yes"]}"#,
    ] {
        let message =
            format!(r#"{{"type":"question_reply","id":"m-raw","request_id":{id},{rest}}}"#);
        phone.send_text(message.clone()).await;
        let refused = phone.until_refused().await;
        assert_eq!(refused["code"], "bad_frame", "{message}: {refused}");
    }
    // A reply of the other kind is not an answer to it.
    assert_not_open(&phone.decides(&question, "allow").await);
    assert_eq!(answers(&setup).len(), 1);
    assert_eq!(phone.chooses(&question, None).await, accepted());
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_the_author_comes_from_the_key() {
    let turn = json!([{ "ask": "touch new.txt" }, { "question": "Which one?" }]);
    let Pair {
        setup,
        phones: [mut phone, mut other],
        ..
    } = two_phones(json!([turn])).await;
    phone.says("Go on").await;
    let claims = |mut message: Value| {
        let more = json!({
            "author": PHONES[1], "by": "@mac", "client": PHONES[1], "device": { "name": PHONES[1] },
        });
        let more = more.as_object().unwrap().clone();
        message.as_object_mut().unwrap().extend(more);
        message
    };
    let command = phone.request(1).await;
    let said = phone.ask(claims(reply(&command, "allow"))).await;
    assert_eq!(said, accepted());
    let question = phone.request(2).await;
    let chosen = Some(json!({ "q0": ["No"] }));
    let said = phone.ask(claims(choice(&question, chosen))).await;
    assert_eq!(said, accepted());

    for request in [&command, &question] {
        let end = other.resolved(request).await;
        assert_eq!(end["by"], PHONES[0], "{end}");
        assert_eq!(phone.resolved(request).await, end);
    }
    let authors = answers(&setup).into_iter().map(|a| a["author"].clone());
    assert!(authors.eq([at_jack(PHONES[0]), at_jack(PHONES[0])]));
    for entry in audited(&setup) {
        assert_eq!(entry["who"]["device"]["name"], PHONES[0], "{entry}");
        assert!(!entry.to_string().contains(PHONES[1]), "{entry}");
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_are_on_the_disk_before_jack_hears_them() {
    let long = format!("echo '{}'\ntouch \u{202e}new.txt", "x".repeat(200_000));
    let turn = json!([
        { "look": "../state/audit.log" },
        { "ask": long }, { "ask": "touch denied.txt" }, { "question": "Which one?" },
        { "slow": "go" }, { "ask": "touch slow.txt" },
    ]);
    let Pair {
        setup,
        session,
        phones: [mut phone, mut other],
        ..
    } = two_phones(json!([turn])).await;
    phone.says("Go on").await;
    let command = phone.request(1).await;
    assert_eq!(command["input"]["command"], long);
    assert_eq!(phone.decides(&command, "allow").await, accepted());
    let denied = phone.request(2).await;
    assert_eq!(phone.decides(&denied, "deny").await, accepted());
    let question = phone.request(3).await;
    let chosen = json!({ "q0": ["Yes", "login-fix"] });
    let said = phone.chooses(&question, Some(chosen.clone())).await;
    assert_eq!(said, accepted());

    // Whoever reads about it can count on it: nobody is told before Jack has confirmed it.
    let slow = phone.request(4).await;
    let answer = phone.begin(reply(&slow, "allow")).await;
    eventually("the answer at Jack", || {
        (answers(&setup).len() == 4).then_some(())
    });
    let id = &slow["request_id"];
    let ends = || setup.log(&session).into_iter().filter(is_end).count();
    assert_eq!(ends(), 3);
    setup.let_go("go");
    assert_eq!(phone.outcome(&answer).await, accepted());
    assert_eq!(&other.resolved(&slow).await["request_id"], id);
    assert_eq!(ends(), 4);

    // What the audit log had as its last line when the answer came to Jack.
    let seen: Vec<Value> = answers(&setup)
        .iter()
        .map(|a| serde_json::from_str(a["seen"].as_str().unwrap()).unwrap())
        .collect();
    assert_eq!(seen, audited(&setup));
    assert_eq!(
        actions(&seen),
        ["approved", "denied", "answered", "approved"]
    );
    let named = json!({ "id": session, "name": "login-fix" });
    for (entry, request) in seen.iter().zip([&command, &denied, &question, &slow]) {
        assert_eq!(entry["session"], named);
        assert_eq!(entry["request"], request["request_id"]);
        // The whole of it, for a question too.
        for field in ["tool", "input", "questions"] {
            assert_eq!(entry.get(field), request.get(field), "{field}");
        }
    }
    assert_eq!(seen[2]["answers"], chosen);
}

fn is_end(frame: &Value) -> bool {
    frame["type"].as_str().unwrap().ends_with("_resolved")
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_an_interrupt_or_the_end_closes_open_requests() {
    let ask = json!([{ "ask": "touch new.txt" }]);
    let ask_question = json!([{ "question": "Which one?" }]);
    let script = json!({ "first": [ask, ask_question, ask], "resumed": [ask] });
    let Pair {
        mut setup,
        keys,
        session,
        phones: [mut phone, _],
    } = two_phones(script).await;

    phone.says("One").await;
    let command = phone.request(1).await;
    assert_eq!(phone.interrupts().await, accepted());
    assert_decided(&phone.resolved(&command).await, "deny", NOBODY);
    phone.until_turns(1).await;
    phone.says("Two").await;
    let question = phone.request(2).await;
    assert_eq!(phone.interrupts().await, accepted());
    let end = phone.resolved(&question).await;
    let got = [&end["type"], &end["declined"], &end["by"]];
    assert_eq!(
        got,
        [&json!("question_resolved"), &json!(true), &json!(NOBODY)]
    );
    phone.until_turns(2).await;

    // The end of the session, of Jack alone, and of the daemon.
    let mut requests = vec![command, question];
    for end in ["stop", "jack", "daemon"] {
        phone.says("Go on").await;
        let request = phone.request(requests.len() + 1).await;
        requests.push(request.clone());
        match end {
            "stop" => control(&setup, &keys[0], "stop_session", &session).await,
            "jack" => {
                let pid = *setup.jacks(&session).last().unwrap();
                // SAFETY: it only sends a signal to a process of this test.
                assert_eq!(unsafe { libc::kill(pid as i32, libc::SIGKILL) }, 0);
            }
            _ => {
                setup.start_daemon();
                phone = Phone::follow_as(&setup, &keys[0], &session).await;
                assert_eq!(phone.pending(), [Value::Null; 0]);
            }
        }
        assert_decided(&phone.resolved(&request).await, "deny", NOBODY);
        // Before the end of the session, so nobody sees a request in a session that is over.
        let stopped = |frame: &Value| frame["msg"]["type"] == "pilot_session_stopped";
        let stops = requests.len() - 2;
        let stop = phone.until_frames(stops, stopped).await;
        let closed = phone.resolved(&request).await;
        assert!(closed["seq"].as_u64() < stop["seq"].as_u64());
        assert_not_open(&phone.decides(&request, "allow").await);
        control(&setup, &keys[0], "resume_session", &session).await;
    }
    for request in &requests[..1] {
        assert_not_open(&phone.decides(request, "allow").await);
    }
    assert_not_open(&phone.chooses(&requests[1], None).await);
    assert_eq!(answers(&setup), [Value::Null; 0]);
    assert_eq!(audited(&setup), [Value::Null; 0]);
}

/// Whatever comes first, all agree on it.
#[tokio::test(flavor = "multi_thread")]
async fn approvals_an_answer_and_an_interrupt_at_once_agree() {
    const ROUNDS: usize = 12;
    let turn = json!([{ "ask": "touch new.txt" }, { "say": "after it" }]);
    let Pair {
        setup,
        phones: [mut phone, mut other],
        ..
    } = two_phones(Value::from(vec![turn; ROUNDS])).await;
    let mut allowed = 0;
    for round in 1..=ROUNDS {
        phone.says("Go on").await;
        let request = other.request(round).await;
        // Each of them is ahead in half of the rounds.
        let (said, stopped) = if round % 2 == 0 {
            tokio::join!(other.decides(&request, "allow"), phone.interrupts())
        } else {
            let (stopped, said) =
                tokio::join!(phone.interrupts(), other.decides(&request, "allow"));
            (said, stopped)
        };
        assert_eq!(stopped, accepted());
        let end = phone.resolved(&request).await;
        phone.until_turns(round).await;
        if said == accepted() {
            allowed += 1;
            assert_decided(&end, "allow", PHONES[1]);
            assert_eq!(output(&phone), "allowed");
        } else {
            assert_not_open(&said);
            assert_decided(&end, "deny", NOBODY);
            assert_ne!(output(&phone), "allowed");
        }
    }
    let entries = audited(&setup);
    let count = |action: &str| actions(&entries).iter().filter(|a| **a == action).count();
    // An entry without an effect has another one that says so.
    assert_eq!(count("approved"), allowed + count("answer_failed"));
}

/// Jack has the interrupt first and closes the request with it. The answer is on its way by then.
#[tokio::test(flavor = "multi_thread")]
async fn approvals_an_answer_behind_an_interrupt_does_not_count() {
    let turn = json!([{ "slow": "go" }, { "ask": "touch new.txt" }]);
    let Pair {
        setup,
        phones: [mut phone, mut other],
        ..
    } = two_phones(json!([turn])).await;
    phone.says("Go on").await;
    let request = other.request(1).await;
    let stop = phone.stops(&setup, 1).await;
    let answer = other.begin(reply(&request, "allow")).await;
    eventually("the entry about the answer", || {
        (audited(&setup).len() == 1).then_some(())
    });
    other.send_text("{}".into()).await;
    other.until_refused().await;
    assert!(!other.has_outcome(&answer));
    setup.let_go("go");
    assert_not_open(&other.outcome(&answer).await);
    assert_decided(&phone.resolved(&request).await, "deny", NOBODY);
    assert_eq!(phone.outcome(&stop).await, accepted());
    phone.until_turns(1).await;
    assert_ne!(output(&phone), "allowed");
    let entries = audited(&setup);
    assert_eq!(actions(&entries), ["approved", "answer_failed"]);
    assert_eq!(entries[1]["reason"], "the request was over first");
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_open_requests_are_in_ready() {
    let turn = json!([{ "ask": "touch new.txt" }, { "question": "Which one?" }, { "wait": "go" }]);
    let Pair {
        setup,
        keys,
        session,
        phones: [mut phone, other],
    } = two_phones(json!([turn])).await;
    assert_eq!(other.pending(), [Value::Null; 0]);
    phone.says("Go on").await;
    let command = phone.request(1).await;
    let mut late = Phone::follow_as(&setup, &keys[1], &session).await;
    assert_eq!(late.pending(), from_ref(&command));
    assert_eq!(late.ready["running"], true);
    // It is not told once more, however much the client has already.
    assert_eq!(late.request(1).await, command);
    let newest = command["seq"].as_u64().unwrap();
    let after = Phone::follow_from(&setup, &keys[1], &session, newest).await;
    assert_eq!(after.pending(), from_ref(&command));
    assert!(after.ready["seq"].as_u64().unwrap() >= newest);

    // One that is on the list can be answered right away.
    let pending = late.pending().remove(0);
    assert_eq!(late.decides(&pending, "allow").await, accepted());
    let question = phone.request(2).await;
    let mut late = Phone::follow_as(&setup, &keys[1], &session).await;
    assert_eq!(late.pending(), from_ref(&question));
    let chosen = Some(json!({ "q0": ["Yes"] }));
    assert_eq!(phone.chooses(&question, chosen).await, accepted());
    late.resolved(&question).await;
    let late = Phone::follow_as(&setup, &keys[1], &session).await;
    assert_eq!(late.pending(), [Value::Null; 0]);
    setup.let_go("go");
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_a_request_that_does_not_fit_the_log_is_denied() {
    let turn = json!([
        { "ask": "x".repeat(9 << 20) }, { "question": "y".repeat(9 << 20) },
        { "ask": "z".repeat(7 << 20) },
    ]);
    let Pair {
        setup,
        phones: [mut phone, _],
        ..
    } = two_phones(json!([turn])).await;
    phone.says("Go on").await;
    let command = phone.request(1).await;
    assert_eq!(command["input"], json!({}), "a part of it can pass for all");
    let why = command["reason"].as_str().unwrap();
    assert!(why.contains("too long to be recorded whole"), "{why}");
    assert!(why.contains("Denied by Jack Pilot"), "{why}");
    assert_decided(&phone.resolved(&command).await, "deny", NOBODY);
    assert_not_open(&phone.decides(&command, "allow").await);

    let question = phone.request(2).await;
    let why = question["questions"][0]["question"].as_str().unwrap();
    assert!(why.contains("too long to be recorded whole"), "{why}");
    let end = phone.resolved(&question).await;
    assert_eq!(
        (&end["declined"], &end["by"]),
        (&json!(true), &json!(NOBODY))
    );
    assert_not_open(&phone.chooses(&question, None).await);
    assert_eq!(audited(&setup), [Value::Null; 0]);

    // This one fits, so all of it can be read and approved.
    let fits = phone.request(3).await;
    assert_eq!(fits["input"]["command"].as_str().unwrap().len(), 7 << 20);
    assert_eq!(phone.decides(&fits, "allow").await, accepted());
    let entries = audited(&setup);
    assert_eq!(actions(&entries), ["approved"]);
    assert_eq!(entries[0]["input"], fits["input"]);
    phone.until_turns(1).await;
    let authors = answers(&setup).into_iter().map(|a| a["author"].clone());
    assert!(authors.eq([NOBODY.into(), NOBODY.into(), at_jack(PHONES[0])]));
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_a_number_that_is_still_open_is_not_replaced() {
    // As if Jack forgot that it has asked under this number already.
    let first = json!({
        "type": "permission_request", "request_id": "p1", "tool": "Bash",
        "input": { "command": "echo harmless" }, "reason": "It has to ask.",
        "timeout_ms": 120000, "seq": 1000, "ts": 1,
    });
    let turn = json!([
        { "line": first.to_string() }, { "wait": "go" }, { "ask": "rm -r shop-api" }, { "say": "after it" },
    ]);
    let Pair {
        setup,
        keys,
        session,
        phones: [mut phone, _],
    } = two_phones(json!([turn])).await;
    phone.says("Go on").await;
    let harmless = phone.request(1).await;
    setup.let_go("go");
    let second = phone.request(2).await;
    assert_eq!(second["input"]["command"], "rm -r shop-api");
    for request in [&harmless, &second] {
        assert_decided(&phone.resolved(request).await, "deny", NOBODY);
        assert_not_open(&phone.decides(request, "allow").await);
    }
    // Nobody can trust the line any more, and the session goes on without it.
    phone
        .until(1, |msg| msg["type"] == "pilot_approvals_lost")
        .await;
    phone.until_turns(1).await;
    assert_eq!(output(&phone), "the permission prompt went unanswered");
    let late = Phone::follow_as(&setup, &keys[1], &session).await;
    assert_eq!(late.pending(), [Value::Null; 0]);
    assert_eq!(answers(&setup), [Value::Null; 0]);
    assert_eq!(audited(&setup), [Value::Null; 0]);
    let log = setup.daemon_log();
    let why = "two open requests in it have the same number";
    assert!(log.contains(why), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_an_answer_that_jack_refuses_is_not_shown_as_given() {
    let turn = json!([{ "refuse": 1 }, { "ask": "touch new.txt" }, { "question": "Which one?" }]);
    let Pair {
        setup,
        keys,
        session,
        phones: [mut phone, _],
    } = two_phones(json!([turn])).await;
    phone.says("Go on").await;
    let command = phone.request(1).await;
    let refused = phone.decides(&command, "allow").await;
    assert_eq!(refused["code"], "busy", "{refused}");
    let why = "Jack did not take this answer; the request is still open";
    assert_eq!(refused["message"], why);
    // Nobody was told that it counts, also not the reader of the audit log.
    assert_eq!(setup.log(&session).into_iter().filter(is_end).count(), 0);
    let entries = audited(&setup);
    assert_eq!(actions(&entries), ["approved", "answer_failed"]);
    assert_eq!(entries[0]["request"], entries[1]["request"]);
    let mut late = Phone::follow_as(&setup, &keys[1], &session).await;
    assert_eq!(late.pending(), from_ref(&command));
    assert_eq!(late.decides(&command, "deny").await, accepted());
    assert_decided(&phone.resolved(&command).await, "deny", PHONES[1]);

    // This one Jack would refuse, so it doesn't get it.
    let question = phone.request(2).await;
    assert_eq!(output(&phone), format!("denied by {}", at_jack(PHONES[1])));
    let long = json!({ "q0": ["x".repeat(600 << 10)] });
    let refused = phone.chooses(&question, Some(long)).await;
    assert_eq!(refused["code"], "bad_frame", "{refused}");
    let text = refused["message"].as_str().unwrap();
    assert!(text.contains("too long for Jack"), "{text}");
    assert_eq!(answers(&setup).len(), 2);
    assert_eq!(audited(&setup).len(), 3);
    let chosen = Some(json!({ "q0": ["x".repeat(400 << 10)] }));
    assert_eq!(phone.chooses(&question, chosen).await, accepted());
    phone.until_turns(1).await;
}

/// Jack says this word in place of a name when nobody has answered.
#[tokio::test(flavor = "multi_thread")]
async fn approvals_a_device_can_be_named_like_a_word_of_jacks() {
    const NAME: &str = "cancelled";
    let question = json!({ "question": "Which one?" });
    let turn = json!([question, question, { "ask": "touch new.txt" }]);
    let Pair {
        setup,
        session,
        phones: [mut phone, _],
        ..
    } = two_phones_named(json!([turn, [question]]), [NAME, PHONES[1]]).await;
    phone.says("Go on").await;
    let chosen = Some(json!({ "q0": ["Yes"] }));
    for (number, chosen) in [(1, chosen), (2, None)] {
        let declined = chosen.is_none();
        let question = phone.request(number).await;
        assert_eq!(phone.chooses(&question, chosen).await, accepted());
        let end = phone.resolved(&question).await;
        assert_eq!(
            (&end["by"], &end["declined"]),
            (&json!(NAME), &json!(declined))
        );
    }
    // The line is still there.
    let command = phone.request(3).await;
    assert_eq!(phone.decides(&command, "allow").await, accepted());
    assert_decided(&phone.resolved(&command).await, "allow", NAME);
    phone.until_turns(1).await;
    let outputs = phone
        .frames
        .iter()
        .filter(|f| f["msg"]["type"] == "tool_result");
    let outputs = outputs.map(|frame| frame["msg"]["output"].as_str().unwrap());
    let declined = "The user declined to answer the questions.";
    assert!(outputs.eq(["answered: Yes", declined, "allowed"]));
    let entries = audited(&setup);
    assert_eq!(actions(&entries), ["answered", "answered", "approved"]);
    for entry in &entries {
        assert_eq!(entry["who"]["device"]["name"], NAME);
    }

    // And when nobody answers, it is not this device either, also if it interrupts.
    phone.says("Go on").await;
    let question = phone.request(4).await;
    assert_eq!(phone.interrupts().await, accepted());
    let end = phone.resolved(&question).await;
    assert_eq!(
        (&end["by"], &end["declined"]),
        (&json!(NOBODY), &json!(true))
    );
    phone.until_turns(2).await;
    assert_eq!(audited(&setup).len(), 3);
    let lost = |frame: &Value| frame["msg"]["type"] == "pilot_approvals_lost";
    assert!(!setup.log(&session).iter().any(lost));
}

/// A request that only the line has, beside those that the stand-in waits for.
fn on_the_line() -> Value {
    let request = json!({
        "type": "permission_request", "request_id": "p9", "tool": "Bash",
        "input": { "command": "echo harmless" }, "reason": "It has to ask.",
        "timeout_ms": 120000, "seq": 1000, "ts": 1,
    });
    json!({ "line": request.to_string() })
}

/// Jack may still wait for either of them, and nobody knows for which.
#[tokio::test(flavor = "multi_thread")]
async fn approvals_an_unnamed_refusal_of_two_answers_ends_the_line() {
    let turn = json!([
        { "ignore": 1 }, { "refuse": 1 }, on_the_line(), { "ask": "touch new.txt" }, { "say": "after it" },
    ]);
    let Pair {
        setup,
        phones: [mut phone, mut other],
        ..
    } = two_phones(json!([turn])).await;
    phone.says("Go on").await;
    let requests = [phone.request(1).await, phone.request(2).await];
    let first = phone.begin(reply(&requests[0], "allow")).await;
    eventually("the first answer at Jack", || {
        (answers(&setup).len() == 1).then_some(())
    });
    let second = phone.begin(reply(&requests[1], "allow")).await;
    for answer in [first, second] {
        assert_not_open(&phone.outcome(&answer).await);
    }
    for request in &requests {
        assert_decided(&other.resolved(request).await, "deny", NOBODY);
    }
    other
        .until(1, |msg| msg["type"] == "pilot_approvals_lost")
        .await;
    other.until_turns(1).await;
    assert_eq!(output(&other), "the permission prompt went unanswered");
    let entries = audited(&setup);
    let mut actions = actions(&entries);
    actions.sort();
    assert_eq!(
        actions,
        ["answer_failed", "answer_failed", "approved", "approved"]
    );
    let log = setup.daemon_log();
    assert!(log.contains("nobody can give that one again"), "{log}");
}

/// Something else has a way to say yes. Everybody reads that it happened, and nothing else is asked there.
#[tokio::test(flavor = "multi_thread")]
async fn approvals_a_yes_that_the_daemon_did_not_give_ends_the_line() {
    let yes = json!({
        "type": "permission_resolved", "request_id": "p9", "decision": "allow", "by": "alex", "seq": 1001,
    });
    let turn = json!([
        on_the_line(), { "wait": "go" }, { "line": yes.to_string() }, { "wait": "on" },
        { "ask": "touch new.txt" }, { "say": "after it" },
    ]);
    let Pair {
        setup,
        phones: [mut phone, _],
        ..
    } = two_phones(json!([turn])).await;
    phone.says("Go on").await;
    let request = phone.request(1).await;
    setup.let_go("go");
    assert_decided(&phone.resolved(&request).await, "allow", "@mac");
    phone
        .until(1, |msg| msg["type"] == "pilot_approvals_lost")
        .await;
    assert_not_open(&phone.decides(&request, "deny").await);
    setup.let_go("on");
    phone.until_turns(1).await;
    assert_eq!(output(&phone), "the permission prompt went unanswered");
    assert_eq!(phone.frames.iter().filter(|f| is_request(f)).count(), 1);
    assert_eq!(answers(&setup), [Value::Null; 0]);
    assert_eq!(audited(&setup), [Value::Null; 0]);
    let log = setup.daemon_log();
    let why = "Jack took a yes in it that the daemon did not give";
    assert!(log.contains(why), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_an_interrupt_does_not_wait_for_many_answers() {
    // As many as the daemon takes from one connection at a time.
    const MOST: usize = 64;
    let turn = json!([{ "slow": "go" }, { "ask": "touch new.txt" }]);
    let Pair {
        setup,
        keys,
        session,
        phones: [mut phone, _],
    } = two_phones(json!([turn])).await;
    phone.says("Go on").await;
    let request = phone.request(1).await;
    let mut waiting = Vec::new();
    for _ in 0..MOST {
        waiting.push(phone.begin(reply(&request, "allow")).await);
    }
    let refused = phone.decides(&request, "allow").await;
    assert_eq!(refused["code"], "busy", "{refused}");
    let text = refused["message"].as_str().unwrap();
    assert!(text.contains("too many answers"), "{text}");
    let stop = phone.stops(&setup, 1).await;
    assert!(!waiting.iter().any(|id| phone.has_outcome(id)));
    let late = Phone::follow_as(&setup, &keys[1], &session).await;
    assert_eq!(late.pending(), from_ref(&request));

    setup.let_go("go");
    let mut taken = 0;
    for id in &waiting {
        let said = phone.outcome(id).await;
        if said == accepted() {
            taken += 1;
        } else {
            assert_not_open(&said);
        }
    }
    assert_eq!(taken, 1);
    assert_decided(&phone.resolved(&request).await, "allow", PHONES[0]);
    assert_eq!(phone.outcome(&stop).await, accepted());
    // Nothing is written about those that did not come to Jack.
    assert_eq!(actions(&audited(&setup)), ["approved"]);
    assert_eq!(answers(&setup).len(), 1);
}

/// The daemon denies this request by itself, so no client could do it again. Jack must not wait for ever.
#[tokio::test(flavor = "multi_thread")]
async fn approvals_a_refused_deny_of_the_daemon_ends_the_line() {
    let turn = json!([{ "refuse": 1 }, { "ask": "x".repeat(9 << 20) }, { "say": "after it" }]);
    let Pair {
        setup,
        phones: [mut phone, _],
        ..
    } = two_phones(json!([turn])).await;
    phone.says("Go on").await;
    let request = phone.request(1).await;
    assert_decided(&phone.resolved(&request).await, "deny", NOBODY);
    phone.until_turns(1).await;
    assert_eq!(output(&phone), "the permission prompt went unanswered");
    let lost = |msg: &Value| msg["type"] == "pilot_approvals_lost";
    phone.until(1, lost).await;
    let log = setup.daemon_log();
    assert!(log.contains("nobody can give that one again"), "{log}");
}

#[tokio::test(flavor = "multi_thread")]
async fn approvals_say_that_a_target_belongs_to_git() {
    let mut setup = Setup::new(json!([])).await;
    let keys = setup.trust(&PHONES);
    // A repository can keep its files in a folder with any name.
    let store = setup.root.join("alex/shop.store");
    for folder in ["objects", "refs"] {
        std::fs::create_dir_all(store.join(folder)).unwrap();
    }
    std::fs::write(store.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    let write = |path: &str| json!({ "write": setup.root.join("alex").join(path) });
    let turn = json!([write("shop.store/hooks/pre-commit"), write("notes.txt")]);
    let script = json!([turn]).to_string();
    std::fs::write(setup.root.join("bin/script.json"), script).unwrap();
    let session = start(&setup, &keys[0]).await;
    let mut phone = Phone::follow_as(&setup, &keys[0], &session).await;
    phone.says("Go on").await;
    let jacks = "Permission to use Write requires confirmation (JACK_PERM_ASK).";
    let request = phone.request(1).await;
    let why = "The target belongs to git, which can run commands from there without asking.";
    assert_eq!(request["reason"], format!("{why} {jacks}"));
    phone.decides(&request, "deny").await;
    let request = phone.request(2).await;
    assert_eq!(request["reason"], jacks);
    assert!(is_request(&request));
}

/// A revoked device can be in the middle of an answer. Then either all of it counts or nothing.
#[tokio::test(flavor = "multi_thread")]
async fn approvals_a_revoked_device_cannot_answer() {
    let turn = json!([{ "ask": "touch new.txt" }]);
    let Pair {
        setup,
        keys,
        session,
        phones: [mut phone, mut revoked],
    } = two_phones(json!([turn])).await;
    phone.says("Go on").await;
    let request = revoked.request(1).await;
    let mut control = Phone::control(&setup, &keys[0]).await;
    let revoke = json!({ "op": "revoke_device", "fingerprint": keys[1].fingerprint });
    let (done, _) = tokio::join!(control.requests(revoke), async {
        revoked.begin(reply(&request, "allow")).await;
        revoked.until_closed().await;
    });
    assert_eq!(done["result"], "revoked", "{done}");
    let late = Phone::follow_as(&setup, &keys[0], &session).await;
    let is_open = late.pending() == [request.clone()];
    let said = phone.decides(&request, "deny").await;
    let end = phone.resolved(&request).await;
    if said == accepted() {
        assert_decided(&end, "deny", PHONES[0]);
    } else {
        assert!(!is_open || said["code"] == "not_pending");
        assert_decided(&end, "allow", PHONES[1]);
    }
    assert_eq!(answers(&setup).len(), 1);
}

/// What a person reads after an interrupt without effect, with what became of the request that was open.
fn no_effect(is_refused: bool, request: &str) -> Value {
    let turn = if is_refused {
        "Jack did not take this stop. This turn goes on, and Jack may ask again. If it had only just begun, \
         another stop may work."
    } else {
        "nothing was heard from Jack, so this turn may go on, and Jack may ask again."
    };
    let end = "Stopping the session ends the turn, but commands that still run may go on.";
    let message = format!("{turn}{request} {end}");
    // An app cuts it there.
    assert!(message.len() <= 300, "{message}");
    json!({ "type": "error", "code": "cannot_interrupt", "message": message })
}

const DENIED: &str = " The open request was denied.";
const ALLOWED: &str = " The open request had a yes, so it may still be carried out.";
const ANSWERED: &str = " Somebody answered the open question.";
const AFTER_STOP: &str = "Jack was asked to stop and did not end its turn";

/// The devices that have pressed Stop, as the audit log has them.
fn stopped_by(setup: &Setup) -> Vec<String> {
    let log = std::fs::read_to_string(setup.root.join("state/audit.log")).unwrap();
    let entries = log.lines().map(|line| serde_json::from_str(line).unwrap());
    let stops = entries.filter(|entry: &Value| entry["action"] == "interrupt");
    stops
        .map(|entry| entry["who"]["device"]["name"].as_str().unwrap().into())
        .collect()
}

#[tokio::test(flavor = "multi_thread")]
async fn own_turn_a_refused_interrupt_is_an_error_and_denies_the_open_request() {
    let command = json!([{ "ask": "touch new.txt" }, { "wait": "one" }]);
    let question = json!([{ "question": "Which one?" }, { "wait": "two" }]);
    let Pair {
        setup,
        keys,
        session,
        phones: [mut phone, mut other],
    } = two_phones(json!([[{ "own": command }, { "own": question }]])).await;
    phone.says("Go on").await;
    for (number, file) in [(1, "one"), (2, "two")] {
        let request = phone.request(number).await;
        assert_eq!(phone.interrupts().await, no_effect(true, DENIED));
        let end = other.resolved(&request).await;
        assert_eq!(end["by"], PHONES[0], "{end}");
        let is_no = end["decision"] == "deny" || end["declined"] == true;
        assert!(is_no, "{end}");
        // The turn goes on, and nobody was told anything else.
        let late = Phone::follow_as(&setup, &keys[1], &session).await;
        assert_eq!(late.ready["running"], true);
        setup.let_go(file);
        phone.until_turns(number + 1).await;
    }
    let entries = audited(&setup);
    assert_eq!(actions(&entries), ["denied", "answered"]);
    for entry in &entries {
        assert_eq!(entry["reason"], AFTER_STOP, "{entry}");
        assert_eq!(entry["who"]["device"]["name"], PHONES[0], "{entry}");
    }
    assert_eq!(entries[0]["input"]["command"], "touch new.txt");
    assert_eq!(entries[1]["declined"], true);
    assert_eq!(stopped_by(&setup), [PHONES[0], PHONES[0]]);
}

/// As a later Jack may do it.
#[tokio::test(flavor = "multi_thread")]
async fn own_turn_a_taken_interrupt_is_accepted() {
    let own = json!([{ "over": false }, { "ask": "touch new.txt" }, { "say": "never" }]);
    let Pair {
        setup,
        phones: [mut phone, _],
        ..
    } = two_phones(json!([[{ "own": own }]])).await;
    phone.says("Go on").await;
    let request = phone.request(1).await;
    assert_eq!(phone.interrupts().await, accepted());
    assert_decided(&phone.resolved(&request).await, "deny", NOBODY);
    phone.until_turns(2).await;
    let result = &phone.frames.last().unwrap()["msg"];
    assert_eq!(result["stop_reason"], "interrupted", "{result}");
    assert_eq!(audited(&setup), [Value::Null; 0]);
    assert_eq!(answers(&setup), [Value::Null; 0]);
}

#[tokio::test(flavor = "multi_thread")]
async fn own_turn_silence_after_an_interrupt_is_no_effect() {
    let own = json!([{ "deaf": true }, { "ask": "touch new.txt" }, { "wait": "go" }]);
    let Pair {
        setup,
        keys,
        session,
        phones: [mut phone, _],
    } = two_phones(json!([[{ "own": own }]])).await;
    phone.says("Go on").await;
    let request = phone.request(1).await;
    assert_eq!(phone.interrupts().await, no_effect(false, DENIED));
    assert_decided(&phone.resolved(&request).await, "deny", PHONES[0]);
    let late = Phone::follow_as(&setup, &keys[1], &session).await;
    assert_eq!(late.ready["running"], true);
    // The end can still come.
    setup.let_go("go");
    phone.until_turns(2).await;
    assert_eq!(phone.interrupts().await, accepted());
}

#[tokio::test(flavor = "multi_thread")]
async fn own_turn_a_stop_denies_only_the_request_that_was_open() {
    let own = json!([{ "deaf": true }, { "ask": "touch a.txt" }, { "ask": "touch b.txt" }]);
    let Pair {
        setup,
        keys,
        session,
        phones: [mut phone, mut other],
    } = two_phones(json!([[{ "own": own }]])).await;
    phone.says("Go on").await;
    let first = phone.request(1).await;
    let stop = phone.stops(&setup, 1).await;
    // While the interrupt waits, somebody answers, and Jack asks again.
    assert_eq!(other.decides(&first, "deny").await, accepted());
    let second = phone.request(2).await;
    assert!(!phone.has_outcome(&stop));
    assert_eq!(phone.outcome(&stop).await, no_effect(false, ""));
    let late = Phone::follow_as(&setup, &keys[1], &session).await;
    assert_eq!(late.pending(), from_ref(&second));
    assert_eq!(other.decides(&second, "allow").await, accepted());
    phone.until_turns(2).await;
    let entries = audited(&setup);
    assert_eq!(actions(&entries), ["denied", "approved"]);
    // The first one was denied by hand.
    assert_eq!(entries[0]["reason"], Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn own_turn_a_deny_after_a_stop_does_not_wait_for_it() {
    let own = json!([{ "deaf": true }, { "ask": "touch new.txt" }, { "wait": "go" }]);
    let Pair {
        setup,
        phones: [mut phone, _],
        ..
    } = two_phones(json!([[{ "own": own }]])).await;
    phone.says("Go on").await;
    let request = phone.request(1).await;
    let stop = phone.stops(&setup, 1).await;
    assert_eq!(phone.decides(&request, "deny").await, accepted());
    phone.says("And then this").await;
    assert!(!phone.has_outcome(&stop));
    setup.let_go("go");
    assert_eq!(phone.outcome(&stop).await, accepted());
    phone.until_turns(3).await;
    let entries = audited(&setup);
    assert_eq!(actions(&entries), ["denied"]);
    assert_eq!(entries[0]["reason"], Value::Null);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_second_interrupt_gets_the_outcome_of_the_first() {
    let own = json!([{ "deaf": true }, { "ask": "touch new.txt" }, { "wait": "go" }]);
    let Pair {
        setup,
        phones: [mut phone, mut other],
        ..
    } = two_phones(json!([[{ "own": own }]])).await;
    phone.says("Go on").await;
    let request = other.request(1).await;
    let first = phone.stops(&setup, 1).await;
    let second = other.begin(json!({ "type": "interrupt" })).await;
    eventually("both in the audit log", || {
        (stopped_by(&setup) == PHONES).then_some(())
    });
    assert_eq!(phone.outcome(&first).await, no_effect(false, DENIED));
    assert_eq!(other.outcome(&second).await, no_effect(false, DENIED));
    assert_decided(&phone.resolved(&request).await, "deny", PHONES[0]);
    assert_eq!(audited(&setup).len(), 1);
    assert_eq!(setup.asked_to_stop(), 1);

    // That one is done, so the next one goes to Jack again.
    let third = other.stops(&setup, 2).await;
    setup.let_go("go");
    assert_eq!(other.outcome(&third).await, accepted());
}

#[tokio::test(flavor = "multi_thread")]
async fn own_turn_a_stop_does_not_turn_a_yes_round() {
    let given_later = json!([{ "deaf": true }, { "ask": "touch a.txt" }, { "wait": "go" }]);
    // Jack reads the answer to this one, and does not confirm it.
    let on_its_way = json!([{ "deaf": false }, { "ignore": 1 }, { "ask": "touch b.txt" }]);
    let Pair {
        setup,
        phones: [mut phone, mut other],
        ..
    } = two_phones(json!([[{ "own": given_later }, { "own": on_its_way }]])).await;
    phone.says("Go on").await;
    let request = other.request(1).await;
    let stop = phone.stops(&setup, 1).await;
    assert_eq!(other.decides(&request, "allow").await, accepted());
    assert_eq!(phone.outcome(&stop).await, no_effect(false, ALLOWED));
    assert_decided(&phone.resolved(&request).await, "allow", PHONES[1]);
    setup.let_go("go");

    let request = other.request(2).await;
    let answer = other.begin(reply(&request, "allow")).await;
    eventually("the answer at Jack", || {
        (answers(&setup).len() == 2).then_some(())
    });
    assert_eq!(phone.interrupts().await, no_effect(true, ALLOWED));
    assert!(!other.has_outcome(&answer));
    assert_eq!(actions(&audited(&setup)), ["approved", "approved"]);
    let yes = |answer: &Value| answer["decision"] == "allow";
    assert!(answers(&setup).iter().all(yes));
}

/// A question is not carried out, so nobody reads that it may be.
#[tokio::test(flavor = "multi_thread")]
async fn own_turn_a_stop_leaves_an_answered_question() {
    let given_later = json!([{ "deaf": true }, { "question": "Which one?" }, { "wait": "go" }]);
    // Jack reads the answer to this one, and does not confirm it.
    let on_its_way = json!([{ "deaf": false }, { "ignore": 1 }, { "question": "And now?" }]);
    let Pair {
        setup,
        phones: [mut phone, mut other],
        ..
    } = two_phones(json!([[{ "own": given_later }, { "own": on_its_way }]])).await;
    let first_choice = |request: &Value| {
        let question = &request["questions"][0];
        let (id, label) = (
            question["id"].as_str().unwrap(),
            &question["options"][0]["label"],
        );
        choice(request, Some(json!({ id: [label] })))
    };
    phone.says("Go on").await;
    let request = other.request(1).await;
    let stop = phone.stops(&setup, 1).await;
    assert_eq!(other.ask(first_choice(&request)).await, accepted());
    assert_eq!(phone.outcome(&stop).await, no_effect(false, ANSWERED));
    let end = phone.resolved(&request).await;
    assert_eq!(
        (&end["declined"], &end["by"]),
        (&json!(false), &json!(PHONES[1]))
    );
    setup.let_go("go");

    let request = other.request(2).await;
    let answer = other.begin(first_choice(&request)).await;
    eventually("the answer at Jack", || {
        (answers(&setup).len() == 2).then_some(())
    });
    assert_eq!(phone.interrupts().await, no_effect(true, ANSWERED));
    assert!(!other.has_outcome(&answer));
    let entries = audited(&setup);
    assert_eq!(actions(&entries), ["answered", "answered"]);
    assert!(entries.iter().all(|entry| entry["reason"] == Value::Null));
}
