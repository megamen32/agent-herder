use super::native_runtime::elapsed_ms;
use super::*;

#[test]
fn native_admission_gate_uses_operation_owner_not_key_prefix() {
    for (key, owner, expected) in [
        ("run:0:agent.ask", "run", true),
        ("poll:run:0:agent.ask", "run", true),
        ("receipt:run:0:agent.ask", "run", true),
        ("deepseek:run:0:agent.ask", "run", true),
        ("poll:other:0:agent.ask", "other", false),
        ("resource:run:0:wait", "run", false),
        ("run:misleading-prefix", "other", false),
    ] {
        let operations = BTreeMap::from([(key.to_owned(), owner.to_owned())]);
        assert_eq!(
            host_operation_blocks_native_admission(&operations, "run"),
            expected
        );
    }
    let queued = json!({
        "pending":[{"key":"0:exec","kind":"exec"},{"key":"1:agent.ask","kind":"agent.ask"}],
        "dispatch":{"1:agent.ask":{"queued_for_slot":true}},"journal":{}
    });
    assert!(has_queued_native_admission(&queued));
    let mut settled = queued.clone();
    settled["journal"]["0:exec"] = json!({"ok":true,"value":null});
    assert!(!has_queued_native_admission(&settled));
}

#[test]
fn native_tick_prioritizes_answers_and_defers_admission_only_replay() {
    for (answered, queued, expected) in [
        (true, true, ExecTick::Answered),
        (true, false, ExecTick::Answered),
        (false, true, ExecTick::RetryAdmission),
        (false, false, ExecTick::Idle),
    ] {
        assert_eq!(exec_tick_action(answered, queued), expected);
    }
}

#[test]
fn native_status_elapsed_uses_observed_time_and_keeps_completion_fixed() {
    for (start, finish, now, expected) in [
        (None, None, 100, 0),
        (Some(20), None, 100, 80),
        (Some(20), Some(50), 100, 30),
        (Some(200), None, 100, 0),
    ] {
        assert_eq!(elapsed_ms(start, finish, now), expected);
    }
}

#[test]
fn native_cancel_empty_tree_with_unknown_outcome_blocks_resume() {
    let descriptor: PreparedExec=serde_json::from_value(json!({"executionId":"exec-id","optionsHash":"a",
        "principal":"alice","instance":"instance","runId":"run","stepKey":"0:exec","policyGeneration":"generation","timeoutMs":100})).unwrap();
    for (state, expected) in [
        ("cancelled", None),
        ("reconcile_required", Some("exec_reconcile_required")),
    ] {
        let receipt = cancellation_receipt(descriptor.clone(), &json!({"state":state}));
        assert_eq!(
            receipt.error.as_ref().map(|error| error.code.as_str()),
            expected
        );
        let journal = super::super::Journal::from([(
            "0:exec".into(),
            super::super::JournalValue::Exec {
                native_exec: receipt,
                rev: 1,
                issued_rev: 0,
            },
        )]);
        assert_eq!(
            super::super::native_resume_journal(&journal, true, false, &[]).err(),
            expected
        );
    }
}

#[test]
fn native_main_integration_receipt_is_stamped_with_its_original_issue_revision() {
    let mut result = json!({
        "stable_exec_order":true,
        "pending":[{"key":"1:exec","kind":"exec","args":{"optionsHash":"synthetic"},"issued_rev":3}],
        "journal":{"0:log":{"ok":true,"value":null,"rev":5,"issued_rev":2}}
    });
    let answer: ExecJournal = serde_json::from_value(json!({"optionsHash":"synthetic"})).unwrap();
    record_exec_answer(&mut result, "1:exec", answer);
    let journal: super::super::Journal = serde_json::from_value(result["journal"].clone()).unwrap();
    assert_eq!(journal["1:exec"].revision(), 6);
    assert_eq!(journal["1:exec"].issued_revision(), 3);
    let saved = result.clone();
    record_exec_answer(
        &mut result,
        "1:exec",
        serde_json::from_value(json!({"optionsHash":"synthetic"})).unwrap(),
    );
    assert_eq!(
        result, saved,
        "reading the same completion must not stamp it a second time"
    );
}
