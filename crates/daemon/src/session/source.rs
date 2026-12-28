//! Where a session gets Jack's messages from.
//!
//! Without a line to Jack that is its standard output. With one, Jack writes each message to both, first to
//! its standard output. The line is the only source then, because it also has the requests, in the right
//! order. Standard output is read all the same, or Jack would stand still with a full pipe, and thrown away.
//! Only if it begins with something that is no message, that counts: this Jack is another one than expected,
//! and a person should not have to wait for a message that never comes.
//!
//! **When the line ends, Jack goes on**, and from then on its messages are only on standard output. So the
//! two are counted: what the line has not had yet is kept until it has, and what it already had is passed
//! over. No message is there twice, and none is missing. That is also how the last ones get here if Jack
//! ends before it has written them to the line.

use std::collections::VecDeque;
use std::sync::Arc;

use jack_pilot_proto::wire::{error_code, PendingRequest};
use serde::de::IgnoredAny;
use tokio::net::unix::OwnedReadHalf;
use tokio::process::ChildStdout;
use tokio::sync::watch;

use super::log::{note, Effect};
use super::process::{parse, Dropped, Line, Lines, Raw, LINE_LIMIT};
use crate::admin::printable;
use crate::jack::bridge::{self, Frame, PROTO};

/// What the line may have around a message, in bytes. The limit for the message itself is the same as on
/// standard output.
const AROUND: usize = 64 * 1024;
/// How much of standard output is kept until the line has it, in bytes. Of anything more, only the kind is
/// kept.
const SPARE: usize = 2 * LINE_LIMIT;

/// Called for each request of Jack's, in their order among the messages. It must not wait.
pub(in crate::session) type Asked = Arc<dyn Fn(&bridge::Line, &PendingRequest) + Send + Sync>;

pub(super) struct Source {
    stdout: Lines<ChildStdout>,
    stdout_ended: bool,
    line: Option<Listener>,
    /// Messages of standard output that did not come from the line yet.
    spare: VecDeque<(Line, Effect)>,
    /// How many came from the line that standard output did not have yet.
    early: usize,
    /// Whether there was a message yet.
    begun: bool,
    /// Why the line is gone. `None` for as long as it is there, and if there never was one.
    ended: watch::Sender<Option<String>>,
}

struct Listener {
    from: Lines<OwnedReadHalf>,
    to: bridge::Line,
    asked: Asked,
    /// Whether Jack has said that it speaks the same version.
    ready: bool,
}

enum Came {
    Line(Option<Raw>),
    Stdout(Option<Raw>),
}

impl Source {
    pub fn new(stdout: ChildStdout) -> Self {
        Self {
            stdout: Lines::new(stdout, LINE_LIMIT, 1),
            stdout_ended: false,
            line: None,
            spare: VecDeque::new(),
            early: 0,
            begun: false,
            ended: watch::Sender::new(None),
        }
    }

    pub fn listen(&mut self, to: bridge::Line, from: OwnedReadHalf, asked: Asked) {
        self.line = Some(Listener {
            // In a message of the line, everything is one level deeper.
            from: Lines::new(from, LINE_LIMIT + AROUND, 2),
            to,
            asked,
            ready: false,
        });
    }

    /// Gets why the line has ended.
    pub fn ended(&self) -> watch::Receiver<Option<String>> {
        self.ended.subscribe()
    }

    /// The next message, or `None` at the end. Nothing is lost if the caller stops waiting. An error means that
    /// the daemon does not speak this Jack's language, and comes only before the first message.
    pub async fn next(&mut self) -> Result<Option<(Line, Effect)>, String> {
        loop {
            let came = match &mut self.line {
                Some(line) => tokio::select! {
                    raw = line.from.next() => Came::Line(raw),
                    raw = self.stdout.next(), if !self.stdout_ended => Came::Stdout(raw),
                },
                None => {
                    if let Some(message) = self.spare.pop_front() {
                        self.begun = true;
                        return Ok(Some(message));
                    }
                    if self.stdout_ended {
                        return Ok(None);
                    }
                    Came::Stdout(self.stdout.next().await)
                }
            };
            let message = match came {
                Came::Line(None) => {
                    self.line_ends("Jack has ended it");
                    None
                }
                Came::Line(Some(raw)) => self.line_said(&raw)?,
                Came::Stdout(None) => {
                    self.stdout_ended = true;
                    None
                }
                Came::Stdout(Some(raw)) => self.stdout_said(&raw),
            };
            if message.is_some() {
                self.begun = true;
                return Ok(message);
            }
        }
    }

