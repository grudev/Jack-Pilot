//! The control connection: one request at a time, and what comes by itself: the tests of the setup, which
//! session wants to be looked at, and which other device was paired.

use std::collections::VecDeque;
use std::time::Duration;

use jack_pilot_proto::wire::{
    error_code, path, ControlEvent, ControlHello, ControlLink, ControlMessage, ControlOp,
    ControlRequest, ControlResult, Incoming,
};
use jack_pilot_proto::PROTO;
use serde::Deserialize;
use serde_json::Value;

use crate::client::{Client, NAME};
use crate::failure::Failure;
use crate::link::Link;

/// A start or a stop of Jack can take many seconds.
const REPLY_TIME: Duration = Duration::from_secs(120);

pub(crate) struct Control<'a> {
    client: &'a Client,
    link: Link,
    last_id: u64,
    /// Those that came while a request was waiting for its answer, decoded and as they came.
    news: VecDeque<(ControlEvent, Value)>,
}

impl<'a> Control<'a> {
    pub async fn open(client: &'a Client) -> Result<Self, Failure> {
        let mut link = client.link(path::CONTROL).await?;
        let hello = ControlHello::Hello {
            proto: PROTO,
            client: NAME.into(),
            // It keeps none, and shows only what happens while it is there.
            last_event: None,
        };
        link.send(&hello).await?;
        loop {
            match read(&link.first().await?).1 {
                Ok(Incoming::Known(ControlMessage::Link(ControlLink::Ready { .. }))) => break,
                Ok(Incoming::Known(ControlMessage::Link(ControlLink::Error { code, message }))) => {
                    return Err(Failure::Refused { code, message });
                }
                _ => {}
            }
        }
        Ok(Self {
            client,
            link,
            last_id: 0,
            news: VecDeque::new(),
        })
    }

    /// Waits for the next test, the next session that wants to be looked at, or the next pairing of another
    /// device, for as long as the connection lasts. Returns it decoded and as it came.
    pub async fn next_event(&mut self) -> Result<(ControlEvent, Value), Failure> {
        loop {
            if let Some(event) = self.news.pop_front() {
                return Ok(event);
            }
            let (raw, message) = read(&self.link.next().await?);
            if let Ok(Incoming::Known(ControlMessage::Event(event))) = message {
                self.take(event, raw);
            }
        }
    }

    fn take(&mut self, event: ControlEvent, raw: Value) {
        match event {
            ControlEvent::Addresses { addrs } => {
                // Only for the next time, so it is no reason to fail now.
                let folder = &self.client.folder;
                let _ = folder.set_addresses(self.client.daemon(), &addrs);
            }
            ControlEvent::TestMessage { .. }
            | ControlEvent::TestNotification { .. }
            | ControlEvent::Attention(_)
            | ControlEvent::DevicePaired { .. } => self.news.push_back((event, raw)),
        }
    }

    /// Returns the answer decoded and as it came. An error of the daemon is a [`Failure::Refused`], and
    /// so is a kind of answer that this client does not know.
    pub async fn ask(&mut self, op: ControlOp) -> Result<(ControlResult, Value), Failure> {
        self.last_id += 1;
        let id = self.last_id;
        self.link.send(&ControlRequest { id, op }).await?;
        let answer = async {
            loop {
                let (raw, message) = read(&self.link.next().await?);
                let Ok(message) = message else {
                    // A reply that is not valid is still the only one that will come.
                    if raw.get("result").is_some() && raw["id"] == id {
                        let what = "the daemon gave an answer that is not valid";
                        return Err(Failure::refused(error_code::BAD_FRAME, what));
                    }
                    continue;
                };
                if message.unknown_id() == Some(id) {
                    let what = "the daemon gave an answer that this client does not know";
                    return Err(Failure::refused("unknown_result", what));
                }
                match message {
                    Incoming::Known(ControlMessage::Reply(reply)) if reply.id == id => {
                        return match reply.result {
                            ControlResult::Error { code, message } => {
                                Err(Failure::Refused { code, message })
                            }
                            result => Ok((result, raw)),
                        };
                    }
                    Incoming::Known(ControlMessage::Event(event)) => self.take(event, raw),
                    // The daemon could not read the `id`, and there is only this one request.
                    Incoming::Known(ControlMessage::Link(ControlLink::Error { code, message })) => {
                        return Err(Failure::Refused { code, message });
                    }
                    _ => {}
                }
            }
        };
        let answer = tokio::time::timeout(REPLY_TIME, answer).await;
        answer.unwrap_or(Err(Failure::Lost("the daemon does not answer the request")))
    }

    pub async fn close(self) {
        self.link.close().await;
    }
}

/// The message as it came, and decoded.
fn read(text: &str) -> (Value, serde_json::Result<Incoming<ControlMessage>>) {
    let raw: Value = serde_json::from_str(text).unwrap_or_default();
    let message = Incoming::deserialize(&raw);
    (raw, message)
}
