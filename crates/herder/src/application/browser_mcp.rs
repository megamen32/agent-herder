//! Shared owner-side construction for the bezbrowser MCP transport.
//!
//! The callback parent keeps its existing short-lived stdio client. The native
//! browser owner uses the persistent client below so one owner process keeps
//! one authenticated MCP child and can distinguish an uncertain write from a
//! clean pre-call restart.

mod config;
mod stdio;
mod stdio_diag;
#[cfg(test)]
mod tests;

pub(crate) use config::load;
