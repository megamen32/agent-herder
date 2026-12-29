use super::*;
use Op::*;

const CAPS: HarnessCaps = HarnessCaps { harness: String::new(), stop_hook_ingress: None, single_turn: false, idle_continuation: false, one_continue_in_a_row: false, gen_ui_handoff: false, quick_snapshot: false, quick_snapshot_or_native: false, quick_no_list: false, quick_direct_first: false, quick_direct_only: false, full_list: false, quick_skip_models: false, native_parent: false, live_empty_valid: false, live_empty_complete: false, live_cache: false, observed_cli_output: false, no_session_convert: false, cold_transport_recovery: false, cold_error_recovery: false, cold_capacity_recovery: false, cold_interrupted_recovery: false, cold_busy_queue: false, turn_receipt: false, external_receipts: false, foreign_draft_warnings: false, scan_workspaces: false, exclusive_writer: false, native_workflow_turns: false, model_at_create: false, notice_hold: false, send_diagnostics: false, preclick_diagnostics: false, callback_alias: None, cloud_parent_host: None, quota_provider: None, quota_wait: false, quota_operator: false, quota_retry_429: false, quota_continuation_prefix: None, stop_fence: true, stop_check_idle: true, observe_held: true, adopt_running: true, resume_loaded: false, retry_busy_writer: true, fleet_bypass: false, operator_question: false, semantic_recovery: true, suppress_nonpersonal_notice: false, quota_fallback: false, inventory: true, native_inventory: true, reconcile_inventory: true, settle_completed: true, idle_session_costs: false };
const ZCAPS: HarnessCaps = HarnessCaps { harness: String::new(), stop_hook_ingress: None, single_turn: false, idle_continuation: false, one_continue_in_a_row: false, gen_ui_handoff: false, quick_snapshot: false, quick_snapshot_or_native: false, quick_no_list: false, quick_direct_first: false, quick_direct_only: false, full_list: false, quick_skip_models: false, native_parent: false, live_empty_valid: false, live_empty_complete: false, live_cache: false, observed_cli_output: false, no_session_convert: false, cold_transport_recovery: false, cold_error_recovery: false, cold_capacity_recovery: false, cold_interrupted_recovery: false, cold_busy_queue: false, turn_receipt: false, external_receipts: false, foreign_draft_warnings: false, scan_workspaces: false, exclusive_writer: false, native_workflow_turns: false, model_at_create: false, notice_hold: false, send_diagnostics: false, preclick_diagnostics: false, callback_alias: None, cloud_parent_host: None, quota_provider: None, quota_wait: false, quota_operator: false, quota_retry_429: false, quota_continuation_prefix: None, stop_fence: true, stop_check_idle: true, observe_held: true, adopt_running: false, resume_loaded: true, retry_busy_writer: false, fleet_bypass: true, operator_question: false, semantic_recovery: true, suppress_nonpersonal_notice: false, quota_fallback: true, inventory: true, native_inventory: true, reconcile_inventory: true, settle_completed: false, idle_session_costs: false };
const C: Call = Call {
    caps: &CAPS,
    provider: "codex",
    id: "parent",
    human: false,
    message: "continue",
    input_id: Some("once"),
    expected_cwd: None,
    requested_at: None,
    autopilot: false,
};

#[test]
fn stop_policy_follows_declared_capabilities_not_provider_name() {
    let no_caps = HarnessCaps::default();
    for (name, caps, idle) in [("codex", &no_caps, false), ("other", &CAPS, true), ("other", &ZCAPS, true)] {
        let steps = plan(Call { provider: name, caps, ..C }, Stop);
        assert_eq!(steps.contains(&CheckIdle), idle);
        assert_eq!(steps.contains(&BlockLocal), idle);
    }
}

