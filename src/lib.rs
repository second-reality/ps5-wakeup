//! Find PS5 consoles on the local network, and wake them up through Spotify
//! Connect. Shared by `ps5-wakeup`, `ps5-wakeup-gui` and the Android
//! application.
//!
//! The steps of a wake-up are logged with the `log` crate, at the debug level.
//! DDP requests are not: they are repeated all the time. Only the network
//! interfaces which cannot be searched are, when this changes.

pub mod config;
pub mod ddp;
pub mod mdns;
mod net;
pub mod session;
pub mod spotify;
pub mod wake;
