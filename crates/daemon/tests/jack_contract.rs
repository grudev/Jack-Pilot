//! What this project needs from Jack, checked with the installed one. After an update of Jack, run
//! `cargo test -p jack-pilot --test jack_contract -- --ignored`, and then see `src/jack/version.rs`.
//!
//! Jack is started like the daemon starts it, but with a home folder of its own and with a scripted model on
//! this machine. So these tests need no Jack settings and no real model, and leave nothing behind. The tests
//! that are not ignored take a stand-in for Jack.

mod common;

use std::ffi::OsString;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, ExitStatus, Stdio};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use jack_pilot::jack::launch::{self, Request, Session};
use jack_pilot::jack::{guard, version};
use serde_json::{json, Value};
use uuid::Uuid;

/// For all that one test waits for. Only reached when something is broken.
const PATIENCE: Duration = Duration::from_secs(90);
/// What the scripted model says when it calls no tool.
const ANSWER: &str = "Marmalade.";
/// The id of the one tool call that it makes.
const CALL: &str = "toolu_contract";

/// A folder with a home for Jack, a project that this Jack trusts, and a state folder for the launch.
struct Place {
    root: PathBuf,
    model: String,
    _dir: tempfile::TempDir,
}

impl Place {
    fn new(model: String) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        for folder in ["home/.jack", "tmp", "state", "shop-api"] {
            std::fs::create_dir_all(root.join(folder)).unwrap();
        }
        let trusted = json!([root.join("shop-api")]).to_string();
        std::fs::write(root.join("home/.jack/trusted-workspaces.json"), trusted).unwrap();
        Self {
            root,
            model,
            _dir: dir,
        }
    }

    /// All that Jack gets, so that nothing in the environment of the tests changes what they see.
    fn env(&self) -> Vec<(OsString, OsString)> {
        let set = [
            ("PATH", "/usr/bin:/bin:/usr/sbin:/sbin"),
            ("JACK_BASE_URL", &self.model),
            ("JACK_MODEL", "scripted"),
            // Nothing from a test belongs in the memory of a person, and no service has to start for it.
            ("JACK_MEMORY", "off"),
            ("JACK_SAGE_BIN", "/nowhere/sage-gui"),
        ]
        .map(|(name, value)| (name.into(), value.into()));
        let own = [("HOME", "home"), ("TMPDIR", "tmp")]
            .map(|(name, folder)| (name.into(), self.root.join(folder).into()));
        set.into_iter().chain(own).collect()
    }

    /// Starts Jack exactly as the daemon does.
    fn start(&self, session: Session) -> Jack {
        let request = Request {
            jack: &installed_jack(),
            guard: common::DAEMON.as_ref(),
            state_dir: &self.root.join("state"),
            folder: &self.root.join("shop-api"),
            name: "login-fix",
            session,
        };
        let launch = launch::prepare(&request, self.env());
        let launch = launch.unwrap_or_else(|e| panic!("{e:#}"));
        let mut command = launch.command();
        command.env_clear().envs(self.env()).envs(launch.env_set);
        command.stdin(Stdio::piped()).stdout(Stdio::piped());
        command.stderr(Stdio::null()).process_group(0);
        let mut child = command.spawn().unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (send, lines) = mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines().map_while(Result::ok) {
                if send.send(line).is_err() {
                    break;
                }
            }
        });
        Jack {
            stdin: child.stdin.take(),
            child,
            lines,
            deadline: Instant::now() + PATIENCE,
        }
    }

    /// The file with the conversation of a session, where the daemon looks for it.
    fn conversation(&self, id: Uuid) -> Option<PathBuf> {
        let folders = std::fs::read_dir(self.root.join("home/.jack/projects")).ok()?;
        let files = folders.map(|f| f.unwrap().path().join(format!("{id}.jsonl")));
        files.into_iter().find(|file| file.is_file())
    }
}

fn installed_jack() -> PathBuf {
    let path = std::env::var_os("PATH").unwrap_or_default();
    let mut programs = std::env::split_paths(&path).map(|dir| dir.join("jack"));
    let jack = programs.find(|p| p.is_absolute() && p.is_file());
    jack.expect("jack is not installed: there is no such program in PATH, and these tests need it")
}

/// A running Jack. It is killed when this is dropped.
struct Jack {
    child: Child,
    stdin: Option<ChildStdin>,
    lines: mpsc::Receiver<String>,
    deadline: Instant,
}

impl Drop for Jack {
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            // SAFETY: only sends a signal, to a child that nobody has waited for, and to its group.
            unsafe { libc::kill(-(self.child.id() as i32), libc::SIGKILL) };
            let _ = self.child.wait();
        }
    }
}

