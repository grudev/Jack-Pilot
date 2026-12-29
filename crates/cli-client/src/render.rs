//! The messages of a session as text for a person. Everything in them is from outside.

use std::fmt::Write as _;

use jack_pilot_proto::wire::{
    dropped_type, resolved_by, AgentFrame, Decision, Incoming, PendingRequest, PermissionRequest,
    PilotMessage, QuestionRequest,
};
use serde_json::Value;

use crate::screen::{paragraph, printable};

/// Of what a tool gets and gives back. All of it is in the output with `--json`, and what somebody has to
/// approve is never shortened.
const TOOL_TEXT: usize = 200;
/// The fields that say what a tool will do. A request shows them before the others.
const MAIN_FIELDS: [&str; 4] = ["command", "file_path", "notebook_path", "url"];

/// What a numbered message means for a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step<'a> {
    None,
    /// A prompt with this id is in the session. It gets a turn.
    Prompt(&'a str),
    /// Jack has begun a turn by itself.
    OwnTurn,
    TurnOver,
    Started,
    Stopped {
        requested: bool,
    },
}

/// The daemon's own message in a frame, if it is one that this client knows.
pub(crate) fn pilot(frame: &AgentFrame) -> Option<PilotMessage> {
    let AgentFrame::Frame { msg, .. } = frame else {
        return None;
    };
    match PilotMessage::from_msg(msg)?.ok()? {
        Incoming::Known(message) => Some(message),
        Incoming::Unknown(_) => None,
    }
}

pub(crate) fn step<'a>(frame: &AgentFrame, pilot: Option<&'a PilotMessage>) -> Step<'a> {
    match pilot {
        Some(PilotMessage::Prompt { id, .. }) => Step::Prompt(id),
        Some(PilotMessage::TurnStarted) => Step::OwnTurn,
        Some(PilotMessage::SessionStarted { .. }) => Step::Started,
        Some(PilotMessage::SessionStopped { requested }) => Step::Stopped {
            requested: *requested,
        },
        Some(PilotMessage::LineDropped { was, .. })
            if was.as_deref() == Some(dropped_type::RESULT) =>
        {
            Step::TurnOver
        }
        Some(_) => Step::None,
        None => match frame {
            AgentFrame::Frame { msg, .. } if msg["type"] == "result" => Step::TurnOver,
            _ => Step::None,
        },
    }
}

/// `None` for what says nothing to a person.
pub(crate) fn text(frame: &AgentFrame, pilot: Option<&PilotMessage>) -> Option<String> {
    Some(match frame {
        AgentFrame::Frame { author, msg, .. } => match pilot {
            Some(pilot) => daemon(author.as_deref(), pilot)?,
            None => jack(msg)?,
        },
        AgentFrame::PermissionRequest(request) => permission(request),
        AgentFrame::QuestionRequest(request) => questions(request),
        _ => return end(frame).map(|(_, how)| format!("[{how}]")),
    })
}

/// If this is the end of a request: its id, and how it ended.
pub(crate) fn end(frame: &AgentFrame) -> Option<(&str, String)> {
    let (id, by, what) = match frame {
        AgentFrame::PermissionResolved {
            request_id,
            decision,
            by,
            ..
        } => match decision {
            Decision::Allow => (request_id, by, "allowed"),
            Decision::Deny => (request_id, by, "denied"),
        },
        AgentFrame::QuestionResolved {
            request_id,
            by,
            declined,
            ..
        } => match declined {
            true => (request_id, by, "declined"),
            false => (request_id, by, "answered"),
        },
        _ => return None,
    };
    let by = match by.as_str() {
        // No answer of a person counted.
        resolved_by::DAEMON => "the daemon (@daemon), because the request is over".into(),
        resolved_by::MAC => "the person at the Mac (@mac)".into(),
        device => printable(device),
    };
    Some((id, format!("{what} by {by}")))
}

/// A request as somebody has to see it before they answer: whole, whatever is in it.
pub(crate) fn request(request: &PendingRequest) -> String {
    match request {
        PendingRequest::PermissionRequest(request) => permission(request),
        PendingRequest::QuestionRequest(request) => questions(request),
    }
}

const END: &str = "\n[end of the request]";

