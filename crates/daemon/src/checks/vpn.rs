//! WireGuard. Its macOS app has no `wg`, so the tunnel is known by its address. Other VPNs make `utun`
//! interfaces too, so only an address from the config counts.

use std::collections::BTreeSet;
use std::net::IpAddr;
use std::path::Path;

use super::{About, Check};
use crate::admin::printable;
use crate::net::Present;
use crate::state::{may_listen_on, Listen};

const ABOUT: About = About("vpn", "WireGuard");
const GATEWAY: &str = "the gateway was not checked";

pub(crate) fn vpn(listen: Option<&Listen>, state: &Path, present: Option<&[Present]>) -> Check {
    let Some(listen) = listen else {
        return ABOUT.no_config(state);
    };
    let Some(present) = present else {
        return ABOUT.unknown("See the addresses of this Mac with `ifconfig`.");
    };
    let configured = configured(listen);
    let holds = |addr: &IpAddr| {
        let has = present.iter().filter(|p| p.addr.to_canonical() == *addr);
        has.map(|p| p.interface.as_str()).collect::<Vec<_>>()
    };

    if configured.is_empty() {
        let tunnels: BTreeSet<_> = tunnels(present)
            .iter()
            .map(|p| printable(&p.interface))
            .collect();
        if tunnels.is_empty() {
            return ABOUT.not_needed(format!(
                "No VPN is configured, so only the local network is used; {GATEWAY}."
            ));
        }
        let one_of = if tunnels.len() > 1 { "one of " } else { "" };
        let names = tunnels.into_iter().collect::<Vec<_>>().join(", ");
        return ABOUT.attention(
            format!("Is {one_of}{names} your WireGuard? Other VPNs look the same, and {GATEWAY}."),
            "If it is, add its address to listen.addresses in config.json.",
        );
    }

    let join = |addrs: &[&IpAddr]| {
        let addrs: Vec<_> = addrs.iter().map(ToString::to_string).collect();
        addrs.join(", ")
    };
    let gone: Vec<_> = configured.iter().filter(|a| holds(a).is_empty()).collect();
    if !gone.is_empty() {
        return ABOUT.attention(
            format!(
                "This Mac does not have {} from the config now; {GATEWAY}.",
                join(&gone)
            ),
            "Turn WireGuard on, or correct listen.addresses in config.json.",
        );
    }
    let all: Vec<_> = configured.iter().collect();
    // An address of the local network may stand beside the tunnel's.
    let tunnelled: Vec<_> = all
        .iter()
        .copied()
        .filter(|a| holds(a).iter().any(|i| is_tunnel(i)))
        .collect();
    if !tunnelled.is_empty() {
        ABOUT.ok(format!(
            "A tunnel has the configured address {}; {GATEWAY}.",
            join(&tunnelled)
        ))
    } else {
        ABOUT.attention(
            format!("No tunnel has {} from the config; {GATEWAY}.", join(&all)),
            "If you use WireGuard, put its address into listen.addresses in config.json.",
        )
    }
}

/// The fixed addresses from the config. The loopback address is no VPN.
pub(crate) fn configured(listen: &Listen) -> BTreeSet<IpAddr> {
    let addrs = listen.addresses.iter().map(IpAddr::to_canonical);
    addrs.filter(|addr| !addr.is_loopback()).collect()
}

/// Each tunnel that could be WireGuard, with each of its addresses.
pub(crate) fn tunnels(present: &[Present]) -> Vec<Present> {
    let tunnels = present
        .iter()
        .filter(|p| is_tunnel(&p.interface) && is_private(&p.addr));
    let tunnels = tunnels.map(|p| Present {
        interface: p.interface.clone(),
        addr: p.addr.to_canonical(),
    });
    tunnels.collect()
}

fn is_tunnel(interface: &str) -> bool {
    interface.starts_with("utun")
}

/// An address that a VPN gives out. Every tunnel of macOS has a link-local one, which says nothing.
pub(crate) fn is_private(addr: &IpAddr) -> bool {
    let link_local = match addr.to_canonical() {
        IpAddr::V4(a) => a.is_link_local(),
        IpAddr::V6(a) => a.is_unicast_link_local(),
    };
    may_listen_on(addr) && !addr.is_loopback() && !link_local
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::checks::Outcome;

    fn look(configured: &[&str], present: &[(&str, &str)]) -> Check {
        let listen = Listen {
            interfaces: Vec::new(),
            addresses: configured.iter().map(|a| a.parse().unwrap()).collect(),
        };
        let present: Vec<_> = present
            .iter()
            .map(|(interface, addr)| Present {
                interface: interface.to_string(),
                addr: addr.parse().unwrap(),
            })
            .collect();
        vpn(Some(&listen), Path::new("/"), Some(&present))
    }

    #[test]
    fn doctor_only_a_configured_address_is_taken_for_wireguard() {
        const HOME: (&str, &str) = ("en0", "192.168.0.10");
        const TUNNEL: (&str, &str) = ("utun4", "10.8.0.2");
        let ok = look(&["10.8.0.2"], &[HOME, TUNNEL]);
        assert_eq!(ok.state, Outcome::Ok);
        assert!(ok.text.contains("gateway was not checked"), "{}", ok.text);

        let gone = look(&["10.8.0.2"], &[HOME]);
        assert_eq!(gone.state, Outcome::Attention);
        assert!(gone.text.contains("does not have 10.8.0.2"));
        // One of two is missing.
        let half = look(&["10.8.0.2", "10.9.0.2"], &[TUNNEL]);
        assert_eq!(half.state, Outcome::Attention);

        let asked = look(&[], &[HOME, TUNNEL]);
        assert_eq!(asked.state, Outcome::Attention);
        assert!(asked.text.contains("Is utun4 your WireGuard?"));
        // The loopback address is not one of a VPN.
        let loopback = look(&["127.0.0.1"], &[TUNNEL]);
        assert!(loopback.text.contains("Is utun4 your WireGuard?"));

        let local = [HOME, ("utun0", "fe80::1"), ("utun1", "203.0.113.9")];
        assert_eq!(look(&[], &local).state, Outcome::NotNeeded);

        let elsewhere = look(&["192.168.0.10"], &[HOME]);
        assert_eq!(elsewhere.state, Outcome::Attention);
        assert!(elsewhere.text.starts_with("No tunnel has"));
    }

    #[test]
    fn doctor_names_only_the_addresses_on_a_tunnel() {
        let present = [("en0", "192.168.0.10"), ("utun4", "10.8.0.2")];
        let both = look(&["192.168.0.10", "10.8.0.2"], &present);
        assert_eq!(both.state, Outcome::Ok);
        assert_eq!(
            both.text,
            "A tunnel has the configured address 10.8.0.2; the gateway was not checked."
        );
    }
}
