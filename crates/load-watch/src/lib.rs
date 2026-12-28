//! `loadwatch`: watches who loads this machine. It only looks and writes down;
//! it never stops anyone. It does not depend on Herder, so that it can watch it too.
//!
//! `linux`, `macos`, `store`, `service`, `watch` and `fleet::ask` touch the
//! outside world; everything else is pure.

pub mod classify;
pub mod cli;
pub mod delta;
pub mod fleet;
#[cfg(target_os = "linux")]
pub mod linux;
#[cfg(target_os = "macos")]
pub mod macos;
pub mod parse;
pub mod permit;
pub mod record;
pub mod report;
pub mod service;
pub mod store;
pub mod watch;
