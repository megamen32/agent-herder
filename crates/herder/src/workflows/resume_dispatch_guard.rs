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

const RESUME_CALL_HASH: &str = "resume_call_hash";
const FAILED_CALL_HASH: &str = "failed_call_hash";

fn call_hash(call: &Value) -> Option<String> {
    let key = call.get("key")?.as_str()?;
    let kind = call.get("kind")?.as_str()?;
    let args = call.get("args")?;
    Some(workflows_core::exec_receipt::options_hash(
        &serde_json::json!({"key": key, "kind": kind, "args": args}),
    ))
}

/// Retained positional slots need the old descriptor identity, not a second
/// evaluation of the new source. Null marks unavailable/ambiguous provenance.
pub(super) fn positional_resume_marks(
    source_changed: bool,
    snapshot: &Value,
    live: Option<&Value>,
    dropped: &[String],
) -> Vec<(String, Value)> {
    if !source_changed {
        return Vec::new();
    }
    snapshot["dispatch"].as_object().into_iter().flatten().filter_map(|(key, slot)| {
        if !slot.is_object()
            || !key.split_once(':').is_some_and(|(position, _)| position.parse::<u64>().is_ok())
            || dropped.contains(key)
        {
            return None;
        }
        let mark = live
            .filter(|saved| saved["dispatch"].get(key) == Some(slot))
            .and_then(|saved| {
                // A previous mark belongs to the retained original slot.
                if let Some(mark) = slot.get(RESUME_CALL_HASH).or_else(|| slot.get(FAILED_CALL_HASH)) {
                    return Some(mark.clone());
                }
                let mut matches = saved["pending"].as_array()?.iter()
                    .filter(|call| call["key"].as_str() == Some(key.as_str()));
                let call = matches.next()?;
                if matches.next().is_some() { return None; }
                call_hash(call).map(Value::String)
            }).unwrap_or(Value::Null);
        Some((key.clone(), mark))
    }).collect()
}

/// Keep inert evidence before the normal Failed record clears pending calls.
pub(super) fn retain_failed_call_hashes(result: &mut Value, metadata: &mut Value) {
    for (key, mark) in positional_resume_marks(true, result, Some(result), &[]) {
        // Conflicting views are not provenance for the retained slot.
        if result["dispatch"].get(&key) == metadata["dispatch"].get(&key) {
            result["dispatch"][&key][FAILED_CALL_HASH] = mark.clone();
            metadata["dispatch"][&key][FAILED_CALL_HASH] = mark;
        }
    }
}

pub(super) fn apply_positional_resume_marks(saved: &mut Value, marks: &[(String, Value)]) {
    for (key, mark) in marks {
        saved["dispatch"][key][RESUME_CALL_HASH] = mark.clone();
    }
}

