//! Optional QuickJS guest (feature `quickjs`): an adapter that runs a workflow
//! program and asks [`crate::reducer::ReplayState`] for every effect. A host with
//! another VM leaves the feature off and drives the reducer directly.

mod prelude;
mod quickjs;
#[cfg(test)]
mod settlement_tests;

pub use prelude::PRELUDE;
pub use quickjs::run_replay;

use crate::exec_receipt::ExecJournal;
use crate::journal::{Journal, LoadedReceipt};
use serde_json::Value;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64};

/// Host port: reads the bounded result of a saved execution receipt.
pub type ReplayLoader = Arc<dyn Fn(&ExecJournal) -> LoadedReceipt + Send + Sync>;
/// Host-registered deterministic Rust helpers. These have no effect and are recomputed on replay.
pub type PureCall = Arc<dyn Fn(&str, &Value) -> Result<Value, String> + Send + Sync>;

/// How a run spells the journal keys of its calls. A run keeps the scheme it was admitted
/// with: under another spelling its finished calls are not found and run a second time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct KeyScheme {
    pub stable_asks: bool,
    /// Step names are percent-encoded, so that a `/`, `#` or `@` in a name is no separator.
    pub encoded_step_names: bool,
}

impl KeyScheme {
    pub const CURRENT: Self = Self { stable_asks: true, encoded_step_names: true };
}

pub struct ReplayInput<'a> {
    pub source: &'a str,
    pub journal: &'a Journal,
    pub args: &'a Value,
    pub key_scheme: KeyScheme,
    /// Harnesses whose `ask` with tools or a final schema is journaled as `agent.ask`.
    pub tool_owners: &'a [&'a str],
}

/// Everything the host may hook into one replay. The default runs without limits.
#[derive(Default)]
pub struct ReplayControls {
    pub cancelled: Arc<AtomicBool>,
    /// CPU milliseconds already used and the shared limit (`u64::MAX`: none).
    pub cpu: Option<(u64, Arc<AtomicU64>)>,
    pub native_loader: Option<ReplayLoader>,
    /// Pure host functions exposed to workflows through `rust(name, args)`.
    pub pure_call: Option<PureCall>,
    /// Host tests only: exposed to the program as `__testGate()`.
    pub synchronous_test_gate: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
}
