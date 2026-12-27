//! WireGuard: finds the tunnel and lets the daemon listen on its address. It makes no keys and no peers, and it
//! starts no VPN.
//!
//! Nothing on the Mac says which tunnel is WireGuard: its macOS app has no `wg`, and other VPNs make `utun`
//! interfaces too. So the person says it.

use std::net::IpAddr;
use std::process::Command;
use std::time::Duration;

use anyhow::{ensure, Context, Result};

use super::{config, tell, Change, Found, Place, Plan, Step, Thing, Undo, Value};
use crate::checks::{configured, is_private, tunnels};
use crate::net::Present;
use crate::state::{self, Config};

/// The start of the name in the record, before the address. It stays the same from version to version.
const LISTEN_ON: &str = "listen on ";
/// For `ping` as a whole, which gets less itself.
const PING_TIME: Duration = Duration::from_secs(10);

pub struct WireGuard;

impl Step for WireGuard {
    fn id(&self) -> &'static str {
        "wireguard"
    }

    fn title(&self) -> &'static str {
        "WireGuard"
    }

    fn check(&mut self, place: &mut Place) -> Result<Found> {
        let config = state::peek_config(&place.folders.state)?;
        let tunnels = tunnels(&place.addresses()?);
        let configured = configured(&config.listen);
        let Some(tunnel) = tunnels.iter().find(|t| configured.contains(&t.addr)) else {
            return Ok(Found::ToDo);
        };
        Ok(Found::AlreadyRight(format!(
            "{} has {}, and config.json tells the daemon to listen on it.",
            tunnel.interface, tunnel.addr
        )))
    }

    fn explain(&self) -> String {
        "Through WireGuard, your phone reaches this Mac also from outside the local network. This step finds \
         the tunnel and saves its address, so that the daemon listens on it. It makes no VPN keys and no \
         peers, and it starts no VPN."
            .into()
    }

    fn plan(&mut self, place: &mut Place) -> Result<Plan> {
        let config = state::peek_config(&place.folders.state)?;
        let present = place.addresses()?;
        let mut tunnels = tunnels(&present);
        // Those that probably are not WireGuard come last.
        tunnels.sort_by_key(|t| is_shared(&t.addr));
        let local = local_network(&config, &present);

        let here = |addr: &IpAddr| present.iter().any(|p| is_same(&p.addr, addr));
        let off: Vec<_> = configured(&config.listen)
            .iter()
            .filter(|addr| !here(addr))
            .map(ToString::to_string)
            .collect();
        let off = (!off.is_empty()).then(|| {
            format!(
                "This Mac does not have {} from config.json now. Whether that belongs to a tunnel or to the \
                 local network, the setup can't tell, so it stays in config.json. If it is from your \
                 WireGuard, turn WireGuard on, and the daemon listens there. If it is out of date, take it \
                 out of listen.addresses.",
                off.join(", ")
            )
        });
        if let Some(off) = &off {
            // The administrator may have given out a new address. One that is probably of another VPN is no
            // reason to ask.
            tunnels.retain(|t| !is_shared(&t.addr));
            if tunnels.is_empty() {
                return Ok(Plan::Skip(format!("{off} {local}")));
            }
            tell(place, off)?;
        }

        let Some(tunnel) = choose(place, tunnels)? else {
            // Whoever may have a tunnel that is off needs no other one from the administrator.
            if let Some(off) = off {
                return Ok(Plan::Skip(format!("{off} {local}")));
            }
            tell(place, &what_to_ask_for(&config))?;
            return Ok(Plan::Skip(format!(
                "There is no WireGuard tunnel yet. {local}"
            )));
        };
        if !gateway_is_fine(place, &tunnel)? {
            return Ok(Plan::Skip(format!("You left the tunnel out. {local}")));
        }
        config::tell_what_stops(place)?;
        let thing = Thing::at(
            &format!("{LISTEN_ON}{}", tunnel.addr),
            &place.folders.state.join("config.json"),
        );
        Ok(Plan::Changes(vec![(thing, Value::flag(true))]))
    }

    fn look(&mut self, place: &mut Place, thing: &Thing) -> Result<Value> {
        let config = state::peek_config(&place.folders.state)?;
        Ok(Value::flag(has(&config, &address(thing)?)))
    }

    fn make(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        set(place, &change.thing, &change.after)
    }

    fn before_undo(&mut self, place: &mut Place, change: &Change) -> Result<Undo> {
        let addr = address(&change.thing)?;
        let mut config = state::peek_config(&place.folders.state)?;
        config.listen.addresses.retain(|a| !is_same(a, &addr));
        if config.listen.addresses.is_empty() && config.listen.interfaces.is_empty() {
            return Ok(Undo::Stay(
                "Without it, config.json would name nothing to listen on. To take it out, put something else \
                 into listen.interfaces or listen.addresses there first."
                    .into(),
            ));
        }
        config::tell_what_stops(place)?;
        Ok(Undo::Go)
    }

    fn undo(&mut self, place: &mut Place, change: &Change) -> Result<()> {
        set(place, &change.thing, &change.before)
    }

    fn verify(&mut self, place: &mut Place) -> Result<()> {
        ensure!(
            matches!(self.check(place)?, Found::AlreadyRight(_)),
            "the tunnel went off meanwhile. The address is saved, so turn WireGuard on again"
        );
        Ok(())
    }
}

/// 100.64.0.0/10, from which other VPNs give out addresses as a rule.
fn is_shared(addr: &IpAddr) -> bool {
    matches!(addr, IpAddr::V4(a) if a.octets()[0] == 100 && (64..128).contains(&a.octets()[1]))
}

