//! The private line to Jack, where a test needs the process itself or its open files. `tests/bridge.rs` has
//! what a client sees.

use std::collections::{HashSet, VecDeque};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, TcpListener, TcpStream};
use std::os::unix::fs::PermissionsExt;
use std::path::Path;
use std::process::Command;
use std::sync::{Arc, Barrier, Mutex};
use std::time::{Duration, Instant};

use jack_pilot_proto::wire::resolved_by::DAEMON;
use jack_pilot_proto::wire::Decision;
use serde_json::{json, Value};
use tokio::runtime::Handle;
use tokio::task::block_in_place;
use uuid::Uuid;

use super::approvals::{By, Reply};
use super::folder::Identity;
use super::log::Writer;
use super::process::{Failed, Process, Start};
use super::tests::{again, named, turn_is_over, within, Setup, CHILD_DIR, TIMES};
use super::{interrupt, End, Error, ErrorKind, Follower, Times};
use crate::audit::{Action, Audit, Who};
use crate::devices::Device;
use crate::jack::bridge::Author;
use crate::jack::launch;
use crate::state::tests::{assert_only_its_own, private_tempdir, unmarked_ends};

/// Much longer than a test waits. So a test hangs if the end of a line or a pipe does not come with Jack's.
const NEVER: Duration = Duration::from_secs(600);

/// A process without a session around it.
struct Jack {
    process: Process,
    follower: Follower,
    came: VecDeque<Value>,
    audit: Audit,
}

impl Jack {
    /// Starts it like the daemon does. `command` gets the id of the session.
    fn start(
        setup: &Setup,
        command: impl Fn(Uuid) -> Command,
        times: Times,
    ) -> Result<Self, Failed> {
        let id = Uuid::new_v4();
        let dir = setup.root.join("state/sessions").join(id.to_string());
        let log = Writer::create(&dir, setup.state.audit()).unwrap();
        let folder = Identity::from(&std::fs::metadata(&setup.shop).unwrap());
        let start = Start {
            command: &|| command(id),
            bridge: true,
        };
        let process = Process::spawn(&start, folder, times, log, false, &dir, id)?;
        let (_, follower) = process.history().clone().follow(0);
        Ok(Self {
            process,
            follower,
            came: VecDeque::new(),
            audit: setup.state.audit(),
        })
    }

    fn say(&self, text: &str) {
        self.process.reserve().unwrap().send(text);
    }

    /// The next message of this type. Those before it are gone.
    async fn next(&mut self, kind: &str) -> Value {
        let is_it = |frame: &Value| frame["msg"]["type"] == kind;
        self.until(is_it).await["msg"].take()
    }

    /// The next request, as every client sees it.
    async fn asks(&mut self) -> Value {
        self.until(|frame| frame["type"] == "permission_request")
            .await
    }

    async fn until(&mut self, is_it: impl Fn(&Value) -> bool) -> Value {
        within(async {
            loop {
                while let Some(frame) = self.came.pop_front() {
                    if is_it(&frame) {
                        return frame;
                    }
                }
                assert!(self.follower.wait().await);
                let frames = self.follower.read().unwrap();
                let frames = frames.iter().map(|f| serde_json::from_str::<Value>(f));
                self.came.extend(frames.map(Result::unwrap));
            }
        })
        .await
    }

    /// As a paired device with this name.
    async fn answer(&self, request: &Value, yes: bool, name: &str) -> Result<(), Error> {
        let reply = if yes { Decision::Allow } else { Decision::Deny };
        let key = jack_pilot_proto::Identity::generate().unwrap();
        let by = By {
            device: Device::new(key.fingerprint, name.into(), "alex".into()),
            session: ("a session".into(), "login-fix".into()),
            audit: self.audit.clone(),
            is_paired: Box::new(|| true),
            after_stop: false,
        };
        let id = request["request_id"].as_str().unwrap().to_string();
        let approvals = self.process.approvals();
        within(approvals.answer(id, Reply::Decision(reply), by)).await
    }

    async fn stop(self) -> Arc<End> {
        self.process.stop();
        let mut end = self.process.end();
        let end = within(end.wait_for(Option::is_some)).await.unwrap().clone();
        end.unwrap()
    }
}