    fn line_said(&mut self, raw: &Raw) -> Result<Option<(Line, Effect)>, String> {
        let Some(line) = &mut self.line else {
            return Ok(None);
        };
        let frame = if raw.is_cut() {
            // Only a message can be told from its beginning. Whatever else this was, it is gone.
            bridge::message_in_part(&raw.line).map(|begin| Err(raw.bytes - begin - 1))
        } else {
            let text = std::str::from_utf8(&raw.line).ok();
            text.and_then(Frame::read).map(Ok)
        };
        let Some(frame) = frame else {
            self.line_ends("a line in it was damaged");
            return Ok(None);
        };
        if !line.ready {
            let proto = match frame {
                Ok(Frame::Ready { proto }) => proto,
                _ => return Err("its private line does not begin with `ready`".into()),
            };
            if proto != Some(PROTO) {
                let proto = proto.map_or("an unknown version".into(), |v| format!("version {v}"));
                return Err(format!(
                    "it speaks {proto} on its private line, and the daemon only version {PROTO}"
                ));
            }
            line.ready = true;
            return Ok(None);
        }
        let message = match frame {
            Ok(Frame::Message(text)) => {
                let (message, effect) = parse(&Raw::whole(text));
                if text.len() > LINE_LIMIT {
                    (too_long(text.len()), effect)
                } else {
                    (message, effect)
                }
            }
            Err(bytes) => (too_long(bytes), raw.effect()),
            Ok(Frame::Asks(request)) => {
                line.to.asked(request.clone());
                (line.asked)(&line.to, &request);
                return Ok(None);
            }
            Ok(Frame::Closed { id }) => {
                line.to.closed(&id);
                return Ok(None);
            }
            // An answer that came after the end of its request, or an interrupt after the end of its turn: too
            // late, and nothing is wrong.
            Ok(Frame::Refused { code })
                if [error_code::NOT_PENDING, error_code::BUSY].contains(&code.as_str()) =>
            {
                return Ok(None);
            }
            Ok(Frame::Refused { code }) => {
                let code = printable(&code);
                note(&format!(
                    "Jack refused something on its private line: {code}"
                ));
                return Ok(None);
            }
            Ok(Frame::Ready { .. } | Frame::Other) => return Ok(None),
        };
        if self.spare.pop_front().is_none() {
            self.early += 1;
        }
        Ok(Some(message))
    }

    /// What to take from standard output, if anything.
    fn stdout_said(&mut self, raw: &Raw) -> Option<(Line, Effect)> {
        let message = parse(raw);
        let is_on_line = is_on_line(raw, &message.0);
        if self.early > 0 && is_on_line {
            self.early -= 1;
            return None;
        }
        let first = !self.begun && self.spare.is_empty();
        if self.line.is_none() || (first && !is_on_line) {
            return Some(message);
        }
        if is_on_line {
            self.spare.push_back(message);
            self.shrink_spare();
        }
        None
    }

    fn shrink_spare(&mut self) {
        let size = |line: &Line| match line {
            Line::Message(text) => text.len(),
            Line::Dropped { .. } => 0,
        };
        let mut all: usize = self.spare.iter().map(|(line, _)| size(line)).sum();
        for (line, _) in &mut self.spare {
            if all <= SPARE {
                return;
            }
            let bytes = size(line);
            if bytes > 0 {
                all -= bytes;
                *line = too_long(bytes);
            }
        }
    }

    /// Jack denies everything from now on. The next message comes from standard output.
    fn line_ends(&mut self, why: &str) {
        if let Some(line) = self.line.take() {
            line.to.end();
            self.ended.send_replace(Some(why.into()));
        }
    }
}

fn too_long(bytes: usize) -> Line {
    Line::Dropped {
        why: Dropped::TooLong,
        bytes: bytes as u64,
    }
}

/// Jack leaves out of the line what is not JSON. What only this daemon cannot use is there all the same.
fn is_on_line(raw: &Raw, message: &Line) -> bool {
    match message {
        Line::Message(_) => true,
        Line::Dropped { .. } => {
            raw.is_cut() || serde_json::from_slice::<IgnoredAny>(&raw.line).is_ok()
        }
    }
}
