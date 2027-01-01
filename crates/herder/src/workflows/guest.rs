//! Host side of the guest: herder's harness list and controls over `workflows_core::guest`.
use super::*;
use workflows_core::guest::{KeyScheme, PureCall, ReplayControls, ReplayInput, run_replay};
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
    let scheme = KeyScheme { stable_asks: stable_ask_keys, ..KeyScheme::CURRENT };
    let controls = ReplayControls {
        pure_call: Some(daily_analysis_call()),
        ..Default::default()
    };
    run_replay(replay_input(source, journal, args, scheme), controls)
}

pub(super) fn run_step_interruptible(
    source: &str,
    journal: &Journal,
    args: &Value,
    key_scheme: KeyScheme,
    cancelled: Arc<AtomicBool>,
    cpu: Option<(u64, Arc<AtomicU64>)>,
    native_loader: Option<native_exec::ReplayLoader>,
    #[cfg(test)] synchronous_test_gate: Option<Arc<dyn Fn() -> bool + Send + Sync>>,
) -> StepResult {
    let controls = ReplayControls {
        cancelled,
        cpu,
        native_loader,
        pure_call: Some(daily_analysis_call()),
        #[cfg(test)]
        synchronous_test_gate,
        ..Default::default()
    };
    run_replay(replay_input(source, journal, args, key_scheme), controls)
}

fn daily_analysis_call() -> PureCall {
    Arc::new(super::daily_analysis::rust_call)
}

fn replay_input<'a>(source: &'a str, journal: &'a Journal, args: &'a Value, key_scheme: KeyScheme) -> ReplayInput<'a> {
    ReplayInput { source, journal, args, key_scheme, tool_owners: crate::adapters::profiles::TOOL_OWNERS }
}

/// Pure: the journal key scheme of a stored run. A mark it was admitted without is the old scheme.
pub(super) fn key_scheme(metadata: Option<&Value>) -> KeyScheme {
    let marked = |name: &str| metadata.is_some_and(|metadata| metadata[name] == true);
    KeyScheme { stable_asks: marked("stable_ask_keys"), encoded_step_names: marked("encoded_step_names") }
}

#[test]
fn key_scheme_table() {
    let json = |text: &str| serde_json::from_str::<Value>(text).unwrap();
    for (metadata, stable_asks, encoded_step_names) in [
        (None, false, false),
        (Some(json("{}")), false, false),
        (Some(json(r#"{"stable_ask_keys":true}"#)), true, false),
        (Some(json(r#"{"stable_ask_keys":true,"encoded_step_names":true}"#)), true, true),
    ] {
        assert_eq!(key_scheme(metadata.as_ref()), KeyScheme { stable_asks, encoded_step_names });
    }
}
