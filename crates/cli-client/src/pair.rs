//! Pairing with the code that `jack-pilot pair` shows on the Mac.
//!
//! The code says which key the daemon has. The TLS handshake fails for any other, before this side sends
//! anything of its own, so the secret only ever goes to the machine that made it.

use std::io::{self, BufRead, IsTerminal, Read, Write};
use std::net::IpAddr;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, ensure, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use base64::Engine;
use jack_pilot_proto::tls::client_config;
use jack_pilot_proto::wire::{path, Incoming, PairReply, PairRequest};
use jack_pilot_proto::{PairingCode, PROTO};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::failure::Failure;
use crate::folder::{is_private, Daemon, Folder};
use crate::link::Link;
use crate::screen::{printable, Screen};

/// Far more than a code with many addresses needs.
const MAX_CODE: u64 = 4 << 10;
/// The question on the Mac ends after a minute.
const PERSON_TIME: Duration = Duration::from_secs(90);

pub(crate) async fn run(
    screen: Screen,
    dir: &Path,
    code: Option<String>,
    name: Option<String>,
) -> Result<()> {
    let code = match code {
        Some(code) => code,
        None => ask_code()?,
    };
    // Without the reason, which can quote a part of the secret.
    let Ok(code) = PairingCode::parse(&code) else {
        bail!(
            "this is not a pairing code for this version of Jack Pilot. Copy all of the text that \
             `jack-pilot pair` shows, from `jackpilot://` on"
        );
    };
    let addrs: Vec<IpAddr> = code
        .addrs
        .iter()
        .filter(|a| is_private(a))
        .copied()
        .collect();
    ensure!(!addrs.is_empty(), "the pairing code has no private address");
    let folder = Folder::open_or_create(dir)?;
    let identity = folder.identity()?;
    let ours = identity.fingerprint;
    let key = json!({ "client": "key", "fingerprint": ours, "short": ours.short() });
    screen.show(
        &key,
        &format!("The key of this device is {}.", ours.short()),
    )?;

    let tls = client_config(&identity, code.fingerprint)?;
    let mut link = match Link::open(tls, &addrs, code.pair_port, path::PAIR).await {
        // The daemon takes any key here, so this one says nothing about pairing.
        Err(Failure::NotPaired) => bail!("the daemon refused the connection"),
        link => link?,
    };
    let request = PairRequest {
        proto: PROTO,
        secret: URL_SAFE_NO_PAD.encode(code.secret),
        device_name: name.unwrap_or_else(this_machine),
    };
    link.send(&request).await?;

    let mut text = link.first().await?;
    let daemon_name = loop {
        let raw: Value = serde_json::from_str(&text).context("the daemon sent no JSON")?;
        match Incoming::deserialize(&raw).context("the daemon sent a message that is not valid")? {
            Incoming::Known(PairReply::Confirming) => screen.show(
                &raw,
                &format!(
                    "Now answer the question on the Mac. It must show the same key, {}.",
                    ours.short()
                ),
            )?,
            Incoming::Known(PairReply::Paired { daemon_name }) => {
                screen.show(&raw, &format!("Paired with {}.", printable(&daemon_name)))?;
                break daemon_name;
            }
            Incoming::Known(PairReply::Refused { reason }) => {
                return Err(Failure::refused("refused", &format!("not paired: {reason}")).into());
            }
            _ => {}
        }
        // If the answer gets lost, a person may have said yes all the same.
        text = link.next_within(PERSON_TIME).await.context(
            "the answer of the Mac did not arrive. If it says that this device is paired, use a new \
             code here once more; it will not ask again",
        )?;
    };
    folder.set_daemon(&Daemon {
        name: daemon_name,
        fingerprint: code.fingerprint,
        port: code.port,
        first_addrs: addrs,
        addrs: Vec::new(),
    })
}

/// From standard input, where no other program can see it.
fn ask_code() -> Result<String> {
    let input = io::stdin().lock();
    if input.is_terminal() {
        let mut out = io::stderr();
        let _ = write!(out, "Paste the pairing code: ").and_then(|()| out.flush());
    }
    let mut code = String::new();
    let read = input.take(MAX_CODE).read_line(&mut code);
    read.context("cannot read the pairing code")?;
    Ok(code)
}

/// The name of this machine, for the question on the Mac.
fn this_machine() -> String {
    let mut name = [0u8; 256];
    // SAFETY: the buffer is valid for this length, which leaves the last byte zero.
    let result = unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len() - 1) };
    let end = name.iter().position(|b| *b == 0).unwrap_or(0);
    let name = String::from_utf8_lossy(&name[..end]);
    let name: String = name
        .split('.')
        .next()
        .unwrap_or_default()
        .chars()
        .take(50)
        .collect();
    match result {
        0 if !name.is_empty() => format!("{name} (terminal)"),
        _ => "terminal".into(),
    }
}