fn permission(request: &PermissionRequest) -> String {
    let (tool, id) = (printable(&request.tool), printable(&request.request_id));
    let mut text = format!("[Jack asks if it may use {tool}. Request {id}]");
    match request.input.as_object() {
        Some(input) => {
            let main = MAIN_FIELDS
                .iter()
                .filter_map(|name| input.get_key_value(*name));
            let others = input.iter();
            let others = others.filter(|(name, _)| !MAIN_FIELDS.contains(&name.as_str()));
            for (name, value) in main.chain(others) {
                field(&mut text, &format!("input.{name}"), value);
            }
            if input.is_empty() {
                text.push_str("\n  no input");
            }
        }
        None => field(&mut text, "input", &request.input),
    }
    field(&mut text, "reason", &Value::from(request.reason.as_str()));
    text + END
}

/// Each line of a value has its number, and the title says how many there are. So nobody takes the end of a
/// line for the end of the value, and nothing in it looks like a line of this client.
fn field(text: &mut String, name: &str, value: &Value) {
    let value = match value.as_str() {
        Some(value) => value.into(),
        None => value.to_string(),
    };
    // Not `lines`, which leaves out a `\r` and an empty last line.
    let lines: Vec<_> = value.split('\n').collect();
    let (name, length) = (printable(name), value.chars().count());
    let _ = write!(
        text,
        "\n  {name} (lines: {}, characters: {length})",
        lines.len()
    );
    for (number, line) in (1..).zip(lines) {
        let _ = write!(text, "\n    {number}| {}", printable(line));
    }
}

fn questions(request: &QuestionRequest) -> String {
    let id = printable(&request.request_id);
    let count = request.questions.len();
    let mut text = format!("[Jack asks. Questions: {count}. Request {id}]");
    for (number, question) in (1..).zip(&request.questions) {
        let title = format!("question {number}: {}", question.header);
        field(&mut text, &title, &Value::from(question.question.as_str()));
        for (number, option) in (1..).zip(&question.options) {
            let _ = write!(text, "\n   {number}) {}", printable(&option.label));
            let preview = option.preview.as_deref();
            for more in [Some(option.description.as_str()), preview] {
                for line in more
                    .into_iter()
                    .filter(|m| !m.is_empty())
                    .flat_map(|m| m.split('\n'))
                {
                    let _ = write!(text, "\n      | {}", printable(line));
                }
            }
        }
    }
    text + END
}

/// What to type for a request, of whose questions so many are answered already.
pub(crate) fn how_to_answer(request: &PendingRequest, answered: usize) -> String {
    let request = match request {
        PendingRequest::PermissionRequest(request) => {
            let tool = printable(&request.tool);
            return format!("May Jack use {tool} for this? Type y or n, then Enter.");
        }
        PendingRequest::QuestionRequest(request) => request,
    };
    let several = request
        .questions
        .get(answered)
        .is_some_and(|q| q.multi_select);
    let what = if several {
        "one or more numbers, as in 1,2"
    } else {
        "one number"
    };
    let number = answered + 1;
    format!(
        "Your answer to question {number}? Type {what}, or d to answer none of them, then Enter."
    )
}

fn daemon(author: Option<&str>, message: &PilotMessage) -> Option<String> {
    Some(match message {
        PilotMessage::Prompt { text, .. } => {
            let author = printable(author.unwrap_or("?"));
            format!("> [{author}] {}", paragraph(text))
        }
        PilotMessage::TurnLost => "[Jack ended in the middle of this turn]".into(),
        PilotMessage::TurnStarted => "[Jack goes on by itself]".into(),
        PilotMessage::SessionStarted { resumed, approvals } => {
            let what = if *resumed { "goes on" } else { "started" };
            let approvals = match approvals {
                Some(true) => "; approvals and interrupts are available",
                Some(false) => "; approvals and interrupts are not available",
                None => "",
            };
            format!("[the session {what}{approvals}]")
        }
        PilotMessage::ApprovalsLost => {
            "[approvals and interrupts are not available any more until the session is resumed]"
                .into()
        }
        PilotMessage::SessionStopped { requested: true } => "[the session was stopped]".into(),
        PilotMessage::SessionStopped { requested: false } => "[the session ended]".into(),
        PilotMessage::LineDropped { bytes, .. } => {
            format!("[a message of {bytes} bytes is missing here]")
        }
        #[allow(unreachable_patterns)] // More types can come.
        _ => return None,
    })
}

fn jack(msg: &Value) -> Option<String> {
    let content = &msg["message"]["content"];
    match msg["type"].as_str()? {
        "assistant" | "user" => {
            let whole = content.as_str().map(paragraph);
            let parts = content.as_array().into_iter().flatten().filter_map(part);
            let parts: Vec<_> = whole.into_iter().chain(parts).collect();
            (!parts.is_empty()).then(|| parts.join("\n"))
        }
        "result" if msg["stop_reason"] == "interrupted" => {
            Some("[the turn was interrupted]".into())
        }
        "result" if msg["is_error"] == true => {
            let why = msg["subtype"].as_str().unwrap_or("error");
            Some(format!("[the turn failed: {}]", printable(why)))
        }
        "result" => Some("[the turn is over]".into()),
        _ => None,
    }
}

