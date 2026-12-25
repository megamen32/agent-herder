//! Pure gate for persisted DeepSeek dispatch before reopening a workflow.
use serde_json::Value;

fn generation(saved: &Value, key: &str) -> Option<u64> {
    match saved.get("generations") {
        None | Some(Value::Null) => Some(0),
        Some(Value::Object(generations)) => match generations.get(key) {
            None => Some(0),
            Some(value) => value.as_u64(),
        },
        _ => None,
    }
}

fn settled_accepted(
    snapshot: &Value,
    live_result: Option<&Value>,
    key: &str,
    slot: &Value,
    kept_success: &impl Fn(&str, &Value) -> bool,
) -> bool {
    let Some(generation_id) = generation(snapshot, key) else { return false; };
    if snapshot["dispatch"].get(key) != Some(slot)
        || !slot["session_ref"].as_str().is_some_and(|reference| !reference.is_empty())
        || !snapshot["journal"].get(key).is_some_and(|receipt| kept_success(key, receipt))
    {
        return false;
    }
    // Reopen retains metadata, not the latest result. Only permit dropping a
    // duplicate live snapshot when it proves the same dispatch and settlement.
    live_result.is_none_or(|live| {
        if live["dispatch"].get(key).is_none()
            && live["journal"].get(key).is_none()
            && live["generations"].get(key).is_none()
        {
            return true;
        }
        generation(live, key) == Some(generation_id)
            && live["dispatch"].get(key) == Some(slot)
            && live["journal"].get(key).is_some_and(|receipt| kept_success(key, receipt))
    })
}

pub(super) fn dispatch_requires_reconciliation(
    snapshot: &Value,
    live_result: Option<&Value>,
    kept_success: impl Fn(&str, &Value) -> bool,
) -> bool {
    // A stored error can remain in a kept journal because an unrelated native
    // receipt fences the whole replay. It is not evidence of reconciliation.
    std::iter::once(snapshot).chain(live_result).any(|saved| {
        saved["dispatch"].as_object().is_some_and(|dispatch| {
            dispatch.iter().any(|(key, slot)| {
                let Some(mutations) = slot["tool_loop_state"]["mutations"].as_object() else {
                    return slot["stage"] == "reconcile";
                };
                if slot["stage"] == "reconcile" || mutations.values().any(|outcome|
                    matches!(outcome.as_str(), Some("started" | "unknown")))
                {
                    return true;
                }
                mutations.values().any(|outcome| outcome == "accepted")
                    && !settled_accepted(snapshot, live_result, key, slot, &kept_success)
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
        assert!(dispatch_requires_reconciliation(&snapshot, None, |_, _| false));
    }

    #[test]
    fn latest_cancelled_dispatch_started_or_unknown_cannot_be_lost() {
        for outcome in ["started", "unknown", "accepted"] {
            let snapshot = json!({"dispatch":{}});
            let live = json!({"dispatch":{"orphan":{"stage":"executing",
                "tool_loop_state":{"mutations":{"fixture":outcome}}}}});
            assert!(dispatch_requires_reconciliation(&snapshot, Some(&live), |_, _| false));
        }
    }

    #[test]
    fn retained_error_or_contradictory_success_does_not_resolve_unknown() {
        let snapshot = json!({"dispatch":{},"journal":{"known":{"ok":false,"error":"unknown"}}});
        let live = json!({"dispatch":{"known":{"stage":"reconcile"}},"journal":snapshot["journal"]});
        assert!(dispatch_requires_reconciliation(&snapshot, Some(&live), |_, _| true));
        let pending = json!({"dispatch":{"known":{"stage":"executing",
            "tool_loop_state":{"mutations":{"fixture":"pending"}}}}});
        assert!(!dispatch_requires_reconciliation(&pending, None, |_, _| false));
    }

    #[test]
    fn accepted_only_with_same_generation_and_exact_settled_identity() {
        let receipt = json!({"ok":true,"value":7,"rev":2});
        let snapshot = json!({"dispatch":{"known":{"stage":"awaiting","session_ref":"fixture",
            "tool_loop_state":{"mutations":{"fixture":"accepted"}}}},
            "generations":{"known":3},"journal":{"known":receipt}});
        let successful = |key: &str, value: &Value| key == "known" && value == &receipt;
        assert!(!dispatch_requires_reconciliation(&snapshot, Some(&snapshot), successful));
        assert!(!dispatch_requires_reconciliation(&snapshot, None, successful));
        let mut live = snapshot.clone();
        live["generations"]["known"] = json!(4);
        assert!(dispatch_requires_reconciliation(&snapshot, Some(&live), successful));
        let mut live = snapshot.clone();
        live["dispatch"]["known"]["session_ref"] = json!("different");
        assert!(dispatch_requires_reconciliation(&snapshot, Some(&live), successful));
        let mut live = snapshot.clone();
        live["journal"]["known"] = json!({"ok":false,"error":"unknown"});
        assert!(dispatch_requires_reconciliation(&snapshot, Some(&live), successful));
        let mut live = snapshot.clone();
        live["dispatch"]["known"]["stage"] = json!("reconcile");
        assert!(dispatch_requires_reconciliation(&snapshot, Some(&live), successful));
        assert!(dispatch_requires_reconciliation(&snapshot, Some(&snapshot), |_, _| false));
    }
}
