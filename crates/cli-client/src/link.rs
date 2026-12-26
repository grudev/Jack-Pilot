//! One connection to the daemon: the right key first, then the WebSocket, then messages.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use jack_pilot_proto::MAX_DAEMON_FRAME;
use rustls::pki_types::ServerName;
use rustls::{AlertDescription, ClientConfig};
use serde::Serialize;
use tokio::net::TcpStream;
use tokio::task::JoinSet;
use tokio::time::{sleep, timeout, timeout_at, Instant};
use tokio_rustls::client::TlsStream;
use tokio_rustls::TlsConnector;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{client_async_with_config, WebSocketStream};

use crate::failure::Failure;

/// Addresses that are tried at the same time.
const AT_ONCE: usize = 4;
/// How long an address is alone before the next one is tried too. Most of the time the first one works,
/// and the daemon does not have to turn the others away.
const HEAD_START: Duration = Duration::from_millis(250);
/// For the connection and the TLS handshake with one address.
const ADDRESS_TIME: Duration = Duration::from_secs(8);
/// For the first answer of the daemon, and for a message to leave.
const ANSWER_TIME: Duration = Duration::from_secs(15);
/// The daemon sends a ping every 45 seconds. After this long without anything the connection is dead.
const SILENCE: Duration = Duration::from_secs(120);

pub(crate) struct Link {
    ws: WebSocketStream<TlsStream<TcpStream>>,
    /// When the last message or ping came.
    heard: Instant,
}

impl Link {
    /// Nothing is sent to anybody without the key that `config` wants.
    pub async fn open(
        config: Arc<ClientConfig>,
        addrs: &[IpAddr],
        port: u16,
        path: &str,
    ) -> Result<Self, Failure> {
        let tls = dial(config, addrs, port).await?;
        // The most that the daemon may send, and the library's own limit is another one.
        let limits = WebSocketConfig::default()
            .max_message_size(Some(MAX_DAEMON_FRAME))
            .max_frame_size(Some(MAX_DAEMON_FRAME));
        // The host is only there because the library wants one.
        let request = format!("ws://jack-pilot{path}");
        let opening = client_async_with_config(request, tls, Some(limits));
        let opened = timeout(ANSWER_TIME, opening).await;
        let opened = opened.map_err(|_| Failure::Lost("the daemon does not answer"))?;
        let (ws, _) = opened.map_err(|e| failure(&e))?;
        let heard = Instant::now();
        Ok(Self { ws, heard })
    }

    pub async fn send(&mut self, message: &impl Serialize) -> Result<(), Failure> {
        let text = serde_json::to_string(message).expect("strings and numbers always encode");
        let sent = timeout(ANSWER_TIME, self.ws.send(text.into())).await;
        let sent = sent.map_err(|_| Failure::Lost("the connection is stuck"))?;
        sent.map_err(|e| failure(&e))
    }

    /// The next message, not decoded yet. Nothing gets lost if the caller stops waiting.
    pub async fn next(&mut self) -> Result<String, Failure> {
        loop {
            let next = timeout_at(self.heard + SILENCE, self.ws.next()).await;
            let next = next.map_err(|_| Failure::Lost("the daemon is silent"))?;
            self.heard = Instant::now();
            match next {
                Some(Ok(Message::Text(text))) => return Ok(text.as_str().into()),
                // How the daemon ends the connections of a device that is revoked.
                Some(Ok(Message::Close(Some(frame))))
                    if frame.code == CloseCode::Policy && frame.reason.as_str() == "not paired" =>
                {
                    return Err(Failure::NotPaired);
                }
                Some(Ok(Message::Close(_))) | None => return Err(CLOSED),
                // The library answers pings by itself. No message of the daemon is binary.
                Some(Ok(_)) => {}
                Some(Err(e)) => return Err(failure(&e)),
            }
        }
    }

    /// The same with a time limit, for an answer that somebody waits for.
    pub async fn next_within(&mut self, time: Duration) -> Result<String, Failure> {
        let next = timeout(time, self.next()).await;
        next.unwrap_or(Err(Failure::Lost("the daemon does not answer")))
    }

    pub async fn first(&mut self) -> Result<String, Failure> {
        self.next_within(ANSWER_TIME).await
    }

    /// Says goodbye, which is only polite.
    pub async fn close(mut self) {
        let _ = timeout(Duration::from_secs(1), self.ws.close(None)).await;
    }
}

const CLOSED: Failure = Failure::Lost("the daemon closed the connection");

/// The first address at which somebody holds the right key.
async fn dial(
    config: Arc<ClientConfig>,
    addrs: &[IpAddr],
    port: u16,
) -> Result<TlsStream<TcpStream>, Failure> {
    let mut left = addrs.iter();
    let mut trying = JoinSet::new();
    let mut failed = Failure::Offline;
    loop {
        if trying.len() < AT_ONCE {
            if let Some(addr) = left.next() {
                let connecting = connect(config.clone(), (*addr, port).into());
                trying.spawn(timeout(ADDRESS_TIME, connecting));
            }
        }
        let more = left.len() > 0 && trying.len() < AT_ONCE;
        tokio::select! {
            Some(done) = trying.join_next() => match done {
                Ok(Ok(Ok(tls))) => return Ok(tls),
                Ok(Ok(Err(why @ Failure::WrongKey))) => failed = why,
                _ => {}
            },
            () = sleep(HEAD_START), if more => {}
            else => return Err(failed),
        }
    }
}

