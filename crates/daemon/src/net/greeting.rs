//! The first message of every connection, as the protocol has it.

use jack_pilot_proto::wire::{error_code, ControlHello};
use jack_pilot_proto::PROTO;

/// The code and the text of an error that takes the place of `ready`.
pub(crate) type Refusal = (&'static str, &'static str);

pub(crate) const NO_HELLO: Refusal = (error_code::BAD_FRAME, "the first message must be a hello");

/// The hello of a session connection has the same fields, and more that the caller looks at.
pub(crate) fn check_hello(hello: &str) -> Result<(), Refusal> {
    match serde_json::from_str(hello) {
        Ok(ControlHello::Hello { proto: PROTO, .. }) => Ok(()),
        Ok(_) => Err((
            error_code::PROTO_MISMATCH,
            "the daemon speaks another protocol version",
        )),
        Err(_) => Err(NO_HELLO),
    }
}
