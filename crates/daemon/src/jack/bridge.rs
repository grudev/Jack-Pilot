//! The private line between the daemon and one Jack: a socketpair, of which Jack gets one end with
//! `--bridge-fd`. Jack writes its messages there too, asks before it runs a command, and takes the answers.
//!
//! **Whoever holds the daemon's end can answer every request.** There is no path and no name to it, so the
//! only danger is a program that inherits it. No program that the running daemon starts
//! does, see [`super::launch::keep_files_away`], and Jack gets only its own end.
//!
//! **No answer is a no.** Jack denies what is open when the line ends, for whatever reason, and what it would
//! ask later. So the daemon ends the line at the first thing that it cannot read: that could have been a
//! request, and nobody would ever answer it.
//!
//! A line of this format is a JSON object with a `type`, in both directions.

use std::collections::{BTreeMap, HashMap};
use std::io;
use std::os::unix::net::UnixStream as StdStream;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use jack_pilot_proto::wire::PendingRequest;
use serde::de::IgnoredAny;
use serde_json::{json, Value};
use tokio::io::AsyncWriteExt;
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use crate::audit::Recorded;

/// The only version of this format that the daemon speaks.
pub const PROTO: u64 = 1;
/// What JSON allows between two values.
const SPACE: [char; 4] = [' ', '\t', '\n', '\r'];

/// The daemon's end and Jack's. Both are marked close-on-exec, but macOS needs a second step for that.
pub fn pair() -> io::Result<(StdStream, StdStream)> {
    let (ours, jacks) = StdStream::pair()?;
    // Jack reads and writes its end in threads that wait.
    ours.set_nonblocking(true)?;
    Ok((ours, jacks))
}

/// One line from Jack.
#[derive(Debug, PartialEq)]
pub enum Frame<'a> {
    /// The answer to the daemon's `hello`, and always the first.
    Ready {
        proto: Option<u64>,
    },
    /// One of the messages that Jack writes to its standard output too, as it stands in the line.
    Message(&'a str),
    Asks(PendingRequest),
    /// The request with this id is closed, whoever closed it.
    Closed {
        id: String,
    },
    /// Jack did not do what the daemon asked for.
    Refused {
        code: String,
    },
    /// A kind that nobody here needs.
    Other,
}

impl<'a> Frame<'a> {
    /// `None` if the line is damaged.
    pub fn read(line: &'a str) -> Option<Self> {
        let fields = fields(line)?;
        let raw = |name: &str| Some(fields.iter().find(|(key, _)| key == name)?.1);
        let text = |name: &str| serde_json::from_str::<String>(raw(name)?).ok();
        Some(match text("type")?.as_str() {
            "ready" => Self::Ready {
                proto: raw("proto").and_then(|proto| proto.parse().ok()),
            },
            "frame" => Self::Message(raw("msg")?),
            "permission_request" | "question_request" => {
                Self::Asks(serde_json::from_str(line).ok()?)
            }
            "permission_resolved" | "question_resolved" => Self::Closed {
                id: text("request_id")?,
            },
            "error" => Self::Refused {
                code: text("code")?,
            },
            _ => Self::Other,
        })
    }
}

