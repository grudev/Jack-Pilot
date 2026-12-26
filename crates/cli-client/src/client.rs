//! A paired client: its folder, its key and the way to its daemon.

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use jack_pilot_proto::tls::client_config;
use jack_pilot_proto::Fingerprint;
use rustls::ClientConfig;

use crate::failure::Failure;
use crate::folder::{Daemon, Folder};
use crate::link::Link;

/// What this client calls itself in a hello.
pub(crate) const NAME: &str = concat!("jack-pilot-client/", env!("CARGO_PKG_VERSION"));

pub(crate) struct Client {
    pub folder: Folder,
    daemon: Daemon,
    tls: Arc<ClientConfig>,
}

impl Client {
    /// Fails with [`Failure::NotPaired`] if this folder was never paired, and creates nothing then.
    pub fn open(dir: &Path) -> Result<Self> {
        let folder = Folder::open(dir)?.ok_or(Failure::NotPaired)?;
        let daemon = folder.daemon()?.ok_or(Failure::NotPaired)?;
        let tls = client_config(&folder.identity()?, daemon.fingerprint)?;
        Ok(Self {
            folder,
            daemon,
            tls,
        })
    }

    pub fn daemon(&self) -> &Fingerprint {
        &self.daemon.fingerprint
    }

    pub async fn link(&self, path: &str) -> Result<Link, Failure> {
        // Another command may have learned a new address since. If the file cannot be read now, the old
        // ones are still good.
        let now = self.folder.daemon().ok().flatten();
        let now = now.filter(|d| d.fingerprint == self.daemon.fingerprint);
        let daemon = now.as_ref().unwrap_or(&self.daemon);
        Link::open(self.tls.clone(), &daemon.addresses(), daemon.port, path).await
    }
}
