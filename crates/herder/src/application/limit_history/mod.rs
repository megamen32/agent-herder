//! Limit history: every two minutes herder notes how the used percent of each
//! subscription window changes and which tokens each model spent, so that a
//! later calculation can tell how much of a limit a model takes per token.
//!
//! Pure core: `weeks` (is it the same week), `note` (one row per changed
//! value), `parse` (plan answers, Codex rollouts, Claude Code lines and
//! OpenCode messages into observations and spent tokens), `steps` (the spans
//! between sharp percent changes with their tokens). Thin edges: `store`
//! (the SQLite file), `sources` (new bytes and rows only), `pass` (one pass
//! under a file lock, all rows and cursors in one transaction).
//!
//! For `account_use` single requests are kept too, with the session they
//! belong to, its folder and what the log of a proxy says about them.
//!
//! Nothing private is kept: no prompts, titles, e-mail addresses or sign-in
//! tokens; accounts are the opaque backend ids of the plan readers, the
//! reset moment of a Codex week (`codex@<reset_at>`), the OpenCode route
//! prefix or the Claude Code config folder name.
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

pub mod note;
pub mod parse;
mod pass;
mod sources;
pub mod steps;
mod store;
pub mod weeks;

pub use pass::{Pass, pass, run_once, spawn};
pub use sources::Sources;
pub use store::{path, steps_for};
pub(crate) use store::{StoredFit, account_facts, last_readings_at, latest_fit, latest_fits, readings_for, save_fit};
pub use store::account_names;
pub(crate) use store::names_in;

/// How far back the first pass looks.
pub const BACKFILL_MS: i64 = 14 * 86_400_000;
/// Spent rows stay by the minute this long, then by the hour.
pub const MINUTES_KEPT_MS: i64 = 60 * 86_400_000;
/// Single requests stay this long.
pub const REQUESTS_KEPT_MS: i64 = 15 * 86_400_000;

/// One look at one window of one account.
#[derive(Clone, Debug, PartialEq)]
pub struct Observation {
    pub account: String,
    pub provider: String,
    pub plan: String,
    pub window: String,
    pub period_s: i64,
    /// Unix seconds; 0 when the provider does not say.
    pub reset_at: i64,
    pub percent: f64,
    pub at_ms: i64,
}

/// A row of `reading`: one value of a window and when it was seen.
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    pub account: String,
    pub provider: String,
    pub plan: String,
    pub window: String,
    pub period_s: i64,
    pub reset_at: i64,
    pub percent: f64,
    pub first_ms: i64,
    pub last_ms: i64,
    /// `last_ms` of the value before it, if any.
    pub prev_last_ms: Option<i64>,
}

/// Tokens in the order input (without cached), output (with reasoning),
/// cache read, cache write.
pub type Tokens = [u64; 4];

/// A row of `spent`: tokens of one model in one minute (or hour, when old).
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Spent {
    pub account: String,
    pub model: String,
    /// Empty when unknown.
    pub effort: String,
    pub minute_ms: i64,
    pub tokens: Tokens,
}

/// The span between two sharp moments at which the percent changed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub percent: f64,
    pub hours: f64,
    pub tokens: BTreeMap<String, Tokens>,
}

pub fn minute(ms: i64) -> i64 {
    ms - ms.rem_euclid(60_000)
}

/// Pure: spent rows summed by account, model, effort and minute.
pub fn aggregate(rows: impl IntoIterator<Item = Spent>) -> Vec<Spent> {
    let mut sums: BTreeMap<(String, String, String, i64), Tokens> = BTreeMap::new();
    for row in rows {
        let sum = sums.entry((row.account, row.model, row.effort, minute(row.minute_ms))).or_default();
        for (x, y) in sum.iter_mut().zip(row.tokens) {
            *x += y;
        }
    }
    sums.into_iter()
        .map(|((account, model, effort, minute_ms), tokens)| Spent { account, model, effort, minute_ms, tokens })
        .collect()
}

/// Pure: minute rows older than this hour-aligned moment become hour rows.
pub fn hourly_before(now_ms: i64) -> i64 {
    let edge = now_ms - MINUTES_KEPT_MS;
    edge - edge.rem_euclid(3_600_000)
}

#[cfg(test)]
mod tests;
