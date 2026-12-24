//! The server itself, apart from the command line so that the tests can run it too.

use std::fs::File;
use std::io::Write;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context, Result};
use futures_util::{SinkExt, StreamExt};
use jack_pilot_proto::tls::server_config;
use jack_pilot_proto::wire::AgentFrame;
use jack_pilot_proto::{Fingerprint, Identity, MAX_CLIENT_FRAME};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinSet;
use tokio::time::{sleep, sleep_until, timeout, Instant};
use tokio_rustls::server::TlsStream;
use tokio_rustls::TlsAcceptor;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, WebSocketConfig};
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{accept_async_with_config, WebSocketStream};

const EVENT: &str = r#"{"type":"spike_event"}"#;

pub struct Options {
    pub allow: Vec<Fingerprint>,
    /// Send each client one event this long after it connects.
    pub notify_after: Option<Duration>,
    /// For the TLS handshake, and again for the WebSocket one.
    pub handshake_limit: Duration,
    /// A connected client that sends nothing for this long, not even a ping, counts as a gap.
    pub gap_after: Duration,
    pub log: Option<File>,
    /// Shows a line to the person running the server.
    pub say: Box<dyn Fn(&str) + Send + Sync>,
}

/// Parses an address to listen on. Refuses public ones, and those that mean "all interfaces".
pub fn listen_addr(s: &str) -> Result<IpAddr> {
    let ip = s.parse().context("not an IP address")?;
    refuse_exposed(ip)?;
    Ok(ip)
}

fn refuse_exposed(ip: IpAddr) -> Result<()> {
    // Canonical, because ::ffff:0.0.0.0 is 0.0.0.0 in another form.
    if ip.to_canonical().is_unspecified() {
        bail!("{ip} means every network interface; give the address of one");
    }
    if is_public(ip) {
        bail!("{ip} is a public address; give a private, VPN or loopback one");
    }
    Ok(())
}

/// Anything not known to be private counts as public.
fn is_public(ip: IpAddr) -> bool {
    match ip.to_canonical() {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            // 100.64.0.0/10 is carrier-grade NAT, which some VPNs use.
            let shared = a == 100 && (64..128).contains(&b);
            !(ip.is_loopback() || ip.is_private() || ip.is_link_local() || shared)
        }
        IpAddr::V6(ip) => !(ip.is_loopback() || ip.is_unique_local() || ip.is_unicast_link_local()),
    }
}

pub async fn bind(addrs: &[IpAddr], port: u16) -> Result<Vec<TcpListener>> {
    addrs.iter().try_for_each(|ip| refuse_exposed(*ip))?;
    let mut listeners = Vec::new();
    for ip in addrs {
        let addr = SocketAddr::new(*ip, port);
        let listener = TcpListener::bind(addr).await;
        listeners.push(listener.with_context(|| format!("cannot listen on {addr}"))?);
    }
    Ok(listeners)
}

/// Runs until the process ends.
pub async fn serve(listeners: Vec<TcpListener>, id: &Identity, options: Options) -> Result<()> {
    let journal = Arc::new(Journal {
        log: options.log.map(Mutex::new),
        say: options.say,
    });
    let (allow, refusals) = (options.allow, journal.clone());
    let tls = server_config(id, move |f| {
        let known = allow.contains(f);
        if !known {
            refusals.event(&format!("refused client={}", f.short()));
            (refusals.say)(&format!(
                "to let this client in, first compare this with the fingerprint shown on the device: --allow {f}"
            ));
        }
        known
    })?;
    let server = Arc::new(Server {
        tls: tls.into(),
        journal,
        notify_after: options.notify_after,
        handshake_limit: options.handshake_limit,
        gap_after: options.gap_after,
    });

    let mut tasks = JoinSet::new();
    for listener in listeners {
        tasks.spawn(server.clone().accept_all(listener));
    }
    while let Some(ended) = tasks.join_next().await {
        ended?;
    }
    Ok(())
}

/// Where events go: the screen, and the log file if there is one. The file gets times, events and
/// short fingerprints; never message contents.
struct Journal {
    log: Option<Mutex<File>>,
    say: Box<dyn Fn(&str) + Send + Sync>,
}

impl Journal {
    fn event(&self, event: &str) {
        let line = format!("{} {event}", now_ms());
        (self.say)(&line);
        if let Some(log) = &self.log {
            if let Err(e) = writeln!(log.lock().unwrap(), "{line}") {
                (self.say)(&format!("cannot write the log: {e}"));
            }
        }
    }
}

struct Server {
    tls: TlsAcceptor,
    journal: Arc<Journal>,
    notify_after: Option<Duration>,
    handshake_limit: Duration,
    gap_after: Duration,
}