/// Where the message begins in a line of which only the beginning is there. `None` if it is no message.
pub fn message_in_part(line: &[u8]) -> Option<usize> {
    const KEY: &[u8] = br#","msg":"#;
    // Jack writes the type first and the message last, with only numbers and a name in between. In a text, the
    // quotes of the key would have a backslash.
    line.starts_with(br#"{"type":"frame","#).then_some(())?;
    let key = line.windows(KEY.len()).position(|part| part == KEY)?;
    Some(key + KEY.len())
}

/// The fields of an object, each with its value as it is written. A field that is there twice makes the whole
/// object unusable, because two readers could take different ones.
fn fields(object: &str) -> Option<Vec<(String, &str)>> {
    let mut rest = object.trim_matches(SPACE).strip_prefix('{')?;
    let mut all: Vec<(String, &str)> = Vec::new();
    loop {
        let (key, after) = value(rest)?;
        let key: String = serde_json::from_str(key).ok()?;
        let (value, after) = value(after.strip_prefix(':')?)?;
        if all.iter().any(|(other, _)| *other == key) {
            return None;
        }
        all.push((key, value));
        match after.strip_prefix(',') {
            Some(next) => rest = next,
            None => return (after == "}").then_some(all),
        }
    }
}

/// The first value in a text, and what comes after it. How deep it is nested doesn't matter.
fn value(text: &str) -> Option<(&str, &str)> {
    let mut values = serde_json::Deserializer::from_str(text).into_iter::<IgnoredAny>();
    values.next()?.ok()?;
    let (value, after) = text.split_at(values.byte_offset());
    Some((value.trim_matches(SPACE), after.trim_start_matches(SPACE)))
}

/// What a request gets.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Jack may do it, this one time. Never the answer to questions.
    Allow,
    /// Jack may not do it, or gets no answer to its questions.
    Deny,
    /// From the id of each question to what was chosen. Never the answer for a command.
    Chosen(BTreeMap<String, Vec<String>>),
}

/// The daemon's side of the line, to write to. A copy is the same line.
#[derive(Clone)]
pub struct Line {
    /// `None` ends it.
    out: mpsc::UnboundedSender<Option<Value>>,
    open: Arc<Mutex<Open>>,
}

/// What Jack waits for.
#[derive(Default)]
struct Open {
    requests: HashMap<String, PendingRequest>,
    ended: bool,
}

impl Line {
    /// Takes the daemon's end, and says `hello` at once. Needs a Tokio runtime.
    ///
    /// The line stays open for as long as somebody has a [`Line`].
    pub fn open(ours: StdStream) -> io::Result<(Self, OwnedReadHalf)> {
        let (read, write) = UnixStream::from_std(ours)?.into_split();
        let (out, queue) = mpsc::unbounded_channel();
        tokio::spawn(send(write, queue));
        let line = Self {
            out,
            open: Arc::default(),
        };
        // From the first message on: Jack may have begun before it reads this.
        line.send(
            json!({ "type": "hello", "proto": PROTO, "client": "jack-pilot", "from_seq": 0 }),
        );
        Ok((line, read))
    }

    fn send(&self, message: Value) {
        // Nobody takes it once the line has ended, and then Jack has denied everything.
        let _ = self.out.send(Some(message));
    }

    fn requests(&self) -> MutexGuard<'_, Open> {
        self.open.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Jack asks this now.
    pub fn asked(&self, request: PendingRequest) {
        let mut open = self.requests();
        if !open.ended {
            open.requests.insert(id_of(&request).into(), request);
        }
    }

    /// Jack does not wait for an answer to this any more.
    pub fn closed(&self, id: &str) {
        self.requests().requests.remove(id);
    }

    /// Jack's own id of a request counts from 1 again in each Jack.
    pub fn is_open(&self, id: &str) -> bool {
        self.requests().requests.contains_key(id)
    }

    /// Answers the request with this id of Jack's. `by` is who did, for what Jack tells its model.
    ///
    /// Only the first answer counts. False if nothing was sent: the request is not open, or this is no answer
    /// to one of its kind. It is still open in the second case.
    pub fn answer(&self, id: &str, answer: Answer, by: &str) -> bool {
        let mut open = self.requests();
        let reply = match (open.requests.get(id), answer) {
            (Some(PendingRequest::PermissionRequest(_)), Answer::Allow) => {
                permission(id, "allow", by)
            }
            (Some(PendingRequest::PermissionRequest(_)), Answer::Deny) => {
                permission(id, "deny", by)
            }
            (Some(PendingRequest::QuestionRequest(_)), Answer::Chosen(chosen)) => {
                question(id, false, &chosen, by)
            }
            (Some(PendingRequest::QuestionRequest(_)), Answer::Deny) => {
                question(id, true, &BTreeMap::new(), by)
            }
            _ => return false,
        };
        open.requests.remove(id);
        self.send(reply);
        true
    }

