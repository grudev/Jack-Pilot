//! Requests of a real Jack that takes a private line, with the real daemon and a scripted model on this
//! machine. `tests/approvals.rs` has everything that a stand-in can show.

mod common;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::slice::from_ref;
use std::sync::{Arc, Mutex};

use common::phone::{accepted, Phone};
use common::*;
use jack_pilot_proto::Identity;
use serde_json::{json, Value};

/// Where these tests find it.
const REAL_JACK: &str = "JACK_PILOT_BRIDGE_JACK";

/// Answers each question of Jack's turns with the next of these: a command to run, or the end of a turn.
fn scripted_model(answers: Vec<Option<&'static str>>) -> String {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let answers = Arc::new(Mutex::new(answers.into_iter()));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let answers = answers.clone();
            std::thread::spawn(move || answer(stream, || answers.lock().unwrap().next()));
        }
    });
    format!("http://{address}")
}

fn answer(
    stream: TcpStream,
    next: impl Fn() -> Option<Option<&'static str>>,
) -> std::io::Result<()> {
    let mut reader = BufReader::new(stream);
    let mut length = 0;
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line)? == 0 || line == "\r\n" {
            break;
        }
        if let Some((name, value)) = line.split_once(':') {
            if name.eq_ignore_ascii_case("content-length") {
                length = value.trim().parse().unwrap_or(0);
            }
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body)?;
    let request: Value = serde_json::from_slice(&body).unwrap_or_default();
    // Jack also asks for side jobs, which may have only a short answer.
    let is_turn = request["max_tokens"].as_u64() > Some(4096);
    let (block, delta, stop) = match is_turn.then(next).flatten().flatten() {
        Some(command) => (
            json!({ "type": "tool_use", "id": format!("call-{length}"), "name": "Bash", "input": {} }),
            json!({ "type": "input_json_delta", "partial_json":
                json!({ "command": command, "description": "Try it" }).to_string() }),
            "tool_use",
        ),
        None => (
            json!({ "type": "text", "text": "" }),
            json!({ "type": "text_delta", "text": "Finished." }),
            "end_turn",
        ),
    };
    let events = [
        json!({ "type": "message_start", "message": {
            "id": "msg_pilot", "type": "message", "role": "assistant", "content": [],
            "model": "scripted", "stop_reason": null, "stop_sequence": null,
            "usage": { "input_tokens": 1, "output_tokens": 0 },
        } }),
        json!({ "type": "content_block_start", "index": 0, "content_block": block }),
        json!({ "type": "content_block_delta", "index": 0, "delta": delta }),
        json!({ "type": "content_block_stop", "index": 0 }),
        json!({ "type": "message_delta", "delta": { "stop_reason": stop },
            "usage": { "input_tokens": 1, "output_tokens": 1 } }),
        json!({ "type": "message_stop" }),
    ];
    let event = |e: &Value| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap());
    let body: String = events.iter().map(event).collect();
    write!(
        reader.into_inner(),
        "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// A daemon with the real Jack, a paired device and a session of it. `None` without such a Jack.
async fn real(answers: Vec<Option<&'static str>>) -> Option<(Setup, Identity, String)> {
    let Some(jack) = std::env::var_os(REAL_JACK) else {
        println!("LEFT OUT: {REAL_JACK} does not name a Jack that takes a line");
        return None;
    };
    let mut setup = Setup::new(json!([])).await;
    let program = setup.root.join("bin/jack");
    std::fs::remove_file(&program).unwrap();
    let jack = Path::new(&jack).canonicalize().unwrap();
    std::os::unix::fs::symlink(jack, program).unwrap();
    let tmp = setup.root.join("tmp");
    std::fs::create_dir(&tmp).unwrap();
    // The daemon's environment takes only texts that live as long as the test.
    let leak = |text: String| -> &'static str { text.leak() };
    let [model, tmp] = [scripted_model(answers), tmp.to_str().unwrap().into()].map(leak);
    // Nothing of a real Jack's surroundings, and no question to the model that the script does not know.
    setup.model = vec![
        ("JACK_BASE_URL", model),
        ("JACK_MODEL", "example"),
        ("TMPDIR", tmp),
        ("JACK_MEMORY", "off"),
        ("JACK_SAGE_BIN", "/nowhere/sage-gui"),
        ("JACK_VERIFY_GATE", "0"),
        ("JACK_GRAPH", "0"),
        ("JACK_COMPANION", "0"),
        ("JACK_COMPANION_MEMORY", "0"),
        ("JACK_COMPANION_STEER", "0"),
        ("JACK_COMPANION_INTERRUPT", "0"),
        ("JACK_MEMORY_PREFETCH", "0"),
        ("JACK_MEMORY_HOTSET", "0"),
    ];
    let key = setup.trust(&["Phone 1"]).remove(0);
    let start = json!({ "op": "start_session", "project": "shop-api", "name": "login-fix" });
    let started = Phone::control(&setup, &key).await.requests(start).await;
    let id = started["session"]["session"].as_str();
    let id = id.unwrap_or_else(|| panic!("{started}")).to_string();
    Some((setup, key, id))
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
        Some(commands[0]),
        Some(commands[1]),
        None,
        Some(commands[2]),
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
    let Some((mut setup, key, session)) = real(vec![Some("touch new.txt"), None]).await else {
        return;
    };
    let mut phone = Phone::follow_as(&setup, &key, &session).await;
    phone.says("Try it").await;
    let request = phone.request(1).await;
    let note = setup.root.join("state/sessions").join(&session);
    let note = std::fs::read(note.join("jack.json")).unwrap();
    let note: Value = serde_json::from_slice(&note).unwrap();
    let jack = note["pid"].as_u64().unwrap().try_into().unwrap();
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
