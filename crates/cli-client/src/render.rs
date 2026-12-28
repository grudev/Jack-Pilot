//! The messages of a session as text for a person. Everything in them is from outside.

use jack_pilot_proto::wire::{dropped_type, AgentFrame, Incoming, PilotMessage};
use serde_json::Value;

use crate::screen::{paragraph, printable};

/// Of what a tool gets and gives back. All of it is in the output with `--json`.
const TOOL_TEXT: usize = 200;

/// What a numbered message means for a turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Step<'a> {
    None,
    /// A prompt with this id is in the session. It gets a turn.
    Prompt(&'a str),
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
        AgentFrame::PermissionRequest(request) => format!(
            "[Jack asks if it may use {}: {} ({})]",
            printable(&request.tool),
            short(&request.input),
            printable(&request.reason)
        ),
        AgentFrame::QuestionRequest(request) => {
            let questions = request.questions.iter().map(|q| printable(&q.question));
            format!("[Jack asks: {}]", questions.collect::<Vec<_>>().join(" / "))
        }
        AgentFrame::PermissionResolved { decision, by, .. } => {
            let decision = format!("{decision:?}").to_lowercase();
            format!("[answered by {}: {decision}]", printable(by))
        }
        AgentFrame::QuestionResolved { by, declined, .. } => {
            let what = if *declined { "declined" } else { "answered" };
            format!("[{what} by {}]", printable(by))
        }
        _ => return None,
    })
}

fn daemon(author: Option<&str>, message: &PilotMessage) -> Option<String> {
    Some(match message {
        PilotMessage::Prompt { text, .. } => {
            let author = printable(author.unwrap_or("?"));
            format!("> [{author}] {}", paragraph(text))
        }
        PilotMessage::TurnLost => "[Jack ended in the middle of this turn]".into(),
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
