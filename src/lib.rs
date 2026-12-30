//! Find PS5 consoles on the local network, and wake them up through Spotify
//! Connect. Shared by `ps5-wakeup` and `ps5-wakeup-gui`.
//!
//! The steps of a wake-up are logged with the `log` crate, at the debug level.
//! DDP requests are not: they are repeated all the time.

pub mod config;
pub mod ddp;
pub mod mdns;
pub mod spotify;
pub mod wake;
