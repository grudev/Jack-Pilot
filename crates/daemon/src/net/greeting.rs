//! The first message of every connection, as the protocol has it.

use jack_pilot_proto::wire::{error_code, ControlHello};
use jack_pilot_proto::PROTO;
use serde::Deserialize;

/// The code and the text of an error that takes the place of `ready`.
pub(crate) type Refusal = (&'static str, &'static str);

pub(crate) const NO_HELLO: Refusal = (error_code::BAD_FRAME, "the first message must be a hello");

/// What a hello has in every version and on every connection. The caller looks at the rest.
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Greeting {
    Hello {
        proto: u8,
        #[serde(rename = "client")]
        _client: String,
    },
}

pub(crate) fn check_hello(hello: &str) -> Result<(), Refusal> {
    match serde_json::from_str(hello) {
        Ok(Greeting::Hello { proto: PROTO, .. }) => Ok(()),
        Ok(_) => Err((
            error_code::PROTO_MISMATCH,
            "the daemon speaks another protocol version",
        )),
        Err(_) => Err(NO_HELLO),
    }
}

/// The last event that a client on a control connection has, if it names one.
pub(crate) fn last_event(hello: &str) -> Result<Option<u64>, Refusal> {
    // The fields that mean the same in every version come first.
    check_hello(hello)?;
    match serde_json::from_str(hello) {
        Ok(ControlHello::Hello { last_event, .. }) => Ok(last_event),
        Err(_) => Err(NO_HELLO),
    }
}
