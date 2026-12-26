//! The daemon: owns the Jack processes and answers the paired devices.

mod admin;
pub mod audit;
mod awake;
pub mod cli;
mod control;
pub mod devices;
pub mod jack;
pub mod net;
mod pair;
pub mod push;
pub mod service;
pub mod session;
pub mod state;
