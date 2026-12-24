//! Shared by the daemon and every Rust client: message types, device identity, pinned TLS.

pub mod identity;
pub mod pairing;
pub mod tls;
pub mod wire;

pub use identity::{Fingerprint, Identity};
pub use pairing::PairingCode;

/// Protocol major version. Both sides refuse a different one.
pub const PROTO: u8 = 1;
/// Largest message the daemon accepts from a client: 1 MiB, because Jack takes no more than that from
/// its clients.
pub const MAX_CLIENT_FRAME: usize = 1 << 20;
/// Largest message a client accepts from the daemon. Jack's limit does not cover what Jack sends, and
/// a frame holds one whole message, so a tool result can be far over 1 MiB. With the smaller limit
/// the client would drop the connection, and again at the same frame on each replay.
pub const MAX_DAEMON_FRAME: usize = 16 << 20;
