//! A cut native attempt never runs again under its original process key.
use super::super::cut_call::{after_cut, AfterCut};
use super::*;
use crate::process::CompletionReceipt;
use std::borrow::Cow;

pub(in crate::workflows) fn pending_exec_args(args: &Value, saved: Option<&Value>) -> Value {
    // Preserve the original parameters and permission across deterministic replay.
    let saved = saved.filter(|saved| saved["optionsHash"].is_string());
    let hash = saved
        .and_then(|saved| saved["optionsHash"].as_str())
        .map_or_else(|| options_hash(args), str::to_owned);
    let mut pending = json!({"optionsHash":hash});
    if after_cut("exec", saved.unwrap_or(args)) == AfterCut::Repeat {
        pending["onCut"] = json!("repeat");
    }
    pending
}

/// A saved cut descriptor is the durable budget for one distinct replacement.
/// The suffix is outside the guest key space (exec keys end with `:exec`).
pub(super) fn attempt_key<'a>(step_key: &'a str, dispatch: &Value) -> Cow<'a, str> {
    if dispatch["cutExec"].is_object() {
        Cow::Owned(format!("{step_key}:on-cut-repeat"))
    } else {
        Cow::Borrowed(step_key)
    }
}

pub(super) fn wants_replacement(
    args: &Value,
    dispatch: &Value,
    error: &ExecError,
    descriptor: &PreparedExec,
) -> bool {
    after_cut("exec", args) == AfterCut::Repeat
        && dispatch["cutExec"].is_null()
        && args["optionsHash"].as_str() == Some(descriptor.options_hash.as_str())
        && error.code == "exec_reconcile_required"
}

fn complete_lost_receipt(receipt: Option<&CompletionReceipt>, worker_lock_held: bool) -> bool {
    !worker_lock_held
        && receipt.is_some_and(|receipt| {
            receipt.reason == CompletionReason::ObservationLost
                && receipt.tree_complete
                && !receipt.process_may_be_running
        })
}

impl NativeExec {
    /// An unavailable store or lost output alone is not evidence of a cut.
    pub(super) fn original_was_cut(&self, descriptor: &PreparedExec) -> bool {
        self.store
            .status(&descriptor.execution_id)
            .is_ok_and(|snapshot| {
                self.verify_record(descriptor, &snapshot.record).is_ok()
                    && (complete_lost_receipt(
                        snapshot.record.receipt.as_ref(),
                        snapshot.worker_lock_held,
                    ) || self.store.lost_recorded_processes_gone(&snapshot))
            })
    }
}

/// Automatic guest finalization may honestly fail without certifying a stop.
/// Explicit STOP retains its original requirement to confirm termination.
pub(super) fn failed_finalization(intent: &Value, error: &ExecError) -> Option<NativeFinalization> {
    if error.code != "exec_reconcile_required" {
        return None;
    }
    let intent: NativeFinalization = serde_json::from_value(intent.clone()).ok()?;
    match intent.state {
        super::super::JobState::Completed | super::super::JobState::Failed => {
            Some(NativeFinalization {
                state: super::super::JobState::Failed,
                error: Some(intent.error.unwrap_or_else(|| error.to_string())),
                result: None,
                drain_ai: intent.drain_ai,
            })
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_exec_retains_only_the_original_hash_and_opt_in() {
        let declared = json!({"argv":["private"],"onCut":"repeat"});
        let pending = pending_exec_args(&declared, None);
        assert_eq!(
            pending,
            json!({"optionsHash":options_hash(&declared),"onCut":"repeat"})
        );
        let ordinary = pending_exec_args(&json!({"argv":["private"]}), None);
        assert_eq!(pending_exec_args(&declared, Some(&ordinary)), ordinary);
        assert_eq!(pending_exec_args(&json!({}), Some(&pending)), pending);
    }

    #[test]
    fn replacement_is_explicit_bound_to_the_original_and_only_once() {
        let args = pending_exec_args(&json!({"argv":["true"],"onCut":"repeat"}), None);
        let prepared: PreparedExec = serde_json::from_value(json!({
            "executionId":"original","optionsHash":args["optionsHash"],"principal":"p",
            "instance":"i","runId":"r","stepKey":"0:exec","policyGeneration":"g","timeoutMs":1
        }))
        .unwrap();
        let cut = ExecError::new("exec_reconcile_required", "cut");
        let done = json!({"cutExec":prepared});
        assert_eq!(attempt_key("0:exec", &Value::Null), "0:exec");
        assert_eq!(attempt_key("0:exec", &done), "0:exec:on-cut-repeat");
        for (pending, dispatch, error, expected) in [
            (args.clone(), Value::Null, cut.clone(), true),
            (args.clone(), done, cut.clone(), false),
            (
                args.clone(),
                Value::Null,
                ExecError::new("exec_spawn_failed", "failed"),
                false,
            ),
            (
                json!({"onCut":"repeat","optionsHash":"different"}),
                Value::Null,
                cut.clone(),
                false,
            ),
            (
                json!({"optionsHash":args["optionsHash"]}),
                Value::Null,
                cut,
                false,
            ),
        ] {
            assert_eq!(
                wants_replacement(&pending, &dispatch, &error, &prepared),
                expected
            );
        }
    }

    #[test]
    fn positive_scope_evidence_is_not_an_ordinary_result_or_a_live_worker() {
        use super::super::native_runtime::tests::receipt;
        let mut lost = receipt(CompletionReason::ObservationLost);
        assert!(complete_lost_receipt(Some(&lost), false));
        assert!(!complete_lost_receipt(Some(&lost), true));
        assert!(!complete_lost_receipt(
            Some(&receipt(CompletionReason::Exited)),
            false
        ));
        lost.tree_complete = false;
        lost.process_may_be_running = true;
        assert!(!complete_lost_receipt(Some(&lost), false));
        assert!(!complete_lost_receipt(None, false));
    }

    #[test]
    fn only_automatic_finalization_becomes_a_failure_on_an_unconfirmed_stop() {
        let cut = ExecError::new("exec_reconcile_required", "lost");
        assert!(failed_finalization(&Value::Null, &cut).is_none());
        let completed = json!({"state":"completed","result":42});
        assert!(
            failed_finalization(&completed, &ExecError::new("exec_not_authorized", "denied"))
                .is_none()
        );
        let failed = failed_finalization(&completed, &cut).unwrap();
        assert_eq!(failed.state, super::super::super::JobState::Failed);
        assert_eq!(
            failed.error.as_deref(),
            Some("exec_reconcile_required: lost")
        );
        assert!(failed.result.is_none());

        let failed = failed_finalization(
            &json!({"state":"failed","error":"original","drain_ai":true}),
            &cut,
        )
        .unwrap();
        assert_eq!(failed.error.as_deref(), Some("original"));
        assert!(failed.drain_ai);
    }
}
