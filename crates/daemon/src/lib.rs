//! The daemon: owns the Jack processes and answers the paired devices.

mod admin;
pub mod audit;
mod awake;
mod checks;
pub mod cli;
mod control;
pub mod devices;
pub mod doctor;
mod events;
pub mod jack;
pub mod model;
pub mod net;
pub mod own_log;
mod pair;
pub mod push;
pub mod service;
pub mod session;
pub mod setup;
pub mod state;