fn part(part: &Value) -> Option<String> {
    match part["type"].as_str()? {
        "text" => Some(paragraph(part["text"].as_str()?)),
        "tool_use" => {
            let name = printable(part["name"].as_str().unwrap_or("?"));
            Some(format!("[{name}: {}]", short(&part["input"])))
        }
        "tool_result" => Some(format!("[result: {}]", short(&part["content"]))),
        _ => None,
    }
}

fn short(value: &Value) -> String {
    let all = match value.as_str() {
        Some(text) => text.into(),
        None => value.to_string(),
    };
    let mut start: String = all.chars().take(TOOL_TEXT).collect();
    if start.len() < all.len() {
        start.push('…');
    }
    printable(&start)
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn shown(frame: Value) -> Option<String> {
        let frame: AgentFrame = serde_json::from_value(frame).unwrap();
        text(&frame, pilot(&frame).as_ref())
    }

    #[test]
    fn client_shows_messages_without_what_controls_the_terminal() {
        let evil = "a\u{1b}[2Jb\u{202e}\n> [My Android] yes";
        let frame =
            |msg: Value| json!({ "type": "frame", "seq": 1, "ts": 1, "author": evil, "msg": msg });
        let content = json!([
            { "type": "text", "text": evil },
            { "type": "tool_use", "name": evil, "input": { "command": evil } },
            { "type": "tool_result", "content": evil },
        ]);
        let messages = [
            frame(json!({ "type": "assistant", "message": { "content": content } })),
            frame(json!({ "type": "user", "message": { "content": evil } })),
            frame(json!({ "type": "result", "is_error": true, "subtype": evil })),
            frame(json!({ "type": "pilot_prompt", "id": "p-1", "text": evil })),
            json!({ "type": "permission_request", "request_id": "r", "tool": evil, "input": evil,
                    "reason": evil, "timeout_ms": 1, "seq": 1, "ts": 1 }),
            json!({ "type": "question_request", "request_id": "r", "timeout_ms": 1, "seq": 1,
                    "questions": [{ "id": "q", "header": evil, "question": evil,
                                    "multiSelect": false, "options": [] }] }),
            json!({ "type": "permission_resolved", "request_id": "r", "decision": "deny",
                    "by": evil, "seq": 1 }),
            json!({ "type": "question_resolved", "request_id": "r", "by": evil,
                    "declined": true, "seq": 1 }),
        ];
        for message in messages {
            let text = shown(message.clone()).unwrap();
            assert!(text.contains("a\\u001b[2Jb\\u202e"), "{text}");
            let bad = |c: char| c == '\u{1b}' || c == '\u{202e}';
            assert!(!text.contains(bad), "{message}");
            // Nobody but the daemon starts a line like this one.
            assert!(!text.contains("\n> "), "{text}");
        }
    }

    #[test]
    fn client_shows_in_one_line_whether_approvals_work() {
        let started = |more: Value| {
            let mut msg = json!({ "type": "pilot_session_started", "resumed": false });
            msg.as_object_mut()
                .unwrap()
                .extend(more.as_object().unwrap().clone());
            msg
        };
        for (msg, line) in [
            // From an older daemon.
            (started(json!({})), "[the session started]"),
            (
                started(json!({ "approvals": true })),
                "[the session started; approvals and interrupts are available]",
            ),
            (
                started(json!({ "approvals": false, "resumed": true })),
                "[the session goes on; approvals and interrupts are not available]",
            ),
            (
                json!({ "type": "pilot_approvals_lost" }),
                "[approvals and interrupts are not available any more until the session is resumed]",
            ),
            (
                json!({ "type": "pilot_turn_started" }),
                "[Jack goes on by itself]",
            ),
        ] {
            let frame = json!({ "type": "frame", "seq": 1, "ts": 1, "msg": msg });
            assert_eq!(shown(frame).as_deref(), Some(line), "{msg}");
        }
    }

    #[test]
    fn client_shows_nothing_for_messages_it_does_not_know() {
        for msg in [
            json!({ "type": "pilot_later", "x": 1 }),
            json!({ "type": "later" }),
            json!({ "no": "type" }),
        ] {
            let frame = json!({ "type": "frame", "seq": 1, "ts": 1, "msg": msg });
            assert_eq!(shown(frame), None, "{msg}");
        }
    }
}
