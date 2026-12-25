//! Reusable workflows engine.
//!
//! This crate is the destination of the workflows extraction
//! (see `docs/plans/workflows-crate-status.md`). It owns the pure parts of the
//! journal-replay protocol: effect model, replay reducer and host ports.
//! Delivery, persistence, auth and MCP/HTTP stay in the host (`herder`).
//!
//! C01 only creates the crate; code moves in later, one module per change,
//! with no behaviour change for `herder::workflows`.

pub mod provider_error;
pub mod digest;
pub mod model;
pub mod retry;
pub mod timers;
pub mod exec_receipt;
pub mod journal;
pub mod resume;
pub mod step_key;
pub mod store_model;
pub mod graph;
pub mod schedule;
pub mod state_write;
pub mod reducer;
pub mod receipts;
#[cfg(feature = "quickjs")]
pub mod guest;
