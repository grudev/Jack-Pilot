//! The start of every connection, as the protocol has it. Until the daemon has sessions, this is all it
//! says.

use std::net::SocketAddr;

use jack_pilot_proto::wire::{error_code, AgentFrame, ControlEvent, ControlHello, ControlLink};
use jack_pilot_proto::PROTO;
use serde::Serialize;
use tokio::sync::watch;

use super::conn::{Connection, Outgoing, Path, SendError};

/// Answers the hello. A control connection then gets the addresses, now and whenever they change. No
/// session exists yet, and a session connection is told so.
pub async fn greet(mut connection: Connection) {
    let Some(hello) = connection.incoming.next().await else {
        return;
    };
    // The hello of a session connection has the same fields, and more that do not matter here.
    let problem = match serde_json::from_str(&hello) {
        Ok(ControlHello::Hello { proto: PROTO, .. }) => None,
        Ok(_) => Some((
            error_code::PROTO_MISMATCH,
            "the daemon speaks another protocol version",
        )),
        Err(_) => Some((error_code::BAD_FRAME, "the first message must be a hello")),
    };
    // An error means that the client is gone, and then there is nothing left to do.
    let _ = match (connection.path.clone(), problem) {
        (Path::Control, None) => control(connection).await,
        (Path::Control, Some((code, message))) => {
            let error = ControlLink::Error {
                code: code.into(),
                message: message.into(),
            };
            send(&connection.outgoing, &error).await
        }
        (Path::Session(_), problem) => {
            let none = (error_code::NO_SUCH_SESSION, "there is no such session");
            let (code, message) = problem.unwrap_or(none);
            let error = AgentFrame::Error {
                code: code.into(),
                reference: None,
                message: message.into(),
            };
            send(&connection.outgoing, &error).await
        }
    };
}

async fn control(mut connection: Connection) -> Result<(), SendError> {
    let to_client = &connection.outgoing;
    send(to_client, &ControlLink::Ready { proto: PROTO }).await?;
    send_addresses(to_client, &mut connection.listening).await?;
    loop {
        tokio::select! {
            message = connection.incoming.next() => if message.is_none() {
                return Ok(());
            },
            Ok(()) = connection.listening.changed() => {
                // For a moment between two networks there is no address. A phone must not forget the
                // old ones for that.
                if !connection.listening.borrow().is_empty() {
                    send_addresses(to_client, &mut connection.listening).await?;
                }
            }
        }
    }
}

async fn send_addresses(
    to_client: &Outgoing,
    listening: &mut watch::Receiver<Vec<SocketAddr>>,
) -> Result<(), SendError> {
    let addrs = listening.borrow_and_update().clone();
    let event = ControlEvent::Addresses {
        addrs: addrs.iter().map(SocketAddr::ip).collect(),
    };
    send(to_client, &event).await
}

async fn send(to_client: &Outgoing, message: &impl Serialize) -> Result<(), SendError> {
    let text = serde_json::to_string(message).expect("strings and numbers always encode");
    to_client.send(text).await
}