    /// Stops the turn that runs, with every request that is open in it. `by` is who did.
    ///
    /// False if nothing was sent, because the line has ended. Jack does not confirm it, and says `busy` if no
    /// turn runs any more.
    pub fn interrupt(&self, _: Recorded, by: &str) -> bool {
        // Held, so that the line cannot end in between.
        let open = self.requests();
        if !open.ended {
            self.send(json!({ "type": "interrupt", "author": by }));
        }
        !open.ended
    }

    pub fn has_ended(&self) -> bool {
        self.requests().ended
    }

    /// Ends the line, which makes Jack deny everything. Also call this when Jack has ended it.
    pub fn end(&self) {
        let mut open = self.requests();
        open.ended = true;
        open.requests.clear();
        let _ = self.out.send(None);
    }
}

/// The id that Jack gave to a request.
pub fn id_of(request: &PendingRequest) -> &str {
    match request {
        PendingRequest::PermissionRequest(request) => &request.request_id,
        PendingRequest::QuestionRequest(request) => &request.request_id,
    }
}

/// Jack also takes other words for a yes. These two are the only ones it ever gets.
fn permission(id: &str, decision: &'static str, by: &str) -> Value {
    json!({ "type": "permission_reply", "request_id": id, "decision": decision, "author": by })
}

fn question(id: &str, declined: bool, chosen: &BTreeMap<String, Vec<String>>, by: &str) -> Value {
    json!({
        "type": "question_reply", "request_id": id, "declined": declined, "answers": chosen, "author": by,
    })
}