/// The stand-in with what it needs to run a session.
fn stand_in(setup: &Setup) -> impl Fn(Uuid) -> Command + '_ {
    |id| {
        let mut command = Command::new(setup.root.join("jack"));
        command.args(["--print", "--input-format", "stream-json"]);
        command.args(["--output-format", "stream-json", "--session-id"]);
        command.arg(id.to_string()).current_dir(&setup.shop);
        command
    }
}

fn program(path: &Path, text: &str) {
    std::fs::write(path, text).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o700)).unwrap();
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "only a part of the test after this one"]
async fn bridge_fifty_sessions_for_the_next_test() {
    const FIFTY: usize = 50;
    let Some(dir) = std::env::var_os(CHILD_DIR) else {
        return;
    };
    let script = json!([[{ "ask": "touch new.txt" }, { "say": "done" }]]);
    let setup = Setup::in_folder(dir.as_ref(), script, TIMES);
    let times = Times {
        first: Duration::from_secs(120),
        settle: NEVER,
        ..TIMES
    };
    let (runtime, together) = (Handle::current(), Barrier::new(FIFTY));
    let start = || {
        let _runtime = runtime.enter();
        together.wait();
        let jack = Jack::start(&setup, stand_in(&setup), times);
        jack.unwrap_or_else(|_| panic!("one did not start"))
    };
    let mut jacks: Vec<Jack> = block_in_place(|| {
        std::thread::scope(|scope| {
            let all: Vec<_> = (0..FIFTY).map(|_| scope.spawn(start)).collect();
            all.into_iter().map(|jack| jack.join().unwrap()).collect()
        })
    });
    for jack in &mut jacks {
        let init = jack.next("system").await;
        let own = init["bridge_fd"].as_u64().unwrap();
        assert_eq!(init["open_files"], json!([0, 1, 2, own]));
    }

    // Each line leads to its own Jack, also with an answer.
    for (number, jack) in jacks.iter_mut().enumerate() {
        jack.say("go");
        let request = jack.asks().await;
        let by = format!("device-{number}");
        jack.answer(&request, false, &by).await.unwrap();
        let result = jack.next("tool_result").await;
        assert_eq!(result["output"], format!("denied by device {by}"));
        jack.next("result").await;
    }
    // With a copy of its end anywhere, one of them would not be over.
    for jack in jacks {
        assert!(jack.stop().await.status.unwrap().success());
    }
}

/// In a process of its own: what another test starts there could get one of the pipes for a moment.
#[test]
fn bridge_fifty_sessions_have_one_descriptor_each() {
    let dir = private_tempdir();
    let name = "session::bridge_tests::bridge_fifty_sessions_for_the_next_test";
    let out = again(name, dir.path()).output().unwrap();
    let said = [out.stdout, out.stderr].map(|s| String::from_utf8_lossy(&s).into_owned());
    assert!(out.status.success(), "{}{}", said[0], said[1]);
    assert!(said[0].contains("1 passed"), "{}", said[0]);
}

/// As if other threads always stood between the two steps in which a line is made.
#[tokio::test]
async fn bridge_short_programs_inherit_no_end() {
    let setup = Setup::new(json!([]), TIMES);
    let _ends = unmarked_ends();
    let seen = setup.root.join("seen");
    let list = format!(
        "echo \"${{0##*/}} $1:\" $(/bin/ls /dev/fd) >> '{}'",
        seen.display()
    );
    let jack = setup.root.join("jack");
    std::fs::rename(&jack, setup.root.join("jack.py")).unwrap();
    let python = format!("exec /usr/bin/python3 '{}.py' \"$@\"", jack.display());
    program(&jack, &format!("#!/bin/sh\n{list}\n{python}\n"));
    let guard = setup.root.join("guard");
    let text = std::fs::read_to_string(&guard).unwrap();
    program(&guard, &text.replacen('\n', &format!("\n{list}\n"), 1));

    let session = setup.start().await;
    setup.stop(&session).await.unwrap();
    let seen = std::fs::read_to_string(seen).unwrap();
    // The session itself has one more, which is its own.
    let (sessions, short): (Vec<_>, Vec<_>) = seen
        .lines()
        .partition(|line| line.starts_with("jack --print:"));
    assert_eq!(sessions.len(), 1);
    let mut programs = HashSet::new();
    for line in short {
        let (program, open) = line.split_once(": ").unwrap();
        assert_only_its_own(open);
        programs.insert(program);
    }
    for expected in ["--version", "--plugin-dir", "--bridge-fd", "--dump-mcp"] {
        assert!(programs.remove(format!("jack {expected}").as_str()));
    }
    assert!(!programs.is_empty(), "the guard did not run");
    assert!(programs.iter().all(|name| name.starts_with("guard ")));
}