async fn connect(
    config: Arc<ClientConfig>,
    addr: SocketAddr,
) -> Result<TlsStream<TcpStream>, Failure> {
    let offline = |_| Failure::Offline;
    let tcp = TcpStream::connect(addr).await.map_err(offline)?;
    // Small messages should leave at once. Without it they are only slower.
    let _ = tcp.set_nodelay(true);
    // Not used for trust, and not sent either.
    let name = ServerName::try_from("jack-pilot").expect("a valid name");
    let tls = TlsConnector::from(config).connect(name, tcp).await;
    tls.map_err(|e| match tls_error(&e) {
        Some(rustls::Error::InvalidCertificate(_)) => Failure::WrongKey,
        // Also when it says that it refuses our key: until the handshake is over, it has not proven to
        // be the daemon, and anybody can say that.
        _ => Failure::Offline,
    })
}

fn tls_error(e: &std::io::Error) -> Option<&rustls::Error> {
    e.get_ref()?.downcast_ref()
}

/// What the daemon says to a key that it does not know. In TLS 1.3 the client is done with the handshake
/// before the daemon has looked at its key, so this comes with the first read. It only counts there,
/// where the daemon has proven its own key.
fn is_unknown_key(e: &rustls::Error) -> bool {
    *e == rustls::Error::AlertReceived(AlertDescription::AccessDenied)
}

fn failure(e: &WsError) -> Failure {
    match e {
        WsError::Io(e) if tls_error(e).is_some_and(is_unknown_key) => Failure::NotPaired,
        WsError::Http(_) => Failure::refused("http", "the daemon refused the connection"),
        WsError::Capacity(_) => Failure::Lost("the daemon sent a message that is too large"),
        _ => CLOSED,
    }
}

#[cfg(test)]
mod tests {
    use std::net::{Ipv4Addr, Ipv6Addr};

    use jack_pilot_proto::tls::{client_config, server_config};
    use jack_pilot_proto::Identity;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;
    use tokio_rustls::TlsAcceptor;

    use super::*;

    /// The same port on two addresses of this machine.
    async fn two_doors() -> (TcpListener, TcpListener, u16) {
        loop {
            let one = TcpListener::bind((Ipv6Addr::LOCALHOST, 0)).await.unwrap();
            let port = one.local_addr().unwrap().port();
            // Somebody else can have it there.
            if let Ok(two) = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await {
                return (one, two, port);
            }
        }
    }

    /// Takes any device, and returns the first thing that one of them says. Nobody says anything to a
    /// stranger, and then this never ends.
    async fn hears(listener: TcpListener, identity: Identity) -> u8 {
        let tls = TlsAcceptor::from(server_config(&identity, |_| true).unwrap());
        loop {
            let (tcp, _) = listener.accept().await.unwrap();
            if let Ok(mut tls) = tls.accept(tcp).await {
                if let Ok(byte) = tls.read_u8().await {
                    return byte;
                }
            }
        }
    }

    /// Answers with what a daemon sends to an unknown key, but without any key of its own.
    async fn refuses(listener: TcpListener) {
        loop {
            let (mut tcp, _) = listener.accept().await.unwrap();
            let _ = tcp.read(&mut [0; 4096]).await;
            // A fatal alert, "access denied".
            let _ = tcp.write_all(&[21, 3, 3, 0, 2, 2, 49]).await;
            let _ = tcp.shutdown().await;
        }
    }

    #[tokio::test]
    async fn client_believes_a_refusal_only_from_the_right_key() {
        let [phone, daemon] = [(); 2].map(|()| Identity::generate().unwrap());
        let config = client_config(&phone, daemon.fingerprint).unwrap();
        let (one, two, port) = two_doors().await;
        let stranger = tokio::spawn(refuses(one));
        let addrs = [Ipv6Addr::LOCALHOST.into(), Ipv4Addr::LOCALHOST.into()];
        let only_first = Link::open(config.clone(), &addrs[..1], port, "/control").await;
        assert_eq!(only_first.err(), Some(Failure::Offline));

        let daemon = tokio::spawn(hears(two, daemon));
        let opening =
            tokio::spawn(async move { Link::open(config, &addrs, port, "/control").await });
        let heard = timeout(Duration::from_secs(60), daemon).await;
        assert_eq!(heard.unwrap().unwrap(), b'G', "the start of the request");
        opening.abort();
        stranger.abort();
    }

    #[tokio::test]
    async fn client_takes_the_address_with_the_right_key() {
        let [phone, daemon, stranger] = [(); 3].map(|()| Identity::generate().unwrap());
        let config = client_config(&phone, daemon.fingerprint).unwrap();
        let (one, two, port) = two_doors().await;
        let stranger = tokio::spawn(hears(one, stranger));
        let addrs = [Ipv6Addr::LOCALHOST.into(), Ipv4Addr::LOCALHOST.into()];

        let only_first = Link::open(config.clone(), &addrs[..1], port, "/control").await;
        assert_eq!(only_first.err(), Some(Failure::WrongKey));

        let daemon = tokio::spawn(hears(two, daemon));
        let opening =
            tokio::spawn(async move { Link::open(config, &addrs, port, "/control").await });
        let heard = timeout(Duration::from_secs(60), daemon).await;
        assert_eq!(heard.unwrap().unwrap(), b'G', "the start of the request");
        assert!(!stranger.is_finished(), "something was sent to a stranger");
        opening.abort();
    }
}
