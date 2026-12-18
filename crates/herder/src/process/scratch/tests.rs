use super::*;
#[test]
fn a_receipt_published_between_snapshots_conservatively_keeps_the_peak() {
    let receipt = CompletionReceipt {
        execution_ref: "exec-one".into(),
        node_ref: "node".into(),
        reason: CompletionReason::Exited,
        started_at_unix_ms: Some(1),
        finished_at_unix_ms: 2,
        exit_code: Some(0),
        signal: None,
        descendant_failure: false,
        tree_complete: true,
        process_may_be_running: false,
        evidence_source: "original-tree".into(),
        stdout_path: "/store/stdout".into(),
        stderr_path: "/store/stderr".into(),
        detail: None,
        io_result: None,
    };
    // load_record saw no receipt; finish() published it before the second read.
    assert!(!reservation_stopped(None, Some(&receipt), "exec-one", "node").unwrap());
    assert!(reservation_stopped(Some(&receipt), Some(&receipt), "exec-one", "node").unwrap());
    assert!(reservation_stopped(None, Some(&receipt), "exec-other", "node").is_err());
    assert!(reservation_stopped(Some(&receipt), None, "exec-one", "node").is_err());
}
#[test]
fn unreadable_allocation_status_is_pending_not_proven_absent() {
    assert!(cleanup_is_pending(None, true, None));
    assert!(cleanup_is_pending(
        None,
        true,
        Some(&ScratchCleanupState::Marked)
    ));
    assert!(!cleanup_is_pending(Some(false), true, None));
    assert!(cleanup_is_pending(
        Some(true),
        true,
        Some(&ScratchCleanupState::Pending)
    ));
    assert!(!cleanup_is_pending(
        Some(true),
        true,
        Some(&ScratchCleanupState::Marked)
    ));
    assert!(!cleanup_is_pending(Some(true), false, None));
}
#[test]
fn only_typed_storage_errors_change_the_old_lease_classification() {
    assert_eq!(
        hook_failure_reason(&io::Error::other("ordinary renewal failure")),
        CompletionReason::LeaseLost
    );
    assert_eq!(
        hook_failure_reason(&failure(CompletionReason::StorageDenied, "budget")),
        CompletionReason::StorageDenied
    );
    assert_eq!(
        hook_failure_reason(&failure(CompletionReason::StoragePressure, "floor")),
        CompletionReason::StoragePressure
    );
}
#[test]
fn markers_must_belong_to_the_same_finished_reproducible_execution() {
    let marker = serde_json::json!({"version":1,"owner":"exec-one","state":"finished","reproducible":true,"delete_after":"2026-12-12T00:00:00Z"});
    assert!(valid_marker(&marker, "exec-one"));
    assert!(!valid_marker(&marker, "exec-other"));
    for (key, value) in [
        ("state", serde_json::json!("running")),
        ("reproducible", serde_json::json!(false)),
        ("delete_after", serde_json::json!("never")),
        ("path", serde_json::json!("/outside")),
    ] {
        let mut changed = marker.clone();
        changed[key] = value;
        assert!(!valid_marker(&changed, "exec-one"));
    }
}
#[test]
fn marker_recovery_is_bound_to_the_original_attempt_and_retention() {
    let attempt = MarkerAttempt {
        started_at_unix_ms: 10_000,
        expected_delete_after_unix_ms: 20_000,
    };
    let marker = Marker {
        sha256: "receipt".into(),
        delete_after_unix_ms: 20_050,
        modified_at_unix_ms: 10_050,
    };
    assert!(marker_matches_attempt(&marker, &attempt, 9_000));
    assert!(!marker_matches_attempt(
        &Marker {
            modified_at_unix_ms: 100,
            ..marker
        },
        &attempt,
        9_000
    ));
    let stale_deadline = Marker {
        sha256: "old".into(),
        delete_after_unix_ms: 5_000,
        modified_at_unix_ms: 10_050,
    };
    assert!(!marker_matches_attempt(&stale_deadline, &attempt, 9_000));
    let extended_deadline = Marker {
        delete_after_unix_ms: 81_000,
        ..stale_deadline
    };
    assert!(!marker_matches_attempt(&extended_deadline, &attempt, 9_000));
}
#[test]
fn request_has_no_caller_selected_cleanup_path() {
    assert!(
        serde_json::from_value::<ScratchRequest>(
            serde_json::json!({"policy_ref":"owned","peak_bytes":1,"root":"/arbitrary"})
        )
        .is_err()
    );
    assert!(
        ScratchRequest {
            policy_ref: "owned".into(),
            peak_bytes: 0
        }
        .validate()
        .is_err()
    );
}
#[test]
fn installed_roots_must_be_disjoint_and_on_the_same_filesystem() {
    let policy = ScratchPolicy {
        version: 1,
        policy_ref: "owned".into(),
        execution_store: DirectoryIdentity {
            path: "/owned/executions".into(),
            device: 1,
            inode: 2,
        },
        scratch_root: DirectoryIdentity {
            path: "/owned/.tmp/expiring".into(),
            device: 1,
            inode: 3,
        },
        minimum_available_bytes: 1,
        max_task_bytes: 2,
        max_reserved_bytes: 4,
        retention_hours: 24,
        marker_program: "/usr/local/libexec/marker.py".into(),
        marker_sha256: "a".repeat(64),
    };
    assert!(policy.validate().is_ok());
    let mut nested = policy.clone();
    nested.execution_store.path = "/owned/.tmp/expiring/executions".into();
    assert!(nested.validate().is_err());
    let mut containing = policy.clone();
    containing.execution_store.path = "/owned".into();
    assert!(containing.validate().is_err());
    let mut other_device = policy.clone();
    other_device.scratch_root.device = 2;
    assert!(other_device.validate().is_err());
    let mut arbitrary = policy.clone();
    arbitrary.scratch_root.path = "/owned/arbitrary".into();
    assert!(arbitrary.validate().is_err());
    let mut removable_finalizer = policy.clone();
    removable_finalizer.marker_program = policy.scratch_root.path.join("marker.py");
    assert!(removable_finalizer.validate().is_err());
}
