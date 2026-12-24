//! Shared by the daemon and every Rust client: message types, device identity, pinned TLS.

pub mod identity;
pub mod pairing;
pub mod tls;
pub mod wire;

pub use identity::{Fingerprint, Identity};
pub use pairing::PairingCode;

/// Protocol major version. Both sides refuse a different one.
pub const PROTO: u8 = 1;
/// Largest message the daemon accepts from a client (the same limit Jack uses).
pub const MAX_CLIENT_FRAME: usize = 1 << 20;
/// Largest message a client accepts from the daemon. Tool output can be large.
pub const MAX_DAEMON_FRAME: usize = 16 << 20;
