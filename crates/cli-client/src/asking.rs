//! What Jack asks during a `chat`, and which line of the input answers it.
//!
//! - **One request at a time,** the oldest first, and whole. If another message of the session is shown
//!   meanwhile, the request comes again after it: what somebody answers is what they saw last.
//! - **A line belongs to what was asked when it was typed.** One from before the request is a prompt, as it
//!   was meant. One for a request that is over is told so, and never goes to Jack as a prompt.
//! - **An answer can be late.** After somebody else has closed a request, the first line that looks like an answer
//!   may still be for that one. It neither answers the next request nor becomes a prompt, and the person is told.
//!   This ends with a prompt that is typed while nothing is asked.
//! - **Nothing else is an answer:** not the end of the input, and not a line that is typed while there is no
//!   connection. After a lost connection the person is asked again.

use std::collections::VecDeque;
use std::time::Duration;

use anyhow::Result;
use jack_pilot_proto::wire::{error_code, ClientFrame, Decision, PendingRequest, Question};
use serde_json::json;
use tokio::time::Instant;

use crate::input::{Input, Line, Text};
use crate::render;
use crate::screen::{printable, Screen};

/// How long the daemon may take to say what became of an answer. Then a new connection shows it.
const CONFIRM_TIME: Duration = Duration::from_secs(30);

/// What a person says to a request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Reply {
    Decision(Decision),
    /// The labels that were chosen, for each question in its order.
    Chosen(Vec<Vec<String>>),
    Declined,
}

impl Reply {
    /// `None` if this is no answer to a request of this kind. The first text is the id of the message.
    pub fn message(self, request: &PendingRequest) -> Option<(String, ClientFrame)> {
        let id = uuid::Uuid::new_v4().to_string();
        let request_id = id_of(request).to_string();
        let message = match (self, request) {
            (Self::Decision(decision), PendingRequest::PermissionRequest(_)) => {
                ClientFrame::PermissionReply {
                    request_id,
                    decision,
                    id: id.clone(),
                }
            }
            (Self::Chosen(chosen), PendingRequest::QuestionRequest(request)) => {
                if chosen.len() != request.questions.len() {
                    return None;
                }
                let ids = request.questions.iter().map(|q| q.id.clone());
                ClientFrame::QuestionReply {
                    request_id,
                    declined: false,
                    answers: ids.zip(chosen).collect(),
                    id: id.clone(),
                }
            }
            (Self::Declined, PendingRequest::QuestionRequest(_)) => ClientFrame::QuestionReply {
                request_id,
                declined: true,
                answers: Default::default(),
                id: id.clone(),
            },
            _ => return None,
        };
        Some((id, message))
    }
}

pub(crate) fn id_of(request: &PendingRequest) -> &str {
    match request {
        PendingRequest::PermissionRequest(request) => &request.request_id,
        PendingRequest::QuestionRequest(request) => &request.request_id,
    }
}

fn seq_of(request: &PendingRequest) -> u64 {
    match request {
        PendingRequest::PermissionRequest(request) => request.seq,
        PendingRequest::QuestionRequest(request) => request.seq,
    }
}

/// The labels for numbers such as `2` or `1,3`. `None` if they are not exactly what the question allows.
pub(crate) fn choice(question: &Question, text: &str) -> Option<Vec<String>> {
    let mut numbers = Vec::new();
    for number in text.split(',').map(str::trim) {
        if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        let number: usize = number.parse().ok()?;
        if numbers.contains(&number) {
            return None;
        }
        numbers.push(number);
    }
    if numbers.len() > 1 && !question.multi_select {
        return None;
    }
    let label = |number: &usize| question.options.get(number.checked_sub(1)?);
    let labels = numbers.iter().map(|n| Some(label(n)?.label.clone()));
    labels.collect()
}

/// What one line says to a request, of which `chosen` is answered already.
enum Said {
    All(Reply),
    /// To one of several questions.
    Part(Vec<String>),
    Nothing,
}

