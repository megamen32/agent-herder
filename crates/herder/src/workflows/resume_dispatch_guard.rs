//! Pure gate for persisted DeepSeek dispatch before reopening a workflow.
use serde_json::Value;

pub(super) fn dispatch_requires_reconciliation(
    snapshot: &Value,
    live_result: Option<&Value>,
    is_kept: impl Fn(&str) -> bool,
) -> bool {
    // The latest durable dispatch may not yet have reached metadata, and a
    // cancellation can leave an admitted mutation without a journal entry.
    // Do not reopen and overwrite either source of reconciliation evidence.
    std::iter::once(snapshot).chain(live_result).any(|saved| {
        saved["dispatch"].as_object().is_some_and(|dispatch| {
            dispatch.iter().any(|(key, slot)| {
                !is_kept(key) && (slot["stage"] == "reconcile"
                    || slot["tool_loop_state"]["mutations"].as_object().is_some_and(|mutations| {
                        mutations.values().any(|outcome| matches!(outcome.as_str(),
                            Some("started" | "unknown" | "accepted")))
                    }))
            })
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn orphan_reconcile_without_journal_entry_is_not_reopened() {
        let snapshot = json!({"dispatch":{"orphan":{"stage":"reconcile"}}});
        assert!(dispatch_requires_reconciliation(&snapshot, None, |_| false));
    }

    #[test]
    fn latest_cancelled_dispatch_started_or_unknown_cannot_be_lost() {
        for outcome in ["started", "unknown", "accepted"] {
            let snapshot = json!({"dispatch":{}});
            let live = json!({"dispatch":{"orphan":{"stage":"executing",
                "tool_loop_state":{"mutations":{"fixture":outcome}}}}});
            assert!(dispatch_requires_reconciliation(&snapshot, Some(&live), |_| false));
        }
    }

    #[test]
    fn previous_reconcile_guard_and_confirmed_journal_remain() {
        let snapshot = json!({"dispatch":{"known":{"stage":"reconcile"}}});
        assert!(dispatch_requires_reconciliation(&snapshot, None, |_| false));
        assert!(!dispatch_requires_reconciliation(&snapshot, None, |key| key == "known"));
        let pending = json!({"dispatch":{"known":{"stage":"executing",
            "tool_loop_state":{"mutations":{"fixture":"pending"}}}}});
        assert!(!dispatch_requires_reconciliation(&pending, None, |_| false));
    }
}
