//! Sends one encrypted push to a phone, to try out an ntfy server.
//!
//! The token and the subscription are read from files, because other programs can see a command line:
//!
//! ```text
//! cargo run -p jack-pilot --example push_send -- --origin https://ntfy.example.internal \
//!     --token-file token.txt --subscription phone.json
//! ```
//!
//! `phone.json` is what the app got from UnifiedPush: `{"endpoint": "...", "p256dh": "...", "auth": "..."}`.

use std::io::Read;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result};
use clap::Parser;
use jack_pilot::push::{Server, Subscription};
use serde::Deserialize;

#[derive(Parser)]
struct Args {
    /// Scheme, host and port of the ntfy server.
    #[arg(long)]
    origin: String,
    /// File with the ntfy access token, or - for standard input.
    #[arg(long)]
    token_file: PathBuf,
    /// JSON file with the phone's endpoint and keys.
    #[arg(long)]
    subscription: PathBuf,
    /// PEM file with the authority that signed the server's certificate. Default: the ones this
    /// machine trusts.
    #[arg(long)]
    ca_file: Option<PathBuf>,
    /// Other programs can see this one, so put nothing secret in it.
    #[arg(long, default_value = "Hello from the Mac")]
    message: String,
}

#[derive(Deserialize)]
struct Phone {
    endpoint: String,
    p256dh: String,
    auth: String,
}

#[tokio::main]
async fn main() -> Result<()> {
    let args = Args::parse();
    let token = read_token(&args.token_file)?;
    let phone = std::fs::read_to_string(&args.subscription)
        .with_context(|| format!("could not read {}", args.subscription.display()))?;
    // Without the cause, which can quote the file.
    let phone: Phone = serde_json::from_str(&phone)
        .ok()
        .with_context(|| format!("{} is not a subscription", args.subscription.display()))?;

    let server = Server::new(&args.origin, token.trim(), args.ca_file.as_deref())?;
    let phone = Subscription::new(phone.endpoint, &phone.p256dh, &phone.auth)?;
    server.send(&phone, args.message.as_bytes()).await?;
    println!("The server took the message.");
    Ok(())
}

fn read_token(path: &Path) -> Result<String> {
    let mut token = String::new();
    if path == Path::new("-") {
        std::io::stdin().read_to_string(&mut token)
    } else {
        std::fs::File::open(path).and_then(|mut file| file.read_to_string(&mut token))
    }
    .with_context(|| format!("could not read the token from {}", path.display()))?;
    Ok(token)
}
