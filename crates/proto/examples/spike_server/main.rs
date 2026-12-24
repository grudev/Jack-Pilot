//! A test tool, not part of Jack Pilot: it gives the phone app a server to talk to until the daemon
//! can do it, and will then be removed. There is no pairing. The code it prints has the usual form,
//! but the secret in it is a dummy; the only way in is `--allow` with the phone's fingerprint.
//!
//! ```text
//! cargo run -p jack-pilot-proto --example spike_server -- \
//!     --listen <ip> --state /tmp/spike --log /tmp/spike.log --allow <fingerprint>
//! ```

mod server;

use std::fs::{File, OpenOptions};
use std::io::IsTerminal;
use std::net::IpAddr;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{Context, Result};
use clap::Parser;
use jack_pilot_proto::{Fingerprint, Identity, PairingCode};
use qrcode::render::unicode::Dense1x2;
use qrcode::QrCode;

/// Test server for the phone app: mutual TLS, then a WebSocket that echoes text.
#[derive(Parser)]
struct Args {
    /// Address to listen on; not a public one. Repeat it for more than one.
    #[arg(long, required = true, value_name = "IP", value_parser = server::listen_addr)]
    listen: Vec<IpAddr>,
    #[arg(long, default_value_t = 47600, value_parser = clap::value_parser!(u16).range(1..))]
    port: u16,
    /// Full fingerprint of a client to let in. Repeat it for more than one.
    // A fingerprint is base64url, so it can start with a hyphen.
    #[arg(long, value_name = "FINGERPRINT", allow_hyphen_values = true)]
    allow: Vec<Fingerprint>,
    /// Folder for this server's own key.
    #[arg(long, value_name = "DIR")]
    state: PathBuf,
    /// Send each client one event this long after it connects.
    #[arg(long, value_name = "SECONDS")]
    notify_after: Option<u32>,
    /// Append connects, disconnects, pings and gaps to this file.
    #[arg(long, value_name = "FILE")]
    log: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let log = args.log.as_deref().map(open_log).transpose()?;
    let id = Identity::load_or_create(&args.state)?;
    let listeners = server::bind(&args.listen, args.port).await?;
    let options = server::Options {
        allow: args.allow,
        notify_after: args.notify_after.map(|s| Duration::from_secs(s.into())),
        handshake_limit: Duration::from_secs(10),
        gap_after: Duration::from_secs(45),
        log,
        say: Box::new(|line| println!("{line}")),
    };

    let code = PairingCode {
        fingerprint: id.fingerprint,
        secret: [0; 16],
        addrs: args.listen,
        port: args.port,
        // Nothing listens there.
        pair_port: args.port.saturating_add(1),
        name: "spike server".into(),
    }
    .to_uri();
    println!("fingerprint: {}", id.fingerprint);
    println!("code: {code}");
    println!("{}", qr(&code)?);

    server::serve(listeners, &id, options).await
}

fn open_log(path: &Path) -> Result<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
        .with_context(|| format!("cannot open {}", path.display()))
}

fn qr(text: &str) -> Result<String> {
    let image = QrCode::new(text)
        .map_err(anyhow::Error::msg)?
        .render::<Dense1x2>()
        .build();
    if !std::io::stdout().is_terminal() {
        return Ok(image);
    }
    // Fixed black on white: with the colours of a dark terminal, many scanners cannot read it.
    let lines = image
        .lines()
        .map(|l| format!("\x1b[38;5;16;48;5;231m{l}\x1b[0m"));
    Ok(lines.collect::<Vec<_>>().join("\n"))
}
