//! Navidrome plugin that keeps ratings and favourites equal on two servers. See README.md.

pub mod config;
pub mod navidrome;
pub mod run;
pub mod sync;

#[cfg(target_arch = "wasm32")]
mod plugin;