#[test]
fn stop_fence_survives_failure_and_archive() {
    for op in [Cancel, Terminate] {
        let p = plan(Call { provider: "opencode", ..C }, op);
        assert_eq!(&p[..6], [BlockLocal, ClearResume, Hold, InspectTurn, BindHold, Forget]);
        assert_eq!(&p[6..], [RequireAdapter, RequireCapability(op), Native(op)]);
        assert!(finish_control(op, false).is_empty());
    }
    assert_eq!(bind_turn(Some("active"), Some("native")), Some("active"));
    assert_eq!(bind_turn(None, Some("native")), Some("native"));
    assert_eq!(finish_control(Terminate, true), [Forget, Deleted]);
    assert_eq!(plan(C, Archive), [RequireCapability(Archive), Lookup, CheckArchive]);
    for status in ["idle", "stopped"] {
        assert_eq!(archive(Some(status), false), Native(Archive));
        assert!(matches!(archive(Some(status), true), Refuse(_)));
    }
    for status in [None, Some("running")] {
        assert!(matches!(archive(status, false), Refuse(_)));
    }
    assert_eq!(finish_control(Archive, true), [Forget, Changed]);
}

#[test]
fn fresh_prompt_needs_no_blocked_runtime_read() {
    assert!(!fenced(&HarnessCaps::default()));
    assert!(release(&HarnessCaps::default(), false, false).is_empty());
    assert!(release(&ZCAPS, true, true).is_empty());
    assert_eq!(release(&ZCAPS, true, false), [Release]);
    assert_eq!(clear_local(false, true), None);
    assert_eq!(clear_local(false, false), Some(ClearLocal));
    assert_eq!(clear_local(true, true), Some(ClearLocal));
}

#[test]
fn queued_human_checks_even_cleared_stops_before_release() {
    let c = Call { human: true, requested_at: Some(10), expected_cwd: Some("/work"), ..C };
    assert_eq!(
        plan(c, Send),
        [
            RequireAdapter,
            BindWorkspace("parent", "/work"),
            Observe,
            CheckHistory(10),
            Lookup,
            Observe,
            Release,
            Inject,
            CheckHeld,
            Native(Send)
        ]
    );
    assert!(stale(10, &[11, 5]));
    assert!(stale(10, &[10]));
    assert!(!stale(10, &[9]));
}

#[test]
fn unknown_busy_writer_only_reads_receipt() {
    let gate = Admit("autopilot-send");
    let c = Call { autopilot: true, ..C };
    assert_eq!(
        plan(c, Send),
        [
            RequireAdapter,
            Admit("autopilot-send"),
            CheckDisarm,
            Lookup,
            Observe,
            CheckHeld,
            Inject,
            CheckHeld,
            gate,
            Native(Send)
        ]
    );
    let mut r = json!({"ok":false,"error":"Already has an active writer"});
    assert_eq!(sent(c, Send, true, &r), [Admit("autopilot-send"), Defer("continue")]);
    assert!(sent(c, Resume, true, &r).is_empty());
    assert!(sent(Call { human: true, ..c }, Send, true, &r).is_empty());
    r["admissionUnknown"] = json!(true);
    assert_eq!(sent(c, Send, true, &r), [Query("parent", "once".into(), None)]);
    assert_eq!(sent(Call { input_id: None, ..c }, Send, true, &Value::Null), [Ambiguous]);
}

#[test]
fn admitted_is_not_turn_completion() {
    let r = json!({"ok":false,"admitted":true,"pending":true,"nonRetryable":true,"error":"failed"});
    assert_eq!(sent(C, Resume, true, &r), [Arm { pending: true, failure: Some("failed") }, Changed]);
    assert_eq!(sent(C, Send, false, &r), [Changed]);
}