/// Jack sees the end of the line when this returns, because it drops the daemon's half.
async fn send(mut to: OwnedWriteHalf, mut queue: mpsc::UnboundedReceiver<Option<Value>>) {
    while let Some(Some(message)) = queue.recv().await {
        if to
            .write_all(format!("{message}\n").as_bytes())
            .await
            .is_err()
        {
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use jack_pilot_proto::wire::resolved_by::DAEMON;
    use tokio::io::{AsyncBufReadExt, BufReader};

    use super::*;

    const ASKS: &str = r#"{"type":"permission_request","request_id":"p1","tool":"Bash","input":{"command":"cargo test --workspace"},"reason":"Needs a yes.","timeout_ms":120000,"seq":7,"ts":1}"#;
    const QUESTION: &str = r#"{"type":"question_request","request_id":"q2","timeout_ms":120000,"seq":8,"questions":[{"id":"q0","header":"Branch","question":"Which one?","multiSelect":false,"options":[{"label":"login-fix","description":"The new one","preview":null}]}]}"#;

    fn request(line: &str) -> PendingRequest {
        match Frame::read(line) {
            Some(Frame::Asks(request)) => request,
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn bridge_a_message_stays_as_it_is_written() {
        let deep = format!("{}{}", "[".repeat(5000), "]".repeat(5000));
        for msg in [
            r#"{"b":1.50,"a":"\u00e4 \"msg\": }","type":"result"}"#,
            r#"{ "x" : 1e999 , "y" : "\ud800" }"#,
            "7",
            &deep,
        ] {
            let line =
                format!(r#"{{"type":"frame","seq":1,"ts":2,"author":"a\",\"msg\":","msg":{msg}}}"#);
            assert_eq!(Frame::read(&line), Some(Frame::Message(msg)));
            let begin = message_in_part(&line.as_bytes()[..line.len() - 1]).unwrap();
            assert_eq!(&line[begin..line.len() - 1], msg);
        }
        assert_eq!(message_in_part(ASKS.as_bytes()), None);
        assert_eq!(message_in_part(br#"{"type":"frame","seq":1"#), None);
    }

    #[test]
    fn bridge_a_damaged_line_is_nothing() {
        for damaged in [
            "",
            "{}",
            "[]",
            "7",
            r#"{"type":"frame","seq":1}"#,
            r#"{"type":"frame","msg":{}"#,
            r#"{"type":"frame","msg":{}}}"#,
            r#"{"type":"frame","msg":{},}"#,
            r#"{"type":"frame","msg":{},"msg":{}}"#,
            r#"{"type":"frame" "msg":{}}"#,
            r#"{"type":["frame"],"msg":{}}"#,
            r#"{"type":"permission_request","request_id":"p1"}"#,
            r#"{"type":"permission_resolved"}"#,
        ] {
            assert_eq!(Frame::read(damaged), None, "{damaged}");
        }
        let ready = |proto| Some(Frame::Ready { proto });
        assert_eq!(Frame::read(r#"{"type":"ready","proto":1}"#), ready(Some(1)));
        assert_eq!(Frame::read(r#"{"type":"ready","proto":"1"}"#), ready(None));
        assert_eq!(Frame::read(r#"{"type":"ready"}"#), ready(None));
        assert_eq!(Frame::read(r#"{"type":"pong"}"#), Some(Frame::Other));
    }

    #[tokio::test]
    async fn bridge_only_the_first_fitting_answer_is_sent() {
        let (ours, jacks) = pair().unwrap();
        let (line, _read) = Line::open(ours).unwrap();
        jacks.set_nonblocking(true).unwrap();
        let mut sent = BufReader::new(UnixStream::from_std(jacks).unwrap()).lines();
        let mut next = async || {
            let line = sent.next_line().await.unwrap();
            line.map(|line| serde_json::from_str::<Value>(&line).unwrap())
        };
        let hello = json!({ "type": "hello", "proto": 1, "client": "jack-pilot", "from_seq": 0 });
        assert_eq!(next().await, Some(hello));

        let chosen = BTreeMap::from([("q0".to_string(), vec!["login-fix".to_string()])]);
        assert!(!line.answer("p1", Answer::Allow, "alex"));
        line.asked(request(ASKS));
        assert!(!line.answer("p1", Answer::Chosen(chosen.clone()), "alex"));
        assert!(line.answer("p1", Answer::Deny, "alex"));
        assert!(!line.answer("p1", Answer::Allow, "alex"));
        line.asked(request(QUESTION));
        assert!(!line.answer("q2", Answer::Allow, "alex"));
        assert!(line.answer("q2", Answer::Chosen(chosen), "alex"));
        line.asked(request(QUESTION));
        assert!(line.answer("q2", Answer::Deny, DAEMON));
        line.asked(request(ASKS));
        line.closed("p1");
        assert!(!line.answer("p1", Answer::Allow, "alex"));
        line.asked(request(ASKS));
        assert!(line.answer("p1", Answer::Allow, "alex"));

        // Nothing is open once the line has ended, and nothing opens again.
        line.asked(request(ASKS));
        line.end();
        assert!(!line.answer("p1", Answer::Allow, "alex"));
        line.asked(request(ASKS));
        assert!(!line.is_open("p1"));

        let reply = |decision| {
            Some(json!({
                "type": "permission_reply", "request_id": "p1", "decision": decision, "author": "alex",
            }))
        };
        assert_eq!(next().await, reply("deny"));
        assert_eq!(
            next().await,
            Some(json!({
                "type": "question_reply", "request_id": "q2", "declined": false,
                "answers": { "q0": ["login-fix"] }, "author": "alex",
            }))
        );
        assert_eq!(
            next().await,
            Some(json!({
                "type": "question_reply", "request_id": "q2", "declined": true, "answers": {},
                "author": "@daemon",
            }))
        );
        assert_eq!(next().await, reply("allow"));
        assert_eq!(next().await, None);
    }
}