fn said(request: &PendingRequest, chosen: &[Vec<String>], line: &str) -> Said {
    match request {
        PendingRequest::PermissionRequest(_) => match line {
            "y" => Said::All(Reply::Decision(Decision::Allow)),
            "n" => Said::All(Reply::Decision(Decision::Deny)),
            _ => Said::Nothing,
        },
        PendingRequest::QuestionRequest(_) if line == "d" => Said::All(Reply::Declined),
        PendingRequest::QuestionRequest(request) => {
            let question = request.questions.get(chosen.len());
            match question.and_then(|question| choice(question, line)) {
                Some(labels) if chosen.len() + 1 == request.questions.len() => {
                    Said::All(Reply::Chosen([chosen, &[labels]].concat()))
                }
                Some(labels) => Said::Part(labels),
                None => Said::Nothing,
            }
        }
    }
}

/// Whether a person can have meant this line for the request, whichever of its questions was the next.
fn looks_like_an_answer(request: &PendingRequest, line: &str) -> bool {
    match request {
        PendingRequest::PermissionRequest(_) => !matches!(said(request, &[], line), Said::Nothing),
        PendingRequest::QuestionRequest(request) => {
            line == "d" || request.questions.iter().any(|q| choice(q, line).is_some())
        }
    }
}

/// What a line of the input is.
pub(crate) enum Taken {
    /// Nothing for this module.
    Prompt(Line),
    Answer(ClientFrame),
    /// It was no answer, and the person knows.
    Done,
}

/// An answer that the daemon has not confirmed yet.
struct Given {
    /// Of the message.
    id: String,
    request: String,
    until: Instant,
}

/// A request that the person was asked and that is over, and how.
struct Over {
    request: PendingRequest,
    how: Option<String>,
}

#[derive(Default)]
pub(crate) struct Asking {
    connected: bool,
    /// The newest number when this connection began.
    newest: u64,
    /// Oldest first.
    open: Vec<PendingRequest>,
    /// The request that the person was asked last, if it is still open.
    asked: Option<String>,
    /// Whether it is the last thing on the screen.
    on_screen: bool,
    /// The answers to its first questions.
    chosen: Vec<Vec<String>>,
    /// From which place of the input on a line answers which request, or none.
    places: VecDeque<(u64, Option<String>)>,
    given: Option<Given>,
    over: Option<Over>,
    /// Somebody else closed the request in `over`, and the person's answer to it may still come.
    surprise: bool,
}

impl Asking {
    /// A new connection, with the requests that are open at its start.
    pub fn begin(&mut self, open: Vec<PendingRequest>, newest: u64, input: &Input) {
        let gone = self.asked.clone().filter(|id| !is_in(&open, id));
        if let Some(id) = gone {
            // Its end is in the history, if the Mac still has that.
            self.close(&id, None, input);
            self.surprise = true;
        }
        self.connected = true;
        (self.open, self.newest) = (open, newest);
        self.on_screen = false;
        self.chosen.clear();
        self.given = None;
    }

    pub fn lost(&mut self) {
        self.connected = false;
        self.given = None;
    }

    /// A request from the session. Returns whether it is open: one from before may be over already.
    pub fn came(&mut self, request: PendingRequest) -> bool {
        if is_in(&self.open, id_of(&request)) {
            return true;
        }
        let is_new = seq_of(&request) > self.newest;
        if is_new {
            self.open.push(request);
        }
        is_new
    }

    /// Whether another one is answered before it.
    pub fn is_behind(&self, id: &str) -> bool {
        self.open.first().is_some_and(|first| id_of(first) != id)
    }

    /// Something else is on the screen now.
    pub fn scrolled(&mut self) {
        self.on_screen = false;
    }

    /// Nobody can answer this request any more. To be called before the person reads that.
    pub fn closed(&mut self, id: &str, how: String, input: &Input) {
        let ours = self.given.as_ref().is_some_and(|given| given.request == id);
        if let Some(over) = &mut self.over {
            if id_of(&over.request) == id {
                over.how = Some(how);
                return;
            }
        }
        // The end of another one says nothing about that.
        self.surprise |= self.asked.as_deref() == Some(id) && !ours;
        self.close(id, Some(how), input);
    }

    fn close(&mut self, id: &str, how: Option<String>, input: &Input) {
        let was_asked = self.asked.as_deref() == Some(id);
        if was_asked {
            self.asked = None;
            self.chosen.clear();
            self.places.push_back((input.now(), None));
        }
        if let Some(at) = self.open.iter().position(|open| id_of(open) == id) {
            let request = self.open.remove(at);
            if was_asked {
                self.over = Some(Over { request, how });
            }
        }
    }

