//! The pairing code: what the QR shows, and what can be pasted instead.

use std::net::IpAddr;

use anyhow::{bail, Context, Result};
use base64::engine::general_purpose::URL_SAFE_NO_PAD as B64;
use base64::Engine;

use crate::{Fingerprint, PROTO};

const PREFIX: &str = "jackpilot://pair?";

#[derive(Clone, PartialEq, Eq)]
pub struct PairingCode {
    pub fingerprint: Fingerprint,
    pub secret: [u8; 16],
    pub addrs: Vec<IpAddr>,
    pub port: u16,
    pub pair_port: u16,
    pub name: String,
}

// The secret stays out of debug output.
impl std::fmt::Debug for PairingCode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "PairingCode({:?}, {:?})", self.fingerprint, self.addrs)
    }
}

impl PairingCode {
    pub fn to_uri(&self) -> String {
        let addrs: Vec<String> = self.addrs.iter().map(|a| a.to_string()).collect();
        format!(
            "{PREFIX}v={PROTO}&f={}&s={}&a={}&p={}&q={}&n={}",
            self.fingerprint,
            B64.encode(self.secret),
            addrs.join(","),
            self.port,
            self.pair_port,
            B64.encode(&self.name),
        )
    }

    pub fn parse(uri: &str) -> Result<Self> {
        let query = uri
            .trim()
            .strip_prefix(PREFIX)
            .context("not a Jack Pilot pairing code")?;
        let field = |key: &str| {
            query
                .split('&')
                .filter_map(|kv| kv.split_once('='))
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v)
                .with_context(|| format!("pairing code is missing '{key}'"))
        };
        if field("v")? != PROTO.to_string() {
            bail!("this pairing code needs a different version of Jack Pilot");
        }
        let addrs = field("a")?
            .split(',')
            .map(|a| a.parse().context("bad address in pairing code"))
            .collect::<Result<Vec<IpAddr>>>()?;
        Ok(Self {
            fingerprint: field("f")?.parse()?,
            secret: B64
                .decode(field("s")?)?
                .try_into()
                .ok()
                .context("bad secret length")?,
            addrs,
            port: field("p")?.parse()?,
            pair_port: field("q")?.parse()?,
            name: String::from_utf8(B64.decode(field("n")?)?)?,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trip_and_rejects() {
        let code = PairingCode {
            fingerprint: Fingerprint([7; 32]),
            secret: [9; 16],
            addrs: vec!["10.80.0.10".parse().unwrap(), "fd00::1".parse().unwrap()],
            port: 47600,
            pair_port: 47601,
            name: "Работен Mac & co".into(),
        };
        let uri = code.to_uri();
        assert_eq!(PairingCode::parse(&format!(" {uri}\n")).unwrap(), code);
        assert!(PairingCode::parse("https://example.com").is_err());
        assert!(PairingCode::parse(&uri.replace("v=1", "v=2")).is_err());
        assert!(PairingCode::parse(&uri.replace("&s=", "&x=")).is_err());
        assert!(!format!("{code:?}").contains(&B64.encode([9u8; 16])));
    }
}
