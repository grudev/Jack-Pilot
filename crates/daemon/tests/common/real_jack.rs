//! A real Jack that takes a private line, behind the real daemon, with a scripted model on this machine.

use std::collections::VecDeque;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};

use jack_pilot_proto::Identity;
use serde_json::{json, Value};

use super::phone::Phone;
use super::Setup;

/// Where these tests find it.
const REAL_JACK: &str = "JACK_PILOT_BRIDGE_JACK";

/// A tool that Jack shall use, with its input, or the end of the turn.
pub type Step = Option<(&'static str, Value)>;

pub fn run(command: &str) -> Step {
    Some((
        "Bash",
        json!({ "command": command, "description": "Try it" }),
    ))
}

/// For the conversations with this text in them, and what is left to do there.
type Part = (&'static str, VecDeque<Step>);

/// Answers each question of Jack's turns with the next step of the first part that fits.
#[derive(Clone, Default)]
pub struct Model {
    parts: Arc<Mutex<Vec<Part>>>,
    asked: Arc<Mutex<Vec<Value>>>,
}

impl Model {
    pub fn new(steps: impl IntoIterator<Item = Step>) -> Self {
        Self::default().part("", steps)
    }

    /// Adds a part. A conversation without this text looks at the parts after it.
    pub fn part(self, mark: &'static str, steps: impl IntoIterator<Item = Step>) -> Self {
        let steps = steps.into_iter().collect();
        self.parts.lock().unwrap().push((mark, steps));
        self
    }

    /// What Jack has asked in its turns so far.
    pub fn asked(&self) -> Vec<Value> {
        self.asked.lock().unwrap().clone()
    }

    fn next(&self, request: Value) -> Step {
        // Jack also asks for side jobs, which may have only a short answer.
        if request["max_tokens"].as_u64() <= Some(4096) {
            return None;
        }
        let talk = request["messages"].to_string();
        self.asked.lock().unwrap().push(request);
        let mut parts = self.parts.lock().unwrap();
        let part = parts.iter_mut().find(|(mark, _)| talk.contains(mark));
        part.and_then(|(_, steps)| steps.pop_front()).flatten()
    }

    /// Returns its address.
    fn serve(&self) -> String {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let address = listener.local_addr().unwrap();
        let model = self.clone();
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let model = model.clone();
                std::thread::spawn(move || answer(stream, &model));
            }
        });
        format!("http://{address}")
    }
}

fn answer(stream: TcpStream, model: &Model) -> std::io::Result<()> {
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
    let request = serde_json::from_slice(&body).unwrap_or_default();
    let (block, delta, stop) = match model.next(request) {
        Some((tool, input)) => (
            json!({ "type": "tool_use", "id": format!("call-{length}"), "name": tool, "input": {} }),
            json!({ "type": "input_json_delta", "partial_json": input.to_string() }),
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

impl Setup {
    /// A daemon with the real Jack, and nobody paired yet. `None` without such a Jack.
    pub async fn with_real_jack(model: &Model) -> Option<Self> {
        let Some(jack) = std::env::var_os(REAL_JACK) else {
            println!("LEFT OUT: {REAL_JACK} does not name a Jack that takes a line");
            return None;
        };
        let mut setup = Self::new(json!([])).await;
        let program = setup.root.join("bin/jack");
        std::fs::remove_file(&program).unwrap();
        let jack = Path::new(&jack).canonicalize().unwrap();
        std::os::unix::fs::symlink(jack, program).unwrap();
        let tmp = setup.root.join("tmp");
        std::fs::create_dir(&tmp).unwrap();
        // The daemon's environment takes only texts that live as long as the test.
        let leak = |text: String| -> &'static str { text.leak() };
        let [model, tmp] = [model.serve(), tmp.to_str().unwrap().into()].map(leak);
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
        setup.start_daemon();
        Some(setup)
    }

    /// The process number of the Jack that the daemon started for this session.
    pub fn real_jack(&self, session: &str) -> u32 {
        let note = self.root.join("state/sessions").join(session);
        let note = std::fs::read(note.join("jack.json")).unwrap();
        let note: Value = serde_json::from_slice(&note).unwrap();
        note["pid"].as_u64().unwrap().try_into().unwrap()
    }
}

/// Starts a session as this device, and returns its id.
pub async fn start_as(setup: &Setup, key: &Identity) -> String {
    let start = json!({ "op": "start_session", "project": "shop-api", "name": "login-fix" });
    let started = Phone::control(setup, key).await.requests(start).await;
    let id = started["session"]["session"].as_str();
    id.unwrap_or_else(|| panic!("{started}")).to_string()
}
