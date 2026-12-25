//! The daemon: owns the Jack processes and answers the paired devices.

mod admin;
pub mod audit;
mod awake;
pub mod cli;
pub mod devices;
pub mod jack;
pub mod net;
pub mod push;
pub mod session;
pub mod state;
