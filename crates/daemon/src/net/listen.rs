//! Which addresses to listen on, and keeping up with them while they change.

use std::collections::{BTreeMap, BTreeSet};
use std::future::Future;
use std::io;
use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{ensure, Context, Result};
use tokio::net::{TcpListener, TcpStream};
use tokio::sync::watch;
use tokio::task::JoinHandle;
use tokio::time::sleep;

use super::live::{Slot, Slots};
use super::strangers::Strangers;
use super::Log;
use crate::state::{may_listen_on, Listen, OWN_INTERFACES};

/// An address that this machine has now.
#[derive(Clone)]
pub struct Present {
    pub interface: String,
    pub addr: IpAddr,
}

/// Lists the addresses of this machine. Asked again and again, so that tests can change the answer.
pub type Source = Box<dyn FnMut() -> io::Result<Vec<Present>> + Send>;

/// What the system says.
pub fn this_machine() -> Source {
    Box::new(|| {
        let present = |i: if_addrs::Interface| Present {
            addr: i.ip(),
            interface: i.name,
        };
        Ok(if_addrs::get_if_addrs()?.into_iter().map(present).collect())
    })
}

/// The addresses to listen on now. An address that the machine does not have is left out, also a
/// configured one.
fn wanted(listen: &Listen, present: &[Present]) -> BTreeSet<IpAddr> {
    let fixed: Vec<_> = listen.addresses.iter().map(IpAddr::to_canonical).collect();
    let picked = |p: &&Present| {
        let addr = p.addr.to_canonical();
        fixed.contains(&addr)
            || listen.interfaces.iter().any(|name| {
                if name == OWN_INTERFACES {
                    is_own(&p.interface) && matches!(addr, IpAddr::V4(a) if a.is_private())
                } else {
                    // A link-local IPv6 address is useless to a phone without the interface's number.
                    let link_local = matches!(addr, IpAddr::V6(a) if a.is_unicast_link_local());
                    *name == p.interface && !link_local
                }
            })
    };
    let addrs = present.iter().filter(picked);
    let addrs = addrs.map(|p| p.addr.to_canonical());
    addrs.filter(may_listen_on).collect()
}

/// `en` and a number.
fn is_own(interface: &str) -> bool {
    let number = interface.strip_prefix("en");
    number.is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Never binds to more than this one address.
async fn bind(addr: IpAddr, port: u16) -> Result<(TcpListener, SocketAddr)> {
    ensure!(may_listen_on(&addr), "this address is not private");
    let listener = TcpListener::bind((addr, port)).await?;
    let bound = listener.local_addr()?;
    ensure!(
        bound.ip() == addr && may_listen_on(&bound.ip()),
        "the system chose another address"
    );
    Ok((listener, bound))
}

/// What is behind a port: the main entrance, or pairing.
pub(super) trait Door: Send + Sync + 'static {
    fn slots(&self) -> &Arc<Slots>;
    fn strangers(&self) -> &Strangers;
    fn log(&self) -> &Log;
    /// Nothing is known about the client yet. It keeps the slot for as long as that is so.
    fn client(self: Arc<Self>, tcp: TcpStream, slot: Slot) -> impl Future<Output = ()> + Send;
}

pub(super) struct Listeners<D> {
    pub listen: Listen,
    pub port: u16,
    pub source: Source,
    pub server: Arc<D>,
    /// What the daemon listens on now, for everybody who wants to know.
    pub listening: watch::Sender<Vec<SocketAddr>>,
    pub open: BTreeMap<IpAddr, (SocketAddr, JoinHandle<()>)>,
    /// Problems that are already in the log. `None` is the source itself.
    pub failing: BTreeMap<Option<IpAddr>, String>,
}

impl<D: Door> Listeners<D> {
    /// Look at the addresses again, and listen on exactly the ones that are wanted now.
    pub async fn follow(&mut self) {
        let present = (self.source)().context("cannot list the network addresses");
        let wanted = match present {
            Ok(present) => {
                self.failing.remove(&None);
                wanted(&self.listen, &present)
            }
            // Not a reason to give up the addresses that work.
            Err(e) => return self.failed(None, &e),
        };

        let gone = |(addr, (_, task)): (&IpAddr, &(_, JoinHandle<()>))| {
            (!wanted.contains(addr) || task.is_finished()).then_some(*addr)
        };
        let gone: Vec<_> = self.open.iter().filter_map(gone).collect();
        for addr in gone {
            self.close(addr).await;
        }
        self.failing
            .retain(|addr, _| addr.is_none_or(|a| wanted.contains(&a)));

        for addr in wanted {
            if self.open.contains_key(&addr) {
                continue;
            }
            match bind(addr, self.port).await {
                Ok((listener, bound)) => {
                    self.failing.remove(&Some(addr));
                    let task = tokio::spawn(accept_all(self.server.clone(), listener));
                    self.open.insert(addr, (bound, task));
                    (self.server.log())(&format!("listening on {bound}"));
                }
                // The next round tries again. The other addresses do not wait for this one.
                Err(e) => {
                    let e = e.context(format!("cannot listen on {addr} port {}", self.port));
                    self.failed(Some(addr), &e);
                }
            }
        }
        self.publish();
    }

