//! Spends the free limit resets a provider gave the owner shortly before they
//! expire. Off unless the owner turns it on. `plan` decides, `letters` words
//! what the owner is told, `journal` keeps what was tried across restarts and
//! `tick` is the only place that calls a provider.
pub mod journal;
pub mod held;
mod letters;
pub mod manual;
pub mod plan;
mod reconcile;
pub mod settings;
mod tick;
pub mod usage;

pub use journal::reading;
pub use tick::{run, run_pass, spawn};

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// One free reset an account holds. `left` counts the uses of one grant.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Reset {
    pub id: String,
    /// What it refills: `full`, `weekly`, `model` or `session`.
    pub window: String,
    pub left: u32,
    /// `None`: the provider names no date, so nothing burns and nothing is spent.
    pub expires_at_ms: Option<i64>,
    /// What the provider needs back to spend exactly this reset.
    pub claim: Value,
}

/// Why an account could not be read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub reason: String,
    pub retry_after_ms: Option<i64>,
}

impl Failure {
    pub fn new(reason: impl Into<String>) -> Self {
        Self { reason: reason.into(), retry_after_ms: None }
    }
}

/// The answer to one attempt to spend a reset.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// The limit was refilled.
    Done,
    /// The provider says this reset was used before or no longer exists.
    Gone(String),
    /// Nothing was spent; the same reset may be accepted later.
    Refused(String),
    /// No clear answer: the reset may have been spent.
    Unknown(String),
}
