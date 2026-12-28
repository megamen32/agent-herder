use super::*;
use std::cell::Cell;

#[test]
fn callback_outcome_table() {
    for (finished, unsettled, sending, receipt, state, outcome) in [
        (false, true, false, None, "unknown", "delivered"),
        (false, false, false, None, "queued", "delivered"),
        (false, true, true, None, "sent", "delivered"),
        (
            true,
            false,
            false,
            Some("cloud_session_not_found"),
            "failed",
            "failed",
        ),
        (
            true,
            false,
            false,
            Some("unsupported"),
            "failed",
            "delivered",
        ),
        (true, false, false, None, "acked", "delivered"),
    ] {
        assert_eq!(callback_state(finished, unsettled, sending, receipt), state);
        assert_eq!(completed_outcome(receipt), outcome);
    }
}

#[test]
fn release_decision_table() {
    for (cloud, code, retry_at, expected) in [
        (true, "cloud_send_failed", None, (true, "failed")),
        (true, crate::application::claude_web_parent::CLOUD_MESSAGE_NOT_ACCEPTED, None, (false, "failed")),
        (true, "Socket is closed", None, (true, "failed")),
        (true, "cloud_sender_unreachable", None, (false, "failed")),
        (true, "cloud_send_failed", Some(42), (false, "retrying")),
        (false, "cloud_send_failed", None, (false, "failed")),
        (false, PARENT_BUSY, None, (false, "retrying")),
        (true, PARENT_BUSY, None, (false, "retrying")),
    ] {
        let error = ParentSinkError {
            code,
            retry_at,
            retry_after_ms: None,
            message: "detail".into(),
        };
        assert_eq!(release_decision(cloud, &error), expected);
    }
}

#[test]
fn ambiguous_cloud_error_is_recorded_without_allowing_replay() {
    let now = Cell::new(100);
    let mut core = CompletionCore::new(Writer::temporary().unwrap(), || now.get());
    let event = ChildCompletion {
        event_id: "error".into(),
        child: SessionRef("child".into()),
        parent: Some(SessionRef("claude-web:session_fixture".into())),
        confirmed: true,
        parent_stopped: false,
    };
    core.accept_payload(&event, json!({"message":"done"}))
        .unwrap();
    let lease = core.acquire_lease(&event, 1).unwrap();
    assert!(
        core.release(
            &event,
            lease,
            &ParentSinkError::unknown("cloud_send_failed")
        )
        .unwrap()
    );
    let (_, record) = core.load(&key(&event)).unwrap().unwrap();
    let attempt = record.attempt_log.last().unwrap();
    assert_eq!(attempt.finished_at, Some(100));
    assert_eq!(attempt.error.as_deref(), Some("cloud_send_failed"));
    assert_eq!(record.cloud_dispatch_unsettled, Some(true));
    let status = outbox_status(core.writer.connection(), &key(&event)).unwrap();
    assert_eq!(status["state"], "unknown");
    assert!(status.get("retry_at").is_none());
    now.set(10_000);
    assert!(core.acquire_lease(&event, 1).is_err());
}

#[test]
fn missing_cloud_session_is_final_failure() {
    let mut core = CompletionCore::new(Writer::temporary().unwrap(), || 100);
    let event = ChildCompletion {
        event_id: "missing".into(),
        child: SessionRef("child".into()),
        parent: Some(SessionRef("claude-web:session_fixture".into())),
        confirmed: true,
        parent_stopped: false,
    };
    core.accept_delivery(&event, json!({"message":"done"}))
        .unwrap();
    let lease = core.acquire_lease(&event, 1).unwrap();
    assert!(
        core.complete(
            &event,
            lease,
            Some(json!({"outcome":"cloud_session_not_found"}))
        )
        .unwrap()
    );
    let status = outbox_status(core.writer.connection(), &key(&event)).unwrap();
    assert_eq!(status["state"], "failed");
    assert_eq!(status["last_attempt"]["outcome"], "failed");
    assert_eq!(status["last_attempt"]["error"], "cloud_session_not_found");
    assert!(status.get("retry_at").is_none());
    assert!(core.acquire_lease(&event, 1).is_err());
}