    /// Asks for the oldest open request, if that is not on the screen already.
    pub fn ask(&mut self, screen: Screen, input: &Input) -> Result<()> {
        let Some(request) = self.open.first().filter(|_| self.given.is_none()) else {
            return Ok(());
        };
        let id = id_of(request);
        let is_new = self.asked.as_deref() != Some(id);
        if self.on_screen && !is_new {
            return Ok(());
        }
        if !screen.json {
            screen.show(&json!(request), &render::request(request))?;
        }
        if is_new {
            // Before the question, so that whoever waits for that can answer at once.
            self.places.push_back((input.now(), Some(id.into())));
            self.asked = Some(id.into());
            self.chosen.clear();
        }
        self.on_screen = true;
        self.question(screen, "asking")
    }

    fn question(&self, screen: Screen, what: &str) -> Result<()> {
        let Some(request) = self.open.first() else {
            return Ok(());
        };
        let number = self.chosen.len();
        let json = json!({ "client": what, "request_id": id_of(request), "question": number + 1 });
        screen.note(&json, &render::how_to_answer(request, number))
    }

    /// Which request a line that began here is for.
    fn asked_at(&mut self, start: u64) -> Option<String> {
        while self.places.get(1).is_some_and(|(from, _)| *from <= start) {
            self.places.pop_front();
        }
        let (from, id) = self.places.front()?;
        id.clone().filter(|_| *from <= start)
    }

    pub fn take(&mut self, line: Line, screen: Screen) -> Result<Taken> {
        let asked = self.asked_at(line.start);
        let text = match &line.text {
            Text::Whole(line) | Text::Unfinished(line) => std::str::from_utf8(line).ok(),
            Text::TooLong => None,
        };
        let text = text.map(|text| text.trim_end_matches(['\r', '\n']));
        let not_used = |id: &str, code: &str, why: &str| {
            let json = json!({ "client": "not_used", "request_id": id, "code": code });
            screen.note(&json, &format!("[{why}]"))?;
            Ok(Taken::Done)
        };
        // Somebody else was faster, and the person may not have read that yet. The next request can be on the
        // screen already, and they have not seen it.
        if let (Some(over), Some(text), true) = (&self.over, text, self.surprise) {
            let next = asked.as_ref().and(self.open.first());
            let mut either = [Some(&over.request), next].into_iter().flatten();
            if either.any(|request| looks_like_an_answer(request, text)) {
                self.surprise = false;
                // What is open now is asked again, whole.
                self.on_screen = false;
                let why = format!(
                    "{}, and this was not used. If you mean something else with it, type it again",
                    over.told()
                );
                return not_used(id_of(&over.request), error_code::NOT_PENDING, &why);
            }
            // A prompt, with nothing asked: they know that it is over.
            if !text.is_empty() && self.asked.is_none() {
                self.surprise = false;
            }
        }
        let Some(id) = asked else {
            return Ok(Taken::Prompt(line));
        };
        if self.asked.as_ref() != Some(&id) {
            if text == Some("") {
                return Ok(Taken::Done);
            }
            let over = self.over.as_ref().filter(|over| id_of(&over.request) == id);
            let told = over.map_or_else(|| ALREADY.into(), Over::told);
            let why = format!("{told}, and this was not used");
            return not_used(&id, error_code::NOT_PENDING, &why);
        }
        if self.given.is_some() {
            let why = "your answer is on its way, and this was not used";
            return not_used(&id, "on_its_way", why);
        }
        if !self.connected {
            let why = "there is no connection, so this answered nothing. You will be asked again";
            return not_used(&id, "offline", why);
        }
        if matches!(line.text, Text::Unfinished(_)) {
            let why = "the input ended before Enter, so this answered nothing";
            return not_used(&id, "unfinished", why);
        }
        let Some(request) = self.open.first() else {
            return Ok(Taken::Done);
        };
        let reply = match said(request, &self.chosen, text.unwrap_or_default()) {
            Said::All(reply) => reply,
            Said::Part(labels) => {
                self.chosen.push(labels);
                self.question(screen, "asking")?;
                return Ok(Taken::Done);
            }
            Said::Nothing => {
                self.question(screen, "asking_again")?;
                return Ok(Taken::Done);
            }
        };
        let Some((message_id, message)) = reply.message(request) else {
            return Ok(Taken::Done);
        };
        screen.show_json(&json!({ "client": "answering", "id": message_id, "request_id": id }))?;
        self.given = Some(Given {
            id: message_id,
            request: id,
            until: Instant::now() + CONFIRM_TIME,
        });
        Ok(Taken::Answer(message))
    }