    /// For the end. The list is not published: clients should remember the addresses for the next time.
    pub async fn close_all(&mut self) {
        while let Some(addr) = self.open.keys().next().copied() {
            self.close(addr).await;
        }
    }

    async fn close(&mut self, addr: IpAddr) {
        if let Some((bound, task)) = self.open.remove(&addr) {
            task.abort();
            // The socket is closed only when the task is really gone.
            let _ = task.await;
            (self.server.log())(&format!("no longer listening on {bound}"));
        }
    }

    fn publish(&self) {
        let now: Vec<_> = self.open.values().map(|(bound, _)| *bound).collect();
        self.listening.send_if_modified(|listening| {
            let changed = *listening != now;
            *listening = now;
            changed
        });
    }

    /// Logs a problem once, and not again in every round.
    fn failed(&mut self, what: Option<IpAddr>, e: &anyhow::Error) {
        let e = format!("{e:#}");
        if self.failing.get(&what) != Some(&e) {
            (self.server.log())(&e);
            self.failing.insert(what, e);
        }
    }
}

async fn accept_all(server: Arc<impl Door>, listener: TcpListener) {
    loop {
        match listener.accept().await {
            // Counted before the handshake, which already costs time and memory.
            Ok((tcp, from)) => match server.slots().take(from.ip()) {
                Some(slot) => drop(tokio::spawn(server.clone().client(tcp, slot))),
                None => server.strangers().other("too many unfinished ones"),
            },
            Err(_) => {
                server.strangers().other("the system cannot accept it");
                // Running out of file descriptors would otherwise spin here.
                sleep(Duration::from_millis(100)).await;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picks(interfaces: &[&str], addresses: &[&str], present: &[(&str, &str)]) -> Vec<String> {
        let listen = Listen {
            interfaces: interfaces.iter().map(ToString::to_string).collect(),
            addresses: addresses.iter().map(|a| a.parse().unwrap()).collect(),
        };
        let present: Vec<_> = present
            .iter()
            .map(|(interface, addr)| Present {
                interface: interface.to_string(),
                addr: addr.parse().unwrap(),
            })
            .collect();
        let wanted = wanted(&listen, &present);
        wanted.iter().map(ToString::to_string).collect()
    }

    const MAC: &[(&str, &str)] = &[
        ("lo0", "127.0.0.1"),
        ("lo0", "::1"),
        ("lo0", "fe80::1"),
        ("en0", "192.168.0.10"),
        ("en0", "fe80::2"),
        ("en0", "fd00::2"),
        ("en0", "2001:db8::2"),
        ("en5", "169.254.0.10"),
        ("en7", "10.0.0.10"),
        ("en8", "203.0.113.9"),
        ("en9", "0.0.0.0"),
        ("bridge100", "192.168.64.1"),
        ("utun3", "10.8.0.2"),
        ("utun4", "100.64.0.7"),
        ("enc0", "10.9.0.1"),
        ("en", "10.9.0.2"),
    ];

    #[test]
    fn by_default_only_the_macs_own_private_addresses() {
        let default = Listen::default();
        let interfaces: Vec<_> = default.interfaces.iter().map(String::as_str).collect();
        assert!(default.addresses.is_empty());
        assert_eq!(picks(&interfaces, &[], MAC), ["10.0.0.10", "192.168.0.10"]);
    }

    #[test]
    fn others_only_when_they_are_named() {
        assert_eq!(picks(&["utun3"], &[], MAC), ["10.8.0.2"]);
        assert_eq!(picks(&["lo0"], &[], MAC), ["127.0.0.1", "::1"]);
        assert_eq!(picks(&["en0"], &[], MAC), ["192.168.0.10", "fd00::2"]);
        assert_eq!(
            picks(&["en0"], &["10.8.0.2", "::ffff:127.0.0.1"], MAC),
            ["10.8.0.2", "127.0.0.1", "192.168.0.10", "fd00::2"]
        );
        // Not there now.
        assert!(picks(&["en1"], &["10.8.0.3"], MAC).is_empty());
    }

    #[test]
    fn exposed_addresses_are_never_picked() {
        assert!(picks(&["en8", "en9"], &["203.0.113.9", "0.0.0.0"], MAC).is_empty());
        let all = [("en0", "::"), ("en0", "::ffff:0.0.0.0")];
        assert!(picks(&["en0"], &["::"], &all).is_empty());
    }

    #[tokio::test]
    async fn bind_refuses_what_is_exposed() {
        for addr in ["0.0.0.0", "::", "::ffff:0.0.0.0", "203.0.113.9"] {
            let refused = bind(addr.parse().unwrap(), 0).await.unwrap_err();
            // Refused, and not just impossible on this machine.
            assert_eq!(refused.to_string(), "this address is not private");
        }
        let (_listener, bound) = bind("127.0.0.1".parse().unwrap(), 0).await.unwrap();
        assert_eq!(bound.ip().to_string(), "127.0.0.1");
    }
}
