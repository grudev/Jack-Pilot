//! One answer or one interrupt, and then the end: for scripts and tests.
//!
//! An answer names its request. There is no command for the next one or for all of them, because nobody would have
//! seen what they approve.

use std::time::Duration;

use anyhow::{bail, Result};
use jack_pilot_proto::wire::{
    error_code, AgentFrame, ClientFrame, Decision, Incoming, PendingRequest,
};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::time::timeout;

use crate::asking::{choice, id_of, Reply};
use crate::chat;
use crate::client::Client;
use crate::failure::Failure;
use crate::link::Link;
use crate::render;
use crate::screen::Screen;

/// For Jack to take an answer or an interrupt, and for the history of a session.
const TIME: Duration = Duration::from_secs(60);
/// Above every number that a message can have. The daemon sends only what comes from now on.
const LATEST: u64 = (1 << 53) - 1;

/// Behind each text that names a stop. The daemon's texts don't say where the steps are.
pub(crate) const STEPS: &str =
    "The README of Jack Pilot has the steps to end a command that goes on: \
     \"End a command that still runs\".";

pub(crate) enum How {
    Decision(Decision),
    /// The numbers for each question.
    Choose(Vec<String>),
    Decline,
}

pub(crate) async fn run(
    screen: Screen,
    client: &Client,
    session: &str,
    id: &str,
    how: How,
) -> Result<()> {
    let (mut link, ready) = chat::open(client, session, LATEST).await?;
    let mut open = pending(&ready).into_iter();
    let Some(request) = open.find(|request| id_of(request) == id) else {
        link.close().await;
        return Err(over(client, session, id).await?.into());
    };
    let (reply, done) = reply(&request, how)?;
    let Some((message_id, message)) = reply.message(&request) else {
        bail!("this is no answer to a request of this kind. Nothing was sent");
    };
    screen.show(&json!(request), &render::request(&request))?;
    link.send(&message).await?;
    let outcome = outcome(&mut link, &message_id).await;
    link.close().await;
    match outcome {
        Ok(raw) => screen.show(&raw, done),
        // Between the look and the answer.
        Err(Failure::Refused { code, .. }) if code == error_code::NOT_PENDING => {
            Err(over(client, session, id).await?.into())
        }
        Err(failure) => Err(failure.into()),
    }
}

pub(crate) async fn interrupt(screen: Screen, client: &Client, session: &str) -> Result<()> {
    let (mut link, _) = chat::open(client, session, LATEST).await?;
    let id = uuid::Uuid::new_v4().to_string();
    link.send(&ClientFrame::Interrupt { id: id.clone() })
        .await?;
    let raw = match outcome(&mut link, &id).await {
        // A script gets the daemon's text alone.
        Err(Failure::Refused { code, message }) if !screen.json => {
            let message = with_steps(&message);
            return Err(Failure::Refused { code, message }.into());
        }
        other => other?,
    };
    link.close().await;
    screen.show(&raw, "The turn is over, or none was running.")
}

/// Why an interrupt was refused, with [`STEPS`] behind it.
pub(crate) fn with_steps(why: &str) -> String {
    let stop = if why.ends_with('.') { "" } else { "." };
    format!("{why}{stop} {STEPS}")
}

/// With the text for when it is done.
fn reply(request: &PendingRequest, how: How) -> Result<(Reply, &'static str)> {
    Ok(match (how, request) {
        (How::Decision(decision), _) => {
            let done = match decision {
                Decision::Allow => "Allowed.",
                Decision::Deny => "Denied.",
            };
            (Reply::Decision(decision), done)
        }
        (How::Decline, _) => (Reply::Declined, "Declined."),
        (How::Choose(choices), PendingRequest::QuestionRequest(request)) => {
            let questions = &request.questions;
            if choices.len() != questions.len() {
                bail!(
                    "give one answer for each of the {} questions",
                    questions.len()
                );
            }
            let chosen = questions
                .iter()
                .zip(&choices)
                .map(|(q, text)| choice(q, text));
            let Some(chosen) = chosen.collect() else {
                bail!(
                    "give the number of an option, or several as in 1,3 if the question allows it"
                );
            };
            (Reply::Chosen(chosen), "Answered.")
        }
        (How::Choose(_), PendingRequest::PermissionRequest(_)) => {
            bail!("this request is no question. Use `approve` or `deny`")
        }
    })
}

fn pending(ready: &Value) -> Vec<PendingRequest> {
    let Ok(AgentFrame::Ready { pending, .. }) = AgentFrame::deserialize(ready) else {
        return Vec::new();
    };
    let known = pending.into_iter().filter_map(|request| match request {
        Incoming::Known(request) => Some(request),
        Incoming::Unknown(_) => None,
    });
    known.collect()
}

/// What the daemon says to the message with this id, as it came.
async fn outcome(link: &mut Link, id: &str) -> Result<Value, Failure> {
    let answer = async {
        loop {
            let raw: Value = serde_json::from_str(&link.next().await?).unwrap_or_default();
            match Incoming::deserialize(&raw) {
                Ok(Incoming::Known(AgentFrame::Accepted { reference })) if reference == id => {
                    return Ok(raw);
                }
                Ok(Incoming::Known(AgentFrame::Error {
                    code,
                    reference,
                    message,
                })) if reference.as_deref().is_none_or(|reference| reference == id) => {
                    return Err(Failure::Refused { code, message });
                }
                _ => {}
            }
        }
    };
    let what = "the daemon does not answer, so it isn't known what became of this";
    let answer = timeout(TIME, answer).await;
    answer.unwrap_or(Err(Failure::Lost(what)))
}

/// Why a request is not open, from the history of the session.
async fn over(client: &Client, session: &str, id: &str) -> Result<Failure, Failure> {
    let (mut link, ready) = chat::open(client, session, 0).await?;
    let newest = ready["seq"].as_u64().unwrap_or(0);
    let find = async {
        let mut seq = 0;
        while seq < newest {
            let raw: Value = serde_json::from_str(&link.next().await?).unwrap_or_default();
            seq = raw["seq"].as_u64().unwrap_or(seq);
            let Ok(Incoming::Known(frame)) = Incoming::<AgentFrame>::deserialize(&raw) else {
                continue;
            };
            if let Some((_, how)) = render::end(&frame).filter(|(of, _)| *of == id) {
                return Ok(Some(how));
            }
        }
        Ok(None)
    };
    let late = Err(Failure::Lost("the daemon does not send the history"));
    let how = timeout(TIME, find).await.unwrap_or(late)?;
    link.close().await;
    Ok(match how {
        Some(how) => {
            let text = format!("already answered: {how}. This changed nothing");
            Failure::refused(error_code::NOT_PENDING, &text)
        }
        None => Failure::refused(
            "no_such_request",
            "this session has no open request with this id",
        ),
    })
}