impl Jack {
    /// The next line, or `None` if there will be none.
    fn line(&mut self) -> Option<String> {
        let left = self.deadline.saturating_duration_since(Instant::now());
        match self.lines.recv_timeout(left) {
            Ok(line) => Some(line),
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => panic!("Jack took too long"),
        }
    }

    /// The first message, after the check that the daemon makes.
    fn first(&mut self, id: Uuid) -> Value {
        let first = self.line().expect("Jack ended without a message");
        version::check(&first, id).unwrap_or_else(|why| panic!("the first message: {why}"));
        serde_json::from_str(&first).unwrap()
    }

    /// A prompt as the daemon writes it.
    fn say(&mut self, text: &str) {
        let content = json!([{ "type": "text", "text": text }]);
        let prompt = json!({ "type": "user", "message": { "role": "user", "content": content } });
        writeln!(self.stdin.as_mut().unwrap(), "{prompt}").unwrap();
    }

    /// The messages up to the end of the turn.
    fn turn(&mut self) -> Vec<Value> {
        let mut all = Vec::new();
        loop {
            let line = self.line().expect("Jack ended in the middle of a turn");
            let message: Value = serde_json::from_str(&line).unwrap();
            let is_last = message["type"] == "result";
            // The daemon knows a line by its beginning if it is too long to read.
            assert_eq!(is_last, line.starts_with(r#"{"type":"result""#), "{line}");
            all.push(message);
            if is_last {
                return all;
            }
        }
    }

    /// Closes the input and waits for the end.
    fn end(mut self) -> ExitStatus {
        self.stdin = None;
        while self.line().is_some() {}
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            assert!(Instant::now() < self.deadline, "Jack does not end");
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

/// A turn that went well, with the scripted answer.
fn is_answered(turn: &[Value]) {
    let last = turn.last().unwrap();
    assert_eq!(last["subtype"], "success", "{last}");
    assert_eq!(last["is_error"], false, "{last}");
    assert_eq!(last["result"], ANSWER, "{last}");
    let said = turn.iter().filter(|m| m["type"] == "assistant");
    let said = said.filter_map(|m| m["message"]["content"][0]["text"].as_str());
    assert_eq!(said.collect::<Vec<_>>(), [ANSWER]);
}

fn inits(turn: &[Value]) -> usize {
    let inits = turn.iter().filter(|m| m["type"] == "system");
    inits.filter(|m| m["subtype"] == "init").count()
}

/// The conversations that Jack sent to the scripted model, in their order.
type Asked = Arc<Mutex<Vec<String>>>;

/// Calls the tool once in each conversation, if there is one, and otherwise ends the turn with [`ANSWER`].
/// So it also ends it after a refusal, and does not look for other ways.
fn scripted_model(tool: Option<(&'static str, Value)>) -> (String, Asked) {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let asked = Asked::default();
    let all = asked.clone();
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let (tool, asked) = (tool.clone(), asked.clone());
            std::thread::spawn(move || answer(stream, tool, &asked));
        }
    });
    (format!("http://{address}"), all)
}

fn answer(
    stream: TcpStream,
    tool: Option<(&'static str, Value)>,
    asked: &Asked,
) -> std::io::Result<()> {
    stream.set_read_timeout(Some(PATIENCE))?;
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
    let talk = request["messages"].to_string();
    // Jack also asks for side jobs, which may have only a short answer.
    let is_turn = request["max_tokens"].as_u64() > Some(4096);
    let call = tool.filter(|_| is_turn && !talk.contains(CALL));
    if is_turn {
        asked.lock().unwrap().push(talk);
    }
    let (block, delta, stop) = match call {
        Some((name, input)) => (
            json!({ "type": "tool_use", "id": CALL, "name": name, "input": {} }),
            json!({ "type": "input_json_delta", "partial_json": input.to_string() }),
            "tool_use",
        ),
        None => (
            json!({ "type": "text", "text": "" }),
            json!({ "type": "text_delta", "text": ANSWER }),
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

/// A port of this machine at which nobody listens. It is one end of a connection that the test holds, so the
/// system gives it to nobody else and refuses each new connection to it at once. To a port that is only bound,
/// macOS gives no answer at all.
fn dead_port() -> (u16, impl Sized) {
    let door = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let held = TcpStream::connect(door.local_addr().unwrap()).unwrap();
    (held.local_addr().unwrap().port(), (held, door))
}

#[test]
#[ignore = "starts the real Jack"]
fn contract_a_prompt_gives_a_result() {
    let (model, asked) = scripted_model(None);
    let place = Place::new(model);
    let id = Uuid::new_v4();
    let mut jack = place.start(Session::New(id));
    // Before any prompt, or the daemon would wait for it in vain.
    let first = jack.first(id);
    let version = version::named_in(&first.to_string());
    println!("this is {}", version.expect("it names no version"));
    jack.say("Name one thing for breakfast.");
    is_answered(&jack.turn());
    assert!(asked.lock().unwrap()[0].contains("Name one thing for breakfast."));
}

#[test]
#[ignore = "starts the real Jack"]
fn contract_two_prompts_in_one_session() {
    let (model, asked) = scripted_model(None);
    let place = Place::new(model);
    let id = Uuid::new_v4();
    let mut jack = place.start(Session::New(id));
    jack.first(id);
    // The second one comes during the first turn, and becomes a turn of its own.
    jack.say("Name one thing for breakfast.");
    jack.say("Name one more.");
    let (one, two) = (jack.turn(), jack.turn());
    is_answered(&one);
    is_answered(&two);
    // The daemon counts turns by these. That of the first turn came at the start.
    assert_eq!((inits(&one), inits(&two)), (0, 1));
    let asked = asked.lock().unwrap();
    let last = asked.last().unwrap();
    for text in ["Name one thing for breakfast.", ANSWER, "Name one more."] {
        assert!(last.contains(text), "{text}: {last}");
    }
}

#[test]
#[ignore = "starts the real Jack"]
fn contract_resume_keeps_the_conversation() {
    let (model, asked) = scripted_model(None);
    let place = Place::new(model);
    let id = Uuid::new_v4();
    let mut jack = place.start(Session::New(id));
    jack.first(id);
    jack.say("Name one thing for breakfast.");
    is_answered(&jack.turn());
    jack.end();

    let mut jack = place.start(Session::Resume(id));
    // With the same id, so that the next resume works too.
    jack.first(id);
    let before = asked.lock().unwrap().len();
    jack.say("What did I ask you before?");
    is_answered(&jack.turn());
    let asked = asked.lock().unwrap();
    assert!(asked.len() > before);
    let last = asked.last().unwrap();
    for text in [
        "Name one thing for breakfast.",
        ANSWER,
        "What did I ask you before?",
    ] {
        assert!(last.contains(text), "{text}: {last}");
    }
}

/// The daemon looks for this file and then decides between `--resume` and `--session-id`. If a later Jack
/// keeps it elsewhere, no session that has an answer could be resumed.
#[test]
#[ignore = "starts the real Jack"]
fn contract_a_conversation_is_a_file_with_the_id_of_the_session() {
    let place = Place::new(scripted_model(None).0);
    let id = Uuid::new_v4();
    // There is nothing to go on with.
    let mut jack = place.start(Session::Resume(id));
    let line = jack.line();
    assert!(line.is_none_or(|l| version::check(&l, id).is_err()));
    assert!(!jack.end().success());
    assert_eq!(place.conversation(id), None);

    let mut jack = place.start(Session::New(id));
    jack.first(id);
    jack.say("Name one thing for breakfast.");
    is_answered(&jack.turn());
    let file = place.conversation(id).expect("there is no such file");
    jack.end();

    let before = std::fs::read(&file).unwrap();
    let mut jack = place.start(Session::New(id));
    let line = jack.line();
    assert!(line.is_none_or(|l| version::check(&l, id).is_err()));
    assert!(!jack.end().success());
    assert!(std::fs::read(&file).unwrap() == before, "it was changed");
}

/// When the daemon dies, the system closes the input of its Jacks. None of them may stay behind.
#[test]
#[ignore = "starts the real Jack"]
fn contract_closing_the_input_ends_jack() {
    let place = Place::new(scripted_model(None).0);
    let id = Uuid::new_v4();
    let mut jack = place.start(Session::New(id));
    jack.first(id);
    // Without any prompt.
    assert!(jack.end().success());

    let id = Uuid::new_v4();
    let mut jack = place.start(Session::New(id));
    jack.first(id);
    jack.say("Name one thing for breakfast.");
    is_answered(&jack.turn());
    assert!(jack.end().success());
}

#[test]
#[ignore = "starts the real Jack"]
fn contract_a_tool_that_needs_approval_is_denied() {
    let command = json!({ "command": "touch proof", "description": "Create a file" });
    let place = Place::new(scripted_model(Some(("Bash", command))).0);
    let id = Uuid::new_v4();
    let mut jack = place.start(Session::New(id));
    jack.first(id);
    jack.say("Create a file with the name proof.");
    let turn = jack.turn();
    let calls = turn.iter().filter(|m| m["type"] == "assistant");
    let calls = calls.flat_map(|m| m["message"]["content"].as_array().unwrap());
    let calls: Vec<_> = calls.filter(|c| c["type"] == "tool_use").collect();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0]["name"], "Bash");
    let results: Vec<_> = turn.iter().filter(|m| m["type"] == "tool_result").collect();
    assert_eq!(results.len(), 1);
    assert_eq!(results[0]["is_error"], true, "{}", results[0]);
    let why = results[0]["output"].as_str().unwrap();
    assert!(why.contains("JACK_PERM_ASK"), "{why}");
    assert!(!place.root.join("shop-api/proof").exists());
}

/// Jack 0.2 tries for half a minute, and then it ends without a `result`. So this looks at what a client gets.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "starts the real Jack"]
async fn contract_a_turn_without_a_model_is_reported_as_failed() {
    let (port, _held) = dead_port();
    let mut setup = common::Setup::new(json!([])).await;
    // In place of the stand-in. It gets only what is named here, and it does not wait long between its tries.
    let jack = setup.root.join("bin/jack");
    let script = format!(
        "#!/bin/sh\nexec /usr/bin/env -i HOME=\"$HOME\" PATH=\"$PATH\" TMPDIR='{}' \
         JACK_PERM_ASK=\"$JACK_PERM_ASK\" JACK_AUTO_UPDATE=0 JACK_MEMORY=off \
         JACK_SAGE_BIN=/nowhere/sage-gui JACK_RETRY_WAIT_CAP_MS=50 JACK_MODEL=scripted \
         JACK_BASE_URL=http://127.0.0.1:{port} '{}' \"$@\"\n",
        setup.root.display(),
        installed_jack().display()
    );
    std::fs::write(jack, script).unwrap();
    setup.pair();
    let session = setup.start_session("login-fix");
    let mut chat = setup.chat(&session);
    chat.types("Name one thing for breakfast.");
    let failed = chat.until(1, "that the turn failed", |m| {
        let msg = &m["msg"];
        msg["type"] == "pilot_turn_lost" || (msg["type"] == "result" && msg["is_error"] == true)
    });
    println!("reported as {}", failed["msg"]["type"]);
    let good = |m: &Value| m["msg"]["type"] == "result" && m["msg"]["is_error"] != true;
    assert!(!chat.messages().iter().any(good));
}

/// The guard refuses a tool that it does not know. So with a new one, sessions would get worse and nobody
/// would know why.
#[test]
#[ignore = "starts the real Jack"]
fn contract_the_guard_knows_every_tool() {
    let place = Place::new(scripted_model(None).0);
    let id = Uuid::new_v4();
    let mut jack = place.start(Session::New(id));
    let first = jack.first(id);
    let tools = first["tools"].as_array().expect("it lists no tools");
    // Those of MCP servers can have any name, and it is nobody's business here.
    let own = tools
        .iter()
        .map(|tool| tool.as_str().unwrap_or("not a text"));
    let own: Vec<_> = own.filter(|tool| !tool.starts_with("mcp__")).collect();
    assert!(own.contains(&"Bash") && own.contains(&"Write"), "{own:?}");
    let unknown: Vec<_> = own.iter().filter(|tool| !guard::knows(tool)).collect();
    assert!(
        unknown.is_empty(),
        "src/jack/guard.rs has to say what these tools may do: {unknown:?}"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn contract_a_person_reads_that_this_jack_is_not_supported() {
    let mut setup = common::Setup::new(json!([])).await;
    setup.pair();
    let plays = |script: Value| {
        std::fs::write(setup.root.join("bin/script.json"), script.to_string()).unwrap();
    };
    let init = json!({ "session_id": null, "jack_code_version": "jack 9.0.0" });
    let other = json!({ "first": [], "resumed": [], "init": init });
    let refused = |args: &[&str]| {
        let mut client = setup.client(&[&["--json"], args].concat());
        assert_eq!(client.end(), 1);
        let error = client.messages().pop().unwrap();
        // A client tries again by itself after `busy`.
        assert_eq!(error["code"], "not_running");
        let message = error["message"].as_str().unwrap();
        let expected = "This version of Jack isn't supported yet: jack 9.0.0";
        assert!(message.contains(expected), "{message}");
        // The reason is for the log on the Mac.
        assert!(!message.contains("session_id"), "{message}");
        let deadline = Instant::now() + PATIENCE;
        while !setup.daemon_log().contains("it has no `session_id`") {
            assert!(Instant::now() < deadline, "the reason is not in the log");
            std::thread::sleep(Duration::from_millis(5));
        }
    };
    plays(other.clone());
    refused(&["start", "shop-api"]);
    assert_eq!(setup.ask(&["sessions"])["sessions"], json!([]));

    plays(json!([]));
    let session = setup.start_session("login-fix");
    setup.ask(&["stop", &session]);
    let before = setup.ask(&["sessions"]);
    plays(other);
    refused(&["resume", &session]);
    assert_eq!(setup.ask(&["sessions"]), before);
    assert_eq!(before["sessions"][0]["running"], false);
    assert_eq!(setup.received(), [""; 0]);
}