#[test]
fn duplicate_answer_queries_same_native_identity_only() {
    let q = receipt(C, "abc", true);
    assert_eq!(bound_answer(C, "abc", false, true), [receipt(C, "abc", true)]);
    let fresh = Call { requested_at: Some(12), ..C };
    assert_eq!(bound_answer(fresh, "abc", true, false), [Ambiguous]);
    let first = bound_answer(fresh, "abc", false, true);
    assert_eq!(first[0], BindInput(resume_id("abc")));
    assert_eq!(first[1..], plan(Call { human: true, ..fresh }, Send));
    assert_eq!(q, Query("parent", "herder-resume-ba7816bf8f01cfea414140de5dae2223".into(), None));
    assert_eq!(q, receipt(C, "abc", true));
    assert_ne!(q, receipt(C, "other", true));
    assert_eq!(receipt(C, "abc", false), Ambiguous);
    assert_eq!(receipt(Call { provider: "hermes", ..C }, "abc", true), q);
    let caps = HarnessCaps { external_receipts: true, ..Default::default() };
    assert_eq!(receipt(Call { caps: &caps, ..C }, "abc", true), Ambiguous);
    assert_eq!(reconcile(None), Ambiguous);
    assert_eq!(reconcile(Some("unknown")), Ambiguous);
    assert_eq!(reconcile(Some("admitted")), Accepted);
}

#[test]
fn loaded_zcode_preserves_queue_and_codex_adopts() {
    let z = Call { provider: "zcode", caps: &ZCAPS, human: true, ..C };
    for running in [true, false] {
        assert_eq!(
            resume(z, running, true, true),
            [Lookup, Inject, CheckHeld, Queue { human: true, input_id: Some("once") }]
        );
    }
    assert_eq!(resume(z, false, false, true), [Native(Resume)]);
    assert!(resume(Call { message: "", ..z }, true, true, true).is_empty());
    let c = Call { message: "", human: true, ..C };
    assert_eq!(resume(c, true, false, true), [Adopt, Changed]);
    assert_eq!(continuation(c, Reload::Confirmed), [Changed]);
    assert!(continuation(C, Reload::Failed).is_empty());
    assert_eq!(continuation(C, Reload::Unknown), [Ambiguous]);
    assert_eq!(plan(C, Resume), [RequireAdapter, Admit("resume"), CheckDisarm, CheckHeld, InspectResume]);
    assert_eq!(resume(C, false, false, true), [Admit("resume"), Native(Resume)]);
    assert_eq!(
        continuation(C, Reload::Confirmed),
        [Admit("send"), Lookup, Inject, CheckHeld, Admit("send"), Queue { human: false, input_id: Some("once") }]
    );
}

#[test]
fn abort_cancels_native_parent_then_distinct_late_child() {
    assert_eq!(
        plan(C, Recover),
        [
            CheckAbort,
            RequireAdapter,
            Admit("create"),
            CheckHeld,
            WatchAbort,
            CheckAbort,
            Admit("create"),
            RequireCapability(Recover),
            Native(Recover),
            UnwatchAbort
        ]
    );
    assert_eq!(abort(C, true, None), [AbortNative(Cancel, "parent")]);
    assert_eq!(abort(C, false, None), [AbortNative(Stop, "parent")]);
    assert_eq!(abort(C, true, Some(&json!({"sessionId":"parent"}))), [Aborted]);
    assert_eq!(abort(C, true, Some(&json!({"sessionId":"child"}))), [AbortNative(Cancel, "child"), Aborted]);
}

#[test]
fn recovery_records_before_publish() {
    let old = json!({"transportGeneration":3});
    let r = json!({"ok":true,"sessionId":"child"});
    let p = recovered(C, "native", Some(&old), &r, "now");
    assert!(matches!(&p[..], [RecordRecovery(row),Spawn(child),Created("child")]
        if row["transportGeneration"] == 4 && row["recoveryAttempts"] == 1
        && child["parentKey"] == "codex:parent"));
    let failed = json!({"ok":false,"error":"lost"});
    assert!(matches!(&recovered(C,"native",Some(&old),&failed,"now")[..],
        [RecordRecovery(row)] if row["lastError"] == "lost"));
}

#[test]
fn stop_before_native_even_on_idle() {
    let c = Call { message: "", ..C };
    assert_eq!(
        plan(c, Op::Stop),
        [BlockLocal, ClearResume, Hold, InspectTurn, BindHold, Forget, RequireAdapter, CheckIdle]
    );
    assert_eq!(stop_idle("idle", false), vec![Forget, Changed]);
    assert_eq!(stop_idle("running", false), vec![Native(Op::Stop)]);
    assert_eq!(stop_idle("idle", true), vec![Native(Op::Stop)]);
}