    /// Until when the daemon has to say what became of the last answer.
    pub fn until(&self) -> Option<Instant> {
        self.given.as_ref().map(|given| given.until)
    }

    /// The daemon has said what became of the message with this id: nothing, or the code and the text of an
    /// error. Returns whether that was an answer from here.
    pub fn outcome(
        &mut self,
        id: &str,
        error: Option<(&str, &str)>,
        screen: Screen,
        input: &Input,
    ) -> Result<bool> {
        let Some(given) = self.given.take_if(|given| given.id == id) else {
            return Ok(false);
        };
        let request = given.request;
        match error {
            None => self.close(&request, None, input),
            Some((error_code::NOT_PENDING, _)) => {
                self.close(&request, None, input);
                let over = self.over.as_ref();
                let over = over.filter(|over| id_of(&over.request) == request);
                let (by, told) = match over {
                    Some(over) => (over.how.clone(), over.told()),
                    None => (None, ALREADY.into()),
                };
                let json =
                    json!({ "client": "already_answered", "request_id": request, "how": by });
                screen.note(&json, &format!("[{told}. Your answer changed nothing]"))?;
            }
            Some((code, why)) => {
                let json = json!({ "client": "not_taken", "request_id": request, "code": code,
                                   "message": why });
                let text = format!("[your answer did not count: {}]", printable(why));
                screen.note(&json, &text)?;
                self.chosen.clear();
                self.on_screen = false;
            }
        }
        Ok(true)
    }
}

/// When it is not known by whom, or whether at all.
const ALREADY: &str = "this was already answered, or its turn is over";

impl Over {
    fn told(&self) -> String {
        match &self.how {
            Some(how) => format!("already answered: {how}"),
            None => ALREADY.into(),
        }
    }
}

fn is_in(open: &[PendingRequest], id: &str) -> bool {
    open.iter().any(|request| id_of(request) == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn question(multi: bool) -> Question {
        let option = |label: &str| json!({ "label": label, "description": "" });
        let options = ["Red", "Green", "Blue"].map(option);
        let question = json!({ "id": "q0", "header": "Color", "question": "Which one?",
                               "multiSelect": multi, "options": options });
        serde_json::from_value(question).unwrap()
    }

    #[test]
    fn client_takes_only_numbers_that_the_question_has() {
        let (one, more) = (question(false), question(true));
        assert_eq!(choice(&one, "2").unwrap(), ["Green"]);
        assert_eq!(choice(&more, "3, 1").unwrap(), ["Blue", "Red"]);
        assert_eq!(choice(&one, "1,2"), None);
        for bad in [
            "",
            " ",
            "0",
            "4",
            "+1",
            "1,",
            "1,1",
            "1 2",
            "y",
            "Red",
            "99999999999999999999",
        ] {
            assert_eq!(choice(&more, bad), None, "{bad}");
        }
    }

    #[test]
    fn client_takes_only_y_and_n_for_a_permission() {
        let request = json!({ "type": "permission_request", "request_id": "r", "tool": "Bash", "input": {},
                              "reason": "", "timeout_ms": 1, "seq": 1, "ts": 1 });
        let request: PendingRequest = serde_json::from_value(request).unwrap();
        for bad in [
            "", " ", "Y", "yes", "y ", " y", "yn", "1", "d", "allow", "\u{443}",
        ] {
            assert!(matches!(said(&request, &[], bad), Said::Nothing), "{bad}");
        }
        let is = |line, wanted| matches!(said(&request, &[], line), Said::All(Reply::Decision(d)) if d == wanted);
        assert!(is("y", Decision::Allow) && is("n", Decision::Deny));
    }
}
