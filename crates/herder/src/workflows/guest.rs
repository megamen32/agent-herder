//! Host side of the guest: herder's harness list and controls over `workflows_core::guest`.
use super::*;
use workflows_core::guest::{ReplayControls, ReplayInput, run_replay};
#[cfg(test)]
pub(super) use workflows_core::guest::PRELUDE;

/// One replay step: `args` is what `main` receives; a missing journal entry suspends the step.
pub fn run_step(source: &str, journal: &Journal, args: &Value) -> StepResult {
    run_step_with_ask_keys(source, journal, args, true)
}

pub(super) fn run_step_with_ask_keys(
    source: &str,
    journal: &Journal,
    args: &Value,
    stable_ask_keys: bool,
) -> StepResult {
    run_replay(replay_input(source, journal, args, stable_ask_keys), ReplayControls::default())
}

pub(super) fn run_step_interruptible(
    source: &str,
    journal: &Journal,
    args: &Value,
    stable_ask_keys: bool,
    cancelled: Arc<AtomicBool>,
    cpu: Option<(u64, Arc<AtomicU64>)>,
    native_loader: Option<native_exec::ReplayLoader>,
    #[cfg(test)] synchronous_test_gate: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
) -> StepResult {
    let controls = ReplayControls {
        cancelled,
        cpu,
        native_loader,
        #[cfg(test)]
        synchronous_test_gate,
        ..Default::default()
    };
    run_replay(replay_input(source, journal, args, stable_ask_keys), controls)
}

fn replay_input<'a>(source: &'a str, journal: &'a Journal, args: &'a Value, stable_ask_keys: bool) -> ReplayInput<'a> {
    ReplayInput { source, journal, args, stable_ask_keys, tool_owners: crate::adapters::profiles::TOOL_OWNERS }
}
