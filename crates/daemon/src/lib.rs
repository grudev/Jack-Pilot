//! The daemon: owns the Jack processes and answers the paired devices.

pub mod audit;
mod awake;
pub mod devices;
pub mod jack;
pub mod net;
pub mod push;
pub mod session;
pub mod state;
