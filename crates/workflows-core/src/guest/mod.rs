//! Optional QuickJS guest (feature `quickjs`): an adapter that runs a workflow
//! program and asks [`crate::reducer::ReplayState`] for every effect. A host with
//! another VM leaves the feature off and drives the reducer directly.

mod prelude;
mod quickjs;
#[cfg(test)]
mod settlement_tests;
#[cfg(test)]
mod step_key_codec_tests;

pub use prelude::PRELUDE;
pub use quickjs::run_replay;

use crate::exec_receipt::ExecJournal;
use crate::journal::{Journal, LoadedReceipt};
use crate::step_key::StepKeyCodec;
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};

/// Host port: reads the bounded result of a saved execution receipt.
pub type ReplayLoader = Arc<dyn Fn(&ExecJournal) -> LoadedReceipt + Send + Sync>;

pub struct ReplayInput<'a> {
    pub source: &'a str,
    pub journal: &'a Journal,
    pub args: &'a Value,
    pub stable_ask_keys: bool,
    /// Harnesses whose `ask` with tools or a final schema is journaled as `agent.ask`.
    pub tool_owners: &'a [&'a str],
}

/// Everything the host may hook into one replay. The default runs without limits.
#[derive(Default)]
pub struct ReplayControls {
    /// Immutable host-selected codec; absent/legacy callers never change their keys.
    pub step_key_codec: StepKeyCodec,
    pub cancelled: Arc<AtomicBool>,
    /// CPU milliseconds already used and the shared limit (`u64::MAX`: none).
    pub cpu: Option<(u64, Arc<AtomicU64>)>,
    pub native_loader: Option<ReplayLoader>,
    /// Host tests only: exposed to the program as `__testGate()`.
    pub synchronous_test_gate: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}