#[tokio::test(flavor = "multi_thread")]
async fn bridge_an_open_request_is_denied_when_the_line_ends() {
    let ask = json!([{ "ask": "touch new.txt" }, { "say": "after it" }]);
    let setup = Setup::new(json!([ask, ask]), TIMES);
    let jack = block_in_place(|| Jack::start(&setup, stand_in(&setup), TIMES));
    let mut jack = jack.unwrap_or_else(|_| panic!("it did not start"));
    jack.say("go");
    let request = jack.asks().await;
    jack.process.approvals().end();
    // The second one asks when there is no line any more.
    for _ in 0..2 {
        let result = jack.next("tool_result").await;
        assert_eq!(result["output"], "the permission prompt went unanswered");
        assert_eq!(result["is_error"], true);
        jack.next("assistant").await;
        jack.next("result").await;
        let late = jack.answer(&request, true, "alex").await;
        assert_eq!(late.unwrap_err().kind, ErrorKind::NotPending);
        jack.say("go");
    }
    let (_, mut all) = jack.process.history().clone().follow(0);
    let asked = |frame: &&String| frame.contains(r#""type":"permission_request""#);
    assert_eq!(all.read().unwrap().iter().filter(asked).count(), 1);
    jack.stop().await;
}

/// A second start does not begin the wait again.
#[tokio::test(flavor = "multi_thread")]
async fn bridge_both_starts_share_one_limit() {
    const REFUSES_AFTER: Duration = Duration::from_secs(6);
    let setup = Setup::new(json!([]), TIMES);
    // Without a line it says nothing.
    let script = format!(
        "#!/bin/sh\ncase \"$*\" in\n*--bridge-fd*) sleep {}\n\
         echo 'error: --bridge-fd: not today' >&2; exit 1 ;;\nesac\nexec sleep 100\n",
        REFUSES_AFTER.as_secs()
    );
    program(&setup.root.join("jack"), &script);
    let times = Times {
        first: Duration::from_secs(8),
        term: Duration::from_millis(300),
        ..TIMES
    };
    let begin = Instant::now();
    let refused = block_in_place(|| Jack::start(&setup, stand_in(&setup), times));
    // On a slow machine the first start may already take all of the time, and then there is no second one.
    assert!(matches!(refused, Err(Failed::Silent { .. })));
    // With a time of its own, the second one would never be over sooner than this.
    assert!(begin.elapsed() < REFUSES_AFTER + times.first);
}

/// Where the test with the real Jack finds it.
const REAL_JACK: &str = "JACK_PILOT_BRIDGE_JACK";
/// The programs of the system, and nothing of the person who runs the tests.
const PATH: &str = "/usr/bin:/bin:/usr/sbin:/sbin";
/// Lists the open files of the shell, each with what it is.
const LIST: &str = "/usr/sbin/lsof -nP -a -p $$ -F ftdn";

/// Answers each question of Jack's turns with the next of these: a command to run, or the end of a turn.
fn scripted_model(answers: Vec<Option<String>>) -> String {
    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let address = listener.local_addr().unwrap();
    let answers = Arc::new(Mutex::new(answers.into_iter()));
    std::thread::spawn(move || {
        for stream in listener.incoming().flatten() {
            let answers = answers.clone();
            std::thread::spawn(move || answer(stream, &answers));
        }
    });
    format!("http://{address}")
}

fn answer(
    stream: TcpStream,
    answers: &Mutex<std::vec::IntoIter<Option<String>>>,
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
    let command = is_turn.then(|| answers.lock().unwrap().next());
    let (block, delta, stop) = match command.flatten().flatten() {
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

/// The open files of a process, as [`LIST`] shows them.
fn open_files(pid: u32) -> String {
    let command = LIST.replace("$$", &pid.to_string());
    let out = Command::new("/bin/sh").args(["-c", &command]).output();
    String::from_utf8(out.unwrap().stdout).unwrap()
}

/// What the system calls the two ends of the line that the process has with this descriptor: its own one
/// first.
fn ends(open: &str, descriptor: &str) -> [String; 2] {
    let mut lines = open.lines();
    assert!(lines.any(|line| line == format!("f{descriptor}")), "{open}");
    let lines: Vec<_> = lines.take_while(|line| !line.starts_with('f')).collect();
    let field = |begin: &str| lines.iter().find_map(|line| line.strip_prefix(begin));
    let ends = [field("d"), field("n->")].map(|end| end.expect(open).to_string());
    assert!(ends.iter().all(|end| end.starts_with("0x")), "{open}");
    ends
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "only a part of the test after this one"]
async fn bridge_real_session_for_the_next_test() {
    let (Some(dir), Some(jack)) = (std::env::var_os(CHILD_DIR), std::env::var_os(REAL_JACK)) else {
        return;
    };
    let setup = Setup::in_folder(dir.as_ref(), json!([]), TIMES);
    let run = |command: &str| [Some(command.to_string()), None];
    let commands = [LIST, "touch denied.txt", "touch unanswered.txt"];
    let mut answers: Vec<_> = commands.into_iter().flat_map(run).collect();
    // Its turn is interrupted, so the model isn't asked again in it. Jack refuses to sleep for a minute.
    answers.insert(4, Some("touch begun.txt; sleep 50; touch over.txt".into()));
    let model = scripted_model(answers);
    std::env::set_var("JACK_BASE_URL", model);

    let command = |id| {
        let request = launch::Request {
            jack: jack.as_ref(),
            guard: &setup.root.join("guard"),
            state_dir: &setup.root.join("state"),
            folder: &setup.shop,
            name: "login-fix",
            session: launch::Session::New(id),
        };
        let launch = launch::prepare(&request, std::env::vars_os()).unwrap();
        assert!(launch.bridge, "{:?}", launch.warnings);
        launch.command()
    };
    let jack = block_in_place(|| Jack::start(&setup, command, TIMES));
    let mut jack = jack.unwrap_or_else(|_| panic!("it did not start"));

    // Of Jack itself, so that it is sure what must not be in the list of the shell.
    let command = Command::new("/bin/ps")
        .args([
            "-ww",
            "-o",
            "command=",
            "-p",
            &jack.process.pid().to_string(),
        ])
        .output();
    let command = String::from_utf8(command.unwrap().stdout).unwrap();
    let (_, descriptor) = command.trim().split_once(" --bridge-fd ").unwrap();
    let of_jack = open_files(jack.process.pid());
    let [jacks, daemons] = ends(&of_jack, descriptor);
    assert!(open_files(std::process::id()).contains(&daemons));
    assert!(!of_jack.contains(&format!("d{daemons}")), "{of_jack}");

    jack.say("List them");
    let request = jack.asks().await;
    assert_eq!(request["input"]["command"], LIST);
    jack.answer(&request, true, "alex").await.unwrap();
    let result = jack.next("tool_result").await;
    let of_shell = result["output"].as_str().unwrap();
    assert!(
        ["f0", "f1", "f2"].iter().all(|f| of_shell.contains(f)),
        "{result}"
    );
    for end in [&jacks, &daemons] {
        assert!(!of_shell.contains(end), "{end}: {of_shell}");
    }
    jack.next("result").await;

    jack.say("Now this");
    let request = jack.asks().await;
    jack.answer(&request, false, DAEMON).await.unwrap();
    let result = jack.next("tool_result").await;
    assert_eq!(result["is_error"], true, "{result}");
    jack.next("result").await;

    // The second one comes when no turn runs. Jack says so, and the session goes on.
    jack.say("Now one that takes long");
    let request = jack.asks().await;
    jack.answer(&request, true, "alex").await.unwrap();
    within(async {
        while !setup.shop.join("begun.txt").exists() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await;
    let id = Uuid::new_v4().to_string();
    let session = super::tests::named(&id);
    for turn_runs in [true, false] {
        let recorded = setup.record(Action::Interrupt { session });
        let line = jack.process.line().unwrap();
        assert!(line.interrupt(recorded, Author::Device("alex")));
        if turn_runs {
            let result = jack.next("result").await;
            assert_eq!(result["stop_reason"], "interrupted", "{result}");
        }
    }

    // Without an answer it is a no, and the session goes on.
    jack.say("And this");
    jack.asks().await;
    jack.process.approvals().end();
    let result = jack.next("tool_result").await;
    assert_eq!(result["is_error"], true, "{result}");
    jack.next("result").await;
    assert!(jack.stop().await.status.unwrap().success());
    for file in ["denied.txt", "over.txt", "unanswered.txt"] {
        assert!(!setup.shop.join(file).exists(), "{file}");
    }
    println!("a real session ran");
}

/// A command that Jack runs could answer every request with one of the two ends.
#[test]
#[ignore = "starts a real Jack that takes a line"]
fn real_bridge_a_shell_child_has_no_end() {
    let Some(jack) = std::env::var_os(REAL_JACK) else {
        println!("LEFT OUT: {REAL_JACK} does not name a Jack that takes a line");
        return;
    };
    let dir = private_tempdir();
    let root = dir.path().canonicalize().unwrap();
    let [home, tmp] = ["home", "tmp"].map(|name| root.join(name));
    for folder in [&home, &tmp] {
        std::fs::create_dir(folder).unwrap();
    }
    let name = "session::bridge_tests::bridge_real_session_for_the_next_test";
    let mut session = again(name, &root);
    session.env_clear().env(CHILD_DIR, &root);
    session.env(REAL_JACK, jack).env("PATH", PATH);
    session.env("HOME", home).env("TMPDIR", tmp);
    // Nothing of a real Jack's surroundings, and no question to the model that the script does not know.
    session.env("JACK_MEMORY", "off");
    session.env("JACK_SAGE_BIN", "/nowhere/sage-gui");
    for off in [
        "JACK_VERIFY_GATE",
        "JACK_GRAPH",
        "JACK_COMPANION",
        "JACK_COMPANION_MEMORY",
        "JACK_COMPANION_STEER",
        "JACK_COMPANION_INTERRUPT",
        "JACK_MEMORY_PREFETCH",
        "JACK_MEMORY_HOTSET",
    ] {
        session.env(off, "0");
    }
    let out = session.output().unwrap();
    let said = [out.stdout, out.stderr].map(|s| String::from_utf8_lossy(&s).into_owned());
    assert!(out.status.success(), "{}{}", said[0], said[1]);
    assert!(said[0].contains("a real session ran"), "{}", said[0]);
}

/// Nobody meant the next turn, so Jack hears nothing.
#[tokio::test(flavor = "multi_thread")]
async fn an_interrupt_is_not_sent_if_its_turn_ends_while_it_is_recorded() {
    let script = json!([[{ "ask": "touch a.txt" }], [{ "ask": "touch b.txt" }]]);
    let setup = Setup::new(script, TIMES);
    let session = setup.start().await;
    let (_, mut follower) = session.follow(0).unwrap();
    let mut request = async || {
        within(async {
            loop {
                for frame in follower.read().unwrap() {
                    let frame: Value = serde_json::from_str(&frame).unwrap();
                    if frame["type"] == "permission_request" {
                        return frame["request_id"].as_str().unwrap().to_string();
                    }
                }
                assert!(follower.wait().await);
            }
        })
        .await
    };
    setup.prompt(&session, "One").await.unwrap();
    setup.prompt(&session, "Two").await.unwrap();
    let first = request().await;

    let key = jack_pilot_proto::Identity::generate().unwrap();
    let phone = Device::new(key.fingerprint, "Phone 1".into(), "alex".into());
    let (begins, has_begun) = tokio::sync::oneshot::channel();
    let (go_on, goes_on) = std::sync::mpsc::channel();
    let (id, audit) = (session.id().to_string(), setup.state.audit());
    let record = move || {
        begins.send(()).unwrap();
        goes_on.recv_timeout(Duration::from_secs(60))?;
        let session = named(&id);
        audit.record(Who::ThisMachine, Action::Interrupt { session })
    };
    let (this, device) = (session.clone(), phone.clone());
    let stop = tokio::spawn(async move { this.interrupt(device, || true, record).await });
    within(has_begun).await.unwrap();
    let no = Reply::Decision(Decision::Deny);
    let denied = session.answer(first, no, phone, || true);
    within(denied).await.unwrap();
    let second = request().await;
    go_on.send(()).unwrap();
    let outcome = within(stop).await.unwrap().unwrap();
    within(interrupt::known(outcome)).await.unwrap();

    // Jack takes everything on its line in order. So the interrupt would be there before this answer.
    let phone = Device::new(key.fingerprint, "Phone 1".into(), "alex".into());
    let yes = Reply::Decision(Decision::Allow);
    within(session.answer(second, yes, phone, || true))
        .await
        .unwrap();
    assert!(!setup.root.join("came").exists());
    turn_is_over(&session).await;
}