fn choose(place: &mut Place, mut tunnels: Vec<Present>) -> Result<Option<Present>> {
    let shown = |t: &Present| format!("{} with {}", t.interface, t.addr);
    match &tunnels[..] {
        [] => {
            tell(place, "No tunnel was found on this Mac.")?;
            return Ok(None);
        }
        [one] if !is_shared(&one.addr) => {
            let yes = place.ask_yes(&format!("Is {} your WireGuard?", shown(one)))?;
            return Ok(yes.then(|| tunnels.remove(0)));
        }
        _ => {}
    }
    let mut options: Vec<_> = tunnels
        .iter()
        .map(|t| match is_shared(&t.addr) {
            true => format!("{} (probably another VPN)", shown(t)),
            false => shown(t),
        })
        .collect();
    options.push("none of these".into());
    if tunnels.iter().any(|t| is_shared(&t.addr)) {
        tell(
            place,
            "Addresses from 100.64.0.0 to 100.127.255.255 are what other VPNs give out as a rule.",
        )?;
    }
    let question = "Which of these is your WireGuard? Its app shows the address of the tunnel.";
    let chosen = place.choose(question, &options)?;
    Ok(chosen.and_then(|at| (at < tunnels.len()).then(|| tunnels.remove(at))))
}

/// Whether the tunnel is to be used after the check of its gateway, which the person can skip. Without
/// administrator rights, nothing on the Mac tells the address of the gateway.
fn gateway_is_fine(place: &mut Place, tunnel: &Present) -> Result<bool> {
    if tunnel.addr.is_ipv6() {
        tell(place, "The gateway is not checked for an IPv6 address.")?;
        return Ok(true);
    }
    tell(
        place,
        "The gateway is the other end of the tunnel. If you know its address inside the VPN, the setup can \
         check whether it answers. The address is not saved.",
    )?;
    let gateway = loop {
        let line = place.ask_line("Address of the gateway, or Enter to skip this check:")?;
        let line = line.unwrap_or_default();
        if line.is_empty() {
            return Ok(true);
        }
        match line.parse::<IpAddr>() {
            Ok(addr) if addr == tunnel.addr => {
                tell(place, "This is the address of this Mac itself.")?;
            }
            // A public one would be of somebody outside, whom the setup must not contact.
            Ok(addr) if addr.is_ipv4() && is_private(&addr) => break addr,
            _ => tell(
                place,
                "This is not a private IPv4 address, such as the gateway has inside the VPN.",
            )?,
        }
    };

    let mut ping = Command::new(&place.programs.ping);
    // One answer to three questions is enough, and after 5 seconds it ends in any case.
    ping.args(["-n", "-q", "-o", "-c", "3", "-t", "5", "-S"]);
    ping.args([tunnel.addr.to_string(), gateway.to_string()]);
    let answers = place.run(ping, PING_TIME);
    if answers.is_ok_and(|out| out.status.success()) {
        tell(place, &format!("The gateway {gateway} answers."))?;
        return Ok(true);
    }
    tell(
        place,
        &format!(
            "The gateway {gateway} does not answer. Some gateways never answer this kind of question, so the \
             tunnel can still be fine. It can also be that the tunnel does not work, or that the address is \
             another one."
        ),
    )?;
    place.ask_yes(&format!("Use {} all the same?", tunnel.addr))
}

fn what_to_ask_for(config: &Config) -> String {
    format!(
        "Without a tunnel, ask the administrator of your WireGuard for this:\n\
         \x20 - a peer for this laptop, with a key of its own\n\
         \x20 - a fixed address for this laptop in the VPN\n\
         \x20 - PersistentKeepalive = 25 in the configuration of this laptop\n\
         \x20 - that phones can reach this laptop at that address on TCP {} (sessions) and TCP {} (pairing)\n\
         Then turn the tunnel on and run this setup again.",
        config.port, config.pair_port
    )
}

/// What is left without the tunnel, for the end of a [`Plan::Skip`].
fn local_network(config: &Config, present: &[Present]) -> String {
    if !config.listen.interfaces.is_empty() {
        return "The setup goes on with the local network: phone and Mac have to be in the same one."
            .into();
    }
    let tunnels = tunnels(present);
    let has = |all: &[Present], addr: &IpAddr| all.iter().any(|p| is_same(&p.addr, addr));
    let configured = configured(&config.listen);
    let mut local = configured
        .iter()
        .filter(|addr| is_private(addr) && has(present, addr) && !has(&tunnels, addr));
    match local.next() {
        Some(addr) => format!(
            "The setup goes on with the local network, where the daemon listens on {addr}: phone and Mac have \
             to be in the same one."
        ),
        None => "config.json names no interface in listen.interfaces, and no address that this Mac has in the \
                 local network now. So the daemon does not use the local network now either."
            .into(),
    }
}

/// From the name that [`WireGuard::plan`] made.
fn address(thing: &Thing) -> Result<IpAddr> {
    let addr = thing.name.strip_prefix(LISTEN_ON);
    let addr = addr.and_then(|addr| addr.parse().ok());
    addr.with_context(|| format!("\"{}\" is not from this step", thing.name))
}

/// The config may have the same address in another form.
fn is_same(one: &IpAddr, other: &IpAddr) -> bool {
    one.to_canonical() == other.to_canonical()
}

fn has(config: &Config, addr: &IpAddr) -> bool {
    config.listen.addresses.iter().any(|a| is_same(a, addr))
}

fn set(place: &mut Place, thing: &Thing, there: &Value) -> Result<()> {
    let addr = address(thing)?;
    let there = there.as_flag().context("not a yes or no")?;
    config::change(place, |config| {
        if !there {
            config.listen.addresses.retain(|a| !is_same(a, &addr));
        } else if !has(config, &addr) {
            config.listen.addresses.push(addr);
        }
    })
}