#[test]
fn explicit_delivery_reuses_its_key_and_rejects_changed_content() {
    let mut core = CompletionCore::new(Writer::temporary().unwrap(), || 0);
    let event = ChildCompletion {
        event_id: "request-key".into(),
        child: SessionRef("cloud-delivery:caller".into()),
        parent: Some(SessionRef("claude-web:session_target".into())),
        confirmed: true,
        parent_stopped: false,
    };
    assert_eq!(
        core.accept_delivery(&event, json!({"message":"first"}))
            .unwrap(),
        Admission::Accepted
    );
    assert_eq!(
        core.accept_delivery(&event, json!({"message":"first"}))
            .unwrap(),
        Admission::Duplicate
    );
    assert_eq!(
        core.accept_delivery(&event, json!({"message":"changed"}))
            .unwrap(),
        Admission::Conflict
    );

    let large = ChildCompletion {
        event_id: "large-key".into(),
        ..event
    };
    assert_eq!(
        core.accept_delivery(&large, json!({"message":"x".repeat(61 * 1024)}))
            .unwrap(),
        Admission::TooLarge
    );
}

#[test]
fn cloud_dispatch_is_not_replayed_after_a_restart_without_an_ack() {
    let path = std::env::temp_dir().join(format!(
        "herder-cloud-callback-{}-{}.sqlite",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    drop(Writer::create_file(&path).unwrap());
    let now = Cell::new(100);
    let open = || CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
    let event = ChildCompletion {
        event_id: "native-turn".into(),
        child: SessionRef("native-child".into()),
        parent: Some(SessionRef("claude-web:session_fixture".into())),
        confirmed: true,
        parent_stopped: false,
    };
    let mut core = open();
    assert_eq!(
        core.accept_payload(&event, json!({"message":"completion"}))
            .unwrap(),
        Admission::Accepted
    );
    let dispatched = core.acquire_lease(&event, 600_000).unwrap();
    drop(core);
    now.set(700_000);
    let mut restarted = open();
    assert!(restarted.acquire_lease(&event, 600_000).is_err());
    assert!(
        restarted
            .complete(&event, dispatched, Some(json!({"ok":true})))
            .unwrap()
    );
    assert!(open().acquire_lease(&event, 600_000).is_err());

    let legacy = ChildCompletion {
        event_id: "legacy-turn".into(),
        ..event.clone()
    };
    restarted
        .accept_payload(&legacy, json!({"message":"legacy"}))
        .unwrap();
    restarted.acquire_lease(&legacy, 600_000).unwrap();
    let legacy_key = key(&legacy);
    let (revision, mut record) = restarted.load(&legacy_key).unwrap().unwrap();
    record.cloud_dispatch_unsettled = None;
    assert!(restarted.update(&legacy_key, revision, &record).unwrap());
    now.set(1_400_000);
    assert!(open().acquire_lease(&legacy, 600_000).is_err());

    let rejected = ChildCompletion {
        event_id: "rejected-turn".into(),
        ..event
    };
    restarted
        .accept_payload(&rejected, json!({"message":"retry"}))
        .unwrap();
    let rejected_lease = restarted.acquire_lease(&rejected, 600_000).unwrap();
    let rate_limit = ParentSinkError {
        code: "cloud_send_failed",
        retry_at: Some(1_410_000),
        retry_after_ms: None,
        message: "rate limited".into(),
    };
    assert!(
        restarted
            .release(&rejected, rejected_lease, &rate_limit)
            .unwrap()
    );
    assert!(open().acquire_lease(&rejected, 600_000).is_err());
    now.set(1_410_000);
    assert!(open().acquire_lease(&rejected, 600_000).is_ok());
    std::fs::remove_file(path).unwrap();
}

#[test]
fn a_long_retry_keeps_the_row_writable() {
    let path = std::env::temp_dir().join(format!(
        "herder-callback-retry-{}-{}.sqlite",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    drop(Writer::create_file(&path).unwrap());
    let now = Cell::new(100);
    let mut core = CompletionCore::new(Writer::open_file(&path).unwrap(), || now.get());
    let event = ChildCompletion {
        event_id: "offline-turn".into(),
        child: SessionRef("native-child".into()),
        parent: Some(SessionRef("claude-web:session_fixture".into())),
        confirmed: true,
        parent_stopped: false,
    };
    core.accept_payload(&event, json!({"message": "x".repeat(2000)}))
        .unwrap();
    let offline = ParentSinkError {
        code: "cloud_sender_unreachable",
        retry_at: None,
        retry_after_ms: None,
        message: "browser_chat_tool_error before send ".repeat(8),
    };
    for _ in 0..600 {
        let lease = core.acquire_lease(&event, 600_000).unwrap();
        assert!(core.release(&event, lease, &offline).unwrap());
        now.set(now.get() + 200_000);
    }
    let (_, record) = core.load(&key(&event)).unwrap().unwrap();
    assert_eq!(record.attempt_log.len(), ATTEMPT_LOG_LIMIT);
    assert_eq!(json!(record.attempts), json!(600));
    let lease = core.acquire_lease(&event, 600_000).unwrap();
    assert!(
        core.complete(&event, lease, Some(json!({"ok": true})))
            .unwrap()
    );
    std::fs::remove_file(path).unwrap();
}

fn busy_fixture_record() -> Record {
    // Older records omit the occupancy marker. Decoding must retain the old meaning.
    serde_json::from_value(json!({
        "item": {"child":"child","parent":"parent","event_id":"turn","request_key":"key","payload":{}},
        "created_at":100,"attempts":0,"ready_at":200,"finished":false,"receipt":null
    })).unwrap()
}

#[test]
fn deferred_busy_notice_policy_preserves_real_failure_evidence() {
    for (marked, error, expected) in [
        (false, None, true),
        (true, None, false),
        (true, Some(PARENT_BUSY), false),
        (true, Some("delivery_unconfirmed"), true),
        (true, Some("delivery_refused"), true),
    ] {
        let mut record = busy_fixture_record();
        assert!(!record.parent_busy);
        record.parent_busy = marked;
        if let Some(error) = error {
            record.attempt_log.push(AttemptRecord {
                attempt: 1, started_at: 100, finished_at: Some(110),
                outcome: "failed".into(), error: Some(error.into()),
            });
        }
        assert_eq!(needs_overdue_notice(&record, 400_100, 300_000), expected);
        assert!(!needs_overdue_notice(&record, 200, 300_000));
    }
}

#[test]
fn busy_deferral_requires_an_exact_due_unsettled_free_row() {
    for (parent, now, finished, unsettled, in_flight, expected) in [
        ("parent", 200, false, false, false, true),
        ("other", 200, false, false, false, false),
        ("parent", 199, false, false, false, false),
        ("parent", 200, true, false, false, false),
        ("parent", 200, false, true, false, false),
        ("parent", 200, false, false, true, false),
    ] {
        let mut record = busy_fixture_record();
        record.finished = finished;
        record.cloud_dispatch_unsettled = Some(unsettled);
        if in_flight {
            record.attempt_log.push(AttemptRecord {
                attempt: 1, started_at: 100, finished_at: None,
                outcome: "sending".into(), error: None,
            });
        }
        assert_eq!(can_defer_busy(&record, &SessionRef(parent.into()), now), expected);
    }
}

#[test]
fn only_explicitly_unsettled_cloud_rows_are_refused_without_store_lookup() {
    for (parent, unsettled, expected) in [
        ("claude-web:parent", Some(true), true),
        ("claude-web:parent", Some(false), false),
        ("claude-web:parent", None, false),
        ("callback-parent:opencode:host:parent", Some(true), false),
    ] {
        let mut record = busy_fixture_record();
        record.item.parent = SessionRef(parent.into());
        record.cloud_dispatch_unsettled = unsettled;
        assert_eq!(must_refuse_unsettled_cloud(&record), expected);
    }
}


#[test]
fn proven_plan_refusal_retries_but_socket_closed_stays_unknown() {
    let now = Cell::new(100);
    let mut core = CompletionCore::new(Writer::temporary().unwrap(), || now.get());
    let plan = ChildCompletion {
        event_id: "plan-refusal".into(),
        child: SessionRef("child-plan".into()),
        parent: Some(SessionRef("claude-web:session_plan".into())),
        confirmed: true,
        parent_stopped: false,
    };
    core.accept_payload(&plan, json!({"message":"plan"})).unwrap();
    let lease = core.acquire_lease(&plan, 600_000).unwrap();
    assert!(core.release(
        &plan,
        lease,
        &ParentSinkError::unknown(crate::application::claude_web_parent::CLOUD_MESSAGE_NOT_ACCEPTED),
    ).unwrap());
    let (_, record) = core.load(&key(&plan)).unwrap().unwrap();
    assert_eq!(record.cloud_dispatch_unsettled, Some(false));
    now.set(1_099);
    assert!(core.acquire_lease(&plan, 600_000).is_err());
    now.set(1_100);
    let lease = core.acquire_lease(&plan, 600_000).unwrap();
    assert!(core.complete(&plan, lease, Some(json!({"ok":true}))).unwrap());
    assert!(core.acquire_lease(&plan, 600_000).is_err());

    let socket = ChildCompletion {
        event_id: "socket-closed".into(),
        child: SessionRef("child-socket".into()),
        parent: Some(SessionRef("claude-web:session_socket".into())),
        confirmed: true,
        parent_stopped: false,
    };
    core.accept_payload(&socket, json!({"message":"socket"})).unwrap();
    let lease = core.acquire_lease(&socket, 600_000).unwrap();
    assert!(core.release(
        &socket,
        lease,
        &ParentSinkError::unknown("Socket is closed"),
    ).unwrap());
    now.set(9_999_999);
    assert!(core.acquire_lease(&socket, 600_000).is_err());
}
