use super::*;
use crate::journal::{JournalSettlement, UNCONFIRMED_EXTERNAL_EFFECT};

#[test]
fn admission_preserves_stop_busy_and_unconfirmed_barriers() {
    for (running, busy, prior, expected) in [
        (false, false, false, ImmediateAdmissionDecision::Stopped),
        (true, true, true, ImmediateAdmissionDecision::Busy),
        (true, false, true, ImmediateAdmissionDecision::Unconfirmed),
        (true, false, false, ImmediateAdmissionDecision::Dispatch),
    ] {
        assert_eq!(immediate_admission_decision(running, busy, prior), expected);
    }
}

#[test]
fn projected_intents_keep_external_effects_and_skip_state() {
    let metadata = json!({"dispatch":{"a":{"immediate_intent":true,"immediate_kind":"http"},"b":{"immediate_intent":true,"immediate_kind":"state.set"}}});
    for (input, expected) in [(Some(&metadata), 1), (None, 0)] {
        let intents = effect_intents(input, None);
        assert_eq!(intents.len(), expected);
        if expected == 1 { assert_eq!(intents["a"], "http"); }
    }
}

#[test]
fn binding_hash_depends_on_arguments() {
    let journal = json!({"key":{"ok":false,"error":UNCONFIRMED_EXTERNAL_EFFECT,"rev":5,"issued_rev":2}});
    let mut hashes = Vec::new();
    for args in [json!({"value":1}), json!({"value":2})] {
        let result = json!({"pending":[{"key":"key","kind":"mcp","args":args}]});
        let binding = external_reconciliation_bindings("run", &journal, Some(&result));
        hashes.push(binding[0]["call_hash"].as_str().unwrap().to_owned());
    }
    assert_ne!(hashes[0], hashes[1]);
}

#[test]
fn projected_confirmation_preserves_sequenced_revisions_and_rejects_mismatch() {
    let entry = JournalValue::Sequenced { settlement: JournalSettlement { order: 9, result: Box::new(JournalValue::Err { ok: false, error: UNCONFIRMED_EXTERNAL_EFFECT.into(), rev: 5, issued_rev: 2 }) } };
    let journal = Journal::from([("key".to_owned(), entry.clone())]);
    let bindings = json!([{"key":"key","revision":5,"call_hash":"hash"}]);
    for (hash, accepted) in [("hash", true), ("wrong", false)] {
        let result = confirm_projected_result(&journal, &bindings, ResolutionProjection { key: "key", revision: 5, call_hash: hash, evidence: "evidence", value: &json!(7) });
        assert_eq!(journal["key"], entry);
        if accepted {
            assert_eq!(result.unwrap(), JournalValue::Sequenced { settlement: JournalSettlement { order: 9, result: Box::new(JournalValue::Ok { ok: true, value: json!(7), rev: 5, issued_rev: 2 }) } });
        } else { assert_eq!(result, Err("workflow_reconciliation_mismatch")); }
    }
}
