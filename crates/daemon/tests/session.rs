//! A session with the real Jack. The other tests of sessions are beside the code.

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::DirBuilderExt;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::{Duration, Instant};

use jack_pilot::audit::{self, Action, Who};
use jack_pilot::session::{Manager, Prompt, Session, Settings, Times};
use jack_pilot::state::{State, NO_BACKUP_MARK};
use serde_json::{json, Value};

/// Names the folder for the test in a process of its own.
const CHILD_DIR: &str = "JACK_PILOT_SESSION_TEST_DIR";
const PROJECT: &str = "jack-pilot-probe";

/// Answers everything with a short text, after a second.
fn slow_model() -> String {
    fn answer(stream: TcpStream) -> std::io::Result<()> {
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
        reader.read_exact(&mut vec![0; length])?;
        std::thread::sleep(Duration::from_secs(1));
        let events = [
            json!({ "type": "message_start", "message": {
                "id": "msg_pilot", "type": "message", "role": "assistant", "content": [],
                "model": "scripted", "stop_reason": null, "stop_sequence": null,
                "usage": { "input_tokens": 1, "output_tokens": 0 },
            } }),
            json!({ "type": "content_block_start", "index": 0,
                "content_block": { "type": "text", "text": "" } }),
            json!({ "type": "content_block_delta", "index": 0,
                "delta": { "type": "text_delta", "text": "Finished." } }),
            json!({ "type": "content_block_stop", "index": 0 }),
            json!({ "type": "message_delta", "delta": { "stop_reason": "end_turn" },
                "usage": { "input_tokens": 1, "output_tokens": 1 } }),
            json!({ "type": "message_stop" }),
        ];
        let body: String = events
            .iter()
            .map(|e| format!("event: {}\ndata: {e}\n\n", e["type"].as_str().unwrap()))
            .collect();
        write!(
            reader.into_inner(),
            "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        )
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = listener.local_addr().unwrap();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            std::thread::spawn(move || answer(stream));
        }
    });
    format!("http://{address}")
}

fn real_jack() -> PathBuf {
    let path = std::env::var_os("PATH").unwrap();
    std::env::split_paths(&path)
        .map(|dir| dir.join("jack"))
        .find(|p| p.is_file())
        .expect("jack is not installed")
}

/// Makes a home folder and a temporary folder for the process that runs Jack, both in `dir`. In the second
/// one is the project, and only the Jack of this home trusts it.
fn own_home(dir: &Path) -> (PathBuf, PathBuf) {
    let dir = dir.canonicalize().unwrap();
    let (home, tmp) = (dir.join("home"), dir.join("tmp"));
    let (jack, project) = (home.join(".jack"), tmp.join(PROJECT));
    let mut private = std::fs::DirBuilder::new();
    private.mode(0o700).recursive(true);
    for folder in [&jack, &project] {
        private.create(folder).unwrap();
    }
    let trusted = json!([project]).to_string();
    std::fs::write(jack.join("trusted-workspaces.json"), trusted).unwrap();
    (home, tmp)
}

/// The project, if this process has its home and its temporary folder in `dir`. Otherwise it ends here,
/// before Jack could write into the home folder of a person.
fn probe_folder(dir: &Path) -> PathBuf {
    let dir = dir.canonicalize().unwrap();
    let (home, tmp) = (std::env::home_dir().unwrap(), std::env::temp_dir());
    assert_eq!((&home, &tmp), (&dir.join("home"), &dir.join("tmp")));
    assert!(std::env::var_os("JACK_CONFIG_DIR").is_none());
    tmp.join(PROJECT)
}

async fn within<T>(what: impl std::future::Future<Output = T>) -> T {
    let limit = Duration::from_secs(60);
    let done = tokio::time::timeout(limit, what).await;
    done.expect("this took too long")
}

/// All frames so far, as a client gets them.
fn frames(session: &Session) -> Vec<String> {
    let (_, mut follower) = session.follow(0).unwrap();
    let pages = std::iter::from_fn(|| Some(follower.read().unwrap()).filter(|p| !p.is_empty()));
    pages.flatten().collect()
}

/// Jack's own messages.
fn messages(session: &Session) -> Vec<Value> {
    let msg = |frame: &String| serde_json::from_str::<Value>(frame).unwrap()["msg"].take();
    let all = frames(session);
    let own = |msg: &Value| !msg["type"].as_str().unwrap().starts_with("pilot_");
    all.iter().map(msg).filter(own).collect()
}