impl Server {
    async fn accept_all(self: Arc<Self>, listener: TcpListener) {
        loop {
            match listener.accept().await {
                // Each in its own task, so a slow client holds up nobody else.
                Ok((tcp, _)) => drop(tokio::spawn(self.clone().client(tcp))),
                Err(e) => {
                    (self.journal.say)(&format!("cannot accept a connection: {e}"));
                    // Running out of file descriptors would otherwise spin here.
                    sleep(Duration::from_millis(100)).await;
                }
            }
        }
    }

    async fn client(self: Arc<Self>, tcp: TcpStream) {
        // Small messages should leave at once. Without it they are only slower.
        let _ = tcp.set_nodelay(true);
        let tls = match timeout(self.handshake_limit, self.tls.accept(tcp)).await {
            Ok(Ok(tls)) => tls,
            Ok(Err(e)) => return self.failed("tls_failed", &e.to_string()),
            Err(_) => return self.journal.event("tls_timeout"),
        };
        let Some(Ok(fingerprint)) = tls
            .get_ref()
            .1
            .peer_certificates()
            .and_then(|certs| certs.first())
            .map(Fingerprint::of_cert)
        else {
            return self.failed("tls_failed", "no client certificate");
        };
        let client = format!("client={}", fingerprint.short());

        // The size in a frame's header is checked against this before any of its data is read.
        let limits = WebSocketConfig::default()
            .max_message_size(Some(MAX_CLIENT_FRAME))
            .max_frame_size(Some(MAX_CLIENT_FRAME));
        let upgrade = accept_async_with_config(tls, Some(limits));
        let mut ws = match timeout(self.handshake_limit, upgrade).await {
            Ok(Ok(ws)) => ws,
            Ok(Err(e)) => return self.failed(&format!("ws_failed {client}"), &e.to_string()),
            Err(_) => return self.journal.event(&format!("ws_timeout {client}")),
        };

        self.journal.event(&format!("connect {client}"));
        let start = Instant::now();
        let end = match self.talk(&mut ws, &client).await {
            Ok(()) => "closed",
            Err(WsError::Capacity(_)) => {
                let close = CloseFrame {
                    code: CloseCode::Size,
                    reason: "message too large".into(),
                };
                // Best effort: the client may be gone, or not reading.
                let _ = timeout(self.handshake_limit, ws.close(Some(close))).await;
                "too_large"
            }
            Err(_) => "lost",
        };
        let after = start.elapsed().as_secs_f32();
        self.journal.event(&format!(
            "disconnect {client} reason={end} after={after:.1}s"
        ));
    }

    /// Returns when the client closes the connection properly.
    async fn talk(
        &self,
        ws: &mut WebSocketStream<TlsStream<TcpStream>>,
        client: &str,
    ) -> Result<(), WsError> {
        let mut heard = Instant::now();
        let mut in_gap = false;
        let mut notify_at = self.notify_after.map(|d| heard + d);
        let mut seq = 0;
        loop {
            let message = tokio::select! {
                message = ws.next() => message,
                () = sleep_until(heard + self.gap_after), if !in_gap => {
                    // Logged now and not only at its end, which may never come.
                    in_gap = true;
                    self.journal.event(&format!("gap_start {client}"));
                    continue;
                }
                () = sleep_until(notify_at.unwrap_or(heard)), if notify_at.is_some() => {
                    notify_at = None;
                    ws.send(EVENT.into()).await?;
                    self.journal.event(&format!("event_sent {client}"));
                    continue;
                }
            };
            if std::mem::take(&mut in_gap) {
                let silent = heard.elapsed().as_secs_f32();
                self.journal
                    .event(&format!("gap_end {client} silent={silent:.1}s"));
            }
            heard = Instant::now();
            match message.transpose()? {
                Some(Message::Text(text)) => {
                    seq += 1;
                    let echo = AgentFrame::Frame {
                        seq,
                        ts: now_ms(),
                        author: None,
                        msg: text.as_str().into(),
                    };
                    let echo = serde_json::to_string(&echo).expect("a frame is valid JSON");
                    ws.send(echo.into()).await?;
                }
                // The library answers pings and closes by itself.
                Some(Message::Ping(_)) => self.journal.event(&format!("ping {client}")),
                Some(_) => {}
                None => return Ok(()),
            }
        }
    }

    /// The reason goes to the screen only.
    fn failed(&self, event: &str, reason: &str) {
        self.journal.event(event);
        (self.journal.say)(&format!("  {reason}"));
    }
}

/// Milliseconds since the Unix epoch.
fn now_ms() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_millis() as u64)
}