/// Check the descriptors produced by the already-controlled normal replay,
/// before any of them consume a retained dispatch slot.
pub(super) fn positional_call_requires_reconciliation(
    saved: &Value,
    pending: &[super::PendingCall],
) -> bool {
    pending.iter().any(|call| {
        saved["dispatch"][&call.key].get(RESUME_CALL_HASH).is_some_and(|mark| {
            mark.as_str() != call_hash(&serde_json::json!({
                "key": call.key, "kind": call.kind, "args": call.args,
            })).as_deref()
        })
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
                // An observational answer can preserve an exact kept success, but
                // cannot authorize a new delivery or interrupt when the ask is
                // dropped/reopened. A captured baseline with no native receipt
                // is also uncertain unless refusal proves no send.
                if super::ask_accepted::reconcile::observation_present(slot) {
                    return super::ask_accepted::reconcile::observed_prompt(slot).is_none()
                        || !settled_accepted(snapshot, live_result, key, slot, &kept_success);
                }
                if super::ask_accepted::reconcile::armed(slot) { return true; }
                if slot["ask_delivery_baseline"].is_object()
                    && (slot["awaiting_receipt"] == true
                        || slot["turn_id"].as_str().is_none_or(str::is_empty)
                            && slot["refusal"]["effect"] != "none")
                {
                    return true;
                }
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
    fn retained_positional_descriptor_comparison_preserves_exact_calls() {
        let old = super::super::PendingCall {
            key: "0:agent.ask".into(), kind: "agent.ask".into(),
            args: json!({"prompt":"apples"}), issued_rev: 0,
        };
        let mut changed = old.clone();
        changed.args = json!({"prompt":"pears"});
        let mut saved = json!({"dispatch":{"0:agent.ask":{"stage":"awaiting"}},"pending":[old]});
        let marks = positional_resume_marks(true, &saved, Some(&saved), &[]);
        assert_eq!(marks.len(), 1);
        assert!(positional_resume_marks(false, &saved, Some(&saved), &[]).is_empty());
        assert!(positional_resume_marks(true, &saved, Some(&saved), &["0:agent.ask".into()]).is_empty());
        assert!(positional_resume_marks(true, &json!({"dispatch":{"step:a#0/0:agent.ask":{}}}), None, &[]).is_empty());
        let missing = positional_resume_marks(true, &saved, None, &[]);
        apply_positional_resume_marks(&mut saved, &marks);
        assert!(!positional_call_requires_reconciliation(&saved, &[old]));
        assert!(positional_call_requires_reconciliation(&saved, &[changed.clone()]));
        assert!(!positional_call_requires_reconciliation(&saved, &[]));
        apply_positional_resume_marks(&mut saved, &missing);
        assert!(positional_call_requires_reconciliation(&saved, &[changed]));
    }

    #[test]
    fn failed_descriptor_evidence_requires_matching_slots_and_does_not_activate() {
        let old = super::super::PendingCall {
            key: "0:agent.ask".into(), kind: "agent.ask".into(),
            args: json!({"prompt":"apples"}), issued_rev: 0,
        };
        let mut changed = old.clone();
        changed.args = json!({"prompt":"pears"});
        let original = json!({"dispatch":{"0:agent.ask":{"stage":"awaiting"}},"pending":[old]});
        let mut saved = original.clone();
        let mut metadata = original.clone();
        retain_failed_call_hashes(&mut saved, &mut metadata);
        saved["pending"] = json!([]);
        assert!(!positional_call_requires_reconciliation(&saved, &[changed.clone()]));
        let marks = positional_resume_marks(true, &metadata, Some(&saved), &[]);
        apply_positional_resume_marks(&mut saved, &marks);
        assert!(positional_call_requires_reconciliation(&saved, &[changed.clone()]));

        let mut saved = original.clone();
        let mut metadata = original;
        metadata["dispatch"]["0:agent.ask"]["session_ref"] = json!("different");
        retain_failed_call_hashes(&mut saved, &mut metadata);
        assert!(saved["dispatch"]["0:agent.ask"].get(FAILED_CALL_HASH).is_none());
        saved["pending"] = json!([]);
        let marks = positional_resume_marks(true, &metadata, Some(&saved), &[]);
        apply_positional_resume_marks(&mut saved, &marks);
        assert!(positional_call_requires_reconciliation(&saved, &[changed]));
    }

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
    #[test]
    fn uncertain_baseline_and_dropped_observed_reply_cannot_be_reopened() {
        use super::super::ask_accepted::reconcile::{baseline, reconcile};
        let key = "run:ask:g0";
        let session = "session:fixture";
        let prompt = super::super::digest(b"exact");
        let before = json!({"session_ref":session,"page":{"complete":true,"next_cursor":null,
            "messages":[{"id":"anchor","role":"assistant","text":"old","timestamp":"1970-01-01T00:00:00.100Z"}]}});
        let evidence = baseline(&before,session,key,0,&prompt,1000);
        let uncertain = json!({"dispatch":{"ask":{"session_ref":session,"delivery_key":key,
            "dispatched":true,"awaiting_receipt":true,"turn_id":null,"ask_delivery_baseline":evidence}}});
        assert!(dispatch_requires_reconciliation(&uncertain,None,|_,_| false));
        let mut not_sent = uncertain.clone();
        not_sent["dispatch"]["ask"]["awaiting_receipt"]=json!(false);
        not_sent["dispatch"]["ask"]["dispatched"]=json!(false);
        not_sent["dispatch"]["ask"]["refusal"]=json!({"effect":"none"});
        assert!(!dispatch_requires_reconciliation(&not_sent,None,|_,_| false));

        let mut later = before.clone();
        later["page"]["messages"].as_array_mut().unwrap().push(
            json!({"id":"new","role":"user","text":"exact","timestamp":"1970-01-01T00:00:01.100Z"}));
        let observation = reconcile(&evidence,&later,1300).unwrap();
        let mut observed = uncertain;
        observed["dispatch"]["ask"]["awaiting_receipt"]=json!(false);
        observed["dispatch"]["ask"]["observed_delivery"]=observation;
        let receipt = json!({"ok":true,"value":"answer","rev":1});
        observed["journal"]=json!({"ask":receipt});
        let kept = |key:&str,value:&Value| key=="ask" && value==&receipt;
        assert!(!dispatch_requires_reconciliation(&observed,Some(&observed),kept));
        assert!(dispatch_requires_reconciliation(&observed,Some(&observed),|_,_| false));
        let mut changed=observed.clone();
        changed["generations"]=json!({"ask":1});
        assert!(dispatch_requires_reconciliation(&observed,Some(&changed),kept));
        let mut malformed=observed.clone();
        malformed["dispatch"]["ask"]["observed_delivery"]["source"]=json!("unknown");
        assert!(dispatch_requires_reconciliation(&malformed,Some(&malformed),kept));
    }

}