/// Waits until `count` messages of this type have come.
async fn wait_for(session: &Session, kind: &str, count: usize) {
    let (_, mut follower) = session.follow(0).unwrap();
    let mut found = 0;
    within(async {
        while found < count {
            assert!(follower.wait().await);
            for frame in follower.read().unwrap() {
                let frame: Value = serde_json::from_str(&frame).unwrap();
                found += usize::from(frame["msg"]["type"] == kind);
            }
        }
    })
    .await;
}

#[tokio::test]
#[ignore = "starts the real Jack"]
async fn real_jack_session() {
    // The daemon hands its environment to Jack. So this runs in a process of its own.
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        let dir = tempfile::tempdir().unwrap();
        // Beside the project: no session runs below the state folder.
        let state = dir.path().join("state");
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&state)
            .unwrap();
        // The mark that `tmutil` would leave, so that the daemon never starts it here.
        let mut mark = Command::new("/usr/bin/xattr");
        mark.args(["-w", NO_BACKUP_MARK.to_str().unwrap(), "test"]);
        assert!(mark.arg(&state).status().unwrap().success());
        let (home, tmp) = own_home(dir.path());
        let mut run = Command::new(std::env::current_exe().unwrap());
        run.args(["--exact", "real_jack_session", "--ignored", "--nocapture"])
            .env(CHILD_DIR, dir.path())
            .env("HOME", home)
            .env("TMPDIR", tmp)
            .env("JACK_BASE_URL", slow_model())
            .env("JACK_MODEL", "scripted")
            // Nothing from a test belongs in the user's long-term memory.
            .env("JACK_MEMORY", "off");
        for other in ["JACK_CONFIG_DIR", "JACK_PROVIDER", "JACK_API_KEY"] {
            run.env_remove(other);
        }
        assert!(run.status().unwrap().success());
        return;
    };
    let folder = probe_folder(dir.as_ref());
    let mut state = State::open(&Path::new(&dir).join("state")).unwrap();
    let mut config = state.config().clone();
    config.projects = vec![folder.clone()];
    state.set_config(config).unwrap();
    let settings = Settings {
        jack: real_jack(),
        guard: env!("CARGO_BIN_EXE_jack-pilot").into(),
        times: Times::default(),
    };
    let manager = Manager::open(settings, &state).unwrap();
    let new = manager.new_session(Some("login-fix"), &folder);
    let new = new.unwrap_or_else(|e| panic!("{e}"));
    let id = new.id().to_string();
    let record = |action| state.audit().record(Who::ThisMachine, action).unwrap();
    let named = audit::Session {
        id: &id,
        name: "login-fix",
    };
    let prompt = async |session: &Arc<Session>, text: &'static str| {
        let prompt = Prompt {
            // The two texts differ.
            id: text.replace(' ', "-"),
            text: text.into(),
            author: None,
        };
        let (audit, id) = (state.audit(), id.clone());
        let record = move || {
            let name = "login-fix";
            let session = audit::Session { id: &id, name };
            audit.record(Who::ThisMachine, Action::Prompt { session, text })
        };
        session.prompt(prompt, record).await.unwrap();
    };

    let recorded = record(Action::Started { session: named });
    let session = within(manager.start(recorded, new)).await;
    let session = session.unwrap_or_else(|e| panic!("{}", e.detail()));
    prompt(&session, "Say one word.").await;
    wait_for(&session, "system", 1).await;
    // During the first turn.
    prompt(&session, "Say one more word.").await;
    wait_for(&session, "result", 1).await;
    assert!(*session.in_turn().borrow());
    let mut in_turn = session.in_turn();
    within(in_turn.wait_for(|running| !running)).await.unwrap();

    let all = messages(&session);
    let results: Vec<_> = all.iter().filter(|m| m["type"] == "result").collect();
    assert_eq!(results.len(), 2);
    for result in results {
        assert_eq!(result["subtype"], "success");
        assert_eq!(result["result"], "Finished.");
    }
    let inits = all.iter().filter(|m| m["subtype"] == "init");
    let ids: Vec<_> = inits.map(|m| m["session_id"].clone()).collect();
    assert_eq!(ids, vec![json!(id); 2]);
    // What the daemon relies on when a line is too long to read.
    let begins = |frame: &&String| frame.contains(r#","msg":{"type":"result""#);
    assert_eq!(frames(&session).iter().filter(begins).count(), 2);

    let begin = Instant::now();
    let recorded = record(Action::Stopped { session: named });
    let end = within(session.stop(recorded)).await.unwrap();
    let left = end.leftovers.len();
    println!("stopped in {:?}, {left} processes left", begin.elapsed());
    assert!(end.asked && !end.in_turn);
    assert!(end.status.unwrap().success());
}
