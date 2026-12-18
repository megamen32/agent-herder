use super::*;
use serde_json::json;

#[test]
fn one_root_per_batch_and_encoded_resource_paths() {
    let rows = [
        json!({"harness":"claude","id":"external-1"}),
        json!({"harness":"a","id":"a/b"}),
    ];
    let (state, _) = State::default().poll(&[], 0);
    let (_, changes) = state.poll(&rows, 1);
    assert_eq!(
        resources(&changes),
        [
            "herder://sessions/claude/external-1",
            "herder://sessions/claude/external-1/messages",
            "herder://sessions/a/a%2Fb",
            "herder://sessions/a/a%2Fb/messages",
            "herder://sessions"
        ]
    );
    assert!(resources(&[]).is_empty());
    let (_, out) = State::default().native(
        "a",
        &json!({"kind":"session.created","sessionId":"s"}),
        1,
        Launcher,
    );
    assert_eq!(
        resources(&[out.change.unwrap()]),
        ["herder://sessions", "herder://sessions/a/s"]
    );
}

#[test]
fn fingerprint_and_identity_are_separate() {
    let a = json!({"harness":"a","id":"s"});
    assert!(key(&Value::Null).is_none());
    for field in [
        "status",
        "title",
        "cwd",
        "lastActivity",
        "model",
        "needsPermission",
        "messageCount",
        "lastMessage",
        "permissionDetails",
        "hostId",
        "unrelated",
    ] {
        let mut b = a.clone();
        b[field] = json!(1);
        assert_eq!(key(&a), key(&b));
        assert_eq!(differs(&a, &b), !matches!(field, "hostId" | "unrelated"));
    }
}

#[test]
fn poll_echo_expires_and_is_scoped() {
    for (time, count) in [(7500, 1), (7501, 2)] {
        let (state, _) = State::default().poll(&[], 0);
        let (state, out) = state.native(
            "a",
            &json!({"sessionId":"s","kind":"session.created"}),
            0,
            Launcher,
        );
        assert_eq!(out.change.unwrap().action, Created);
        let rows = [
            json!({"harness":"a","id":"s"}),
            json!({"harness":"b","id":"s"}),
        ];
        assert_eq!(state.poll(&rows, time).1.len(), count);
    }
}

#[test]
fn completion_and_stop_are_not_delivery_receipts() {
    let start = json!({"nativeEventId":"span"});
    let mut state = State::default();
    let id = ("opencode".into(), "s".into());
    assert_eq!(
        state.receipt(&id, "turn.started", &start).as_deref(),
        Some("span")
    );
    assert_eq!(state.receipt(&id, "message.updated", &start), None);
    assert_eq!(
        state.receipt(&id, "turn.completed", &start).as_deref(),
        Some("span")
    );
    assert_eq!(state.receipt(&id, "turn.completed", &start), None);
    let mut event = json!({"sessionId":"s","kind":"turn.completed","nativeType":"turn/completed","completionState":{"turnId":"t"},"data":{"turnId":"t"}});
    let (state, out) = state.native("codex", &event, 1, Launcher);
    assert!(out.record_completion && out.observe_permission && out.observe_compact);
    assert_eq!(out.turn.as_deref(), Some("t"));
    event["data"]["automationStop"] = json!({"id":"stop","at":"now","reason":"human"});
    let (_, out) = state.native("codex", &event, 2, Launcher);
    assert!(out.clear_resume && out.turn.is_none());
    assert_eq!(out.route, Hold);
}

#[test]
fn active_permission_can_arrive_during_initial_scan_and_retry_after_failure() {
    let rows = [
        json!({"hostId":"h","harness":"opencode","id":"s","status":"needs_input","permissionDetails":{"id":"p"}}),
    ];
    let (p, batch) = Permissions::default().scan(Scan::Partial, &rows);
    assert!(batch.is_empty() && !p.initial_done);
    let (p, _) = p.scan(Scan::Initial, &[]);
    let (p, batch) = p.scan(Scan::Late, &rows);
    assert_eq!(batch, [0]);
    let (p, batch) = p.scan(Scan::Late, &rows);
    assert!(batch.is_empty());
    let p = p.finish(Scan::Late, false).finish(Scan::Initial, true);
    let (p, batch) = p.scan(Scan::Late, &rows);
    assert_eq!(batch, [0]);
    let p = p.finish(Scan::Late, true);
    let (p, batch) = p.scan(Scan::Late, &rows);
    assert!(batch.is_empty());
    let (p, _) = p.scan(Scan::Late, &[]);
    assert_eq!(p.scan(Scan::Late, &rows).1, [0]);
}

#[test]
fn native_and_initial_share_one_exact_notice_claim() {
    let mut event = json!({"kind":"permission.requested","sessionId":"s"});
    assert!(notice_key("h", "codex", &event).is_none());
    event["permissionId"] = json!("p");
    let exact = notice_key("h", "codex", &event).unwrap();
    let rows = [
        json!({"hostId":"h","harness":"codex","id":"s","needsPermission":true,"permissionDetails":{"id":"p"}}),
    ];
    let (p, send) = Permissions::default().claim(exact.clone());
    assert!(send);
    let (p, batch) = p.scan(Scan::Initial, &rows);
    assert_eq!(batch, [0]);
    let (p, send) = p.claim(exact.clone());
    assert!(!send);
    let p = p.finish(Scan::Initial, true);
    assert!(p.seen.contains(&exact));
    let (p, batch) = p.scan(Scan::Late, &rows);
    assert!(batch.is_empty());
    assert!(p.rejected(&exact).claim(exact).1);
}

#[test]
fn external_lifecycle_has_one_root_and_ordered_session_changes() {
    let a = json!({"harness":"claude","id":"external-1","status":"idle","messageCount":1});
    let b = json!({"harness":"claude","id":"other"});
    let (state, first) = State::default().poll(&[a.clone(), b], 0);
    assert!(first.is_empty());
    let mut running = a.clone();
    running["status"] = json!("running");
    running["messageCount"] = json!(2);
    running["lastActivity"] = json!("2026-09-06T00:01:00Z");
    let rows = [running, json!({"harness":"codex","id":"external-1"})];
    let (state, changes) = state.poll(&rows, 1);
    assert_eq!(
        changes.iter().map(|c| c.action).collect::<Vec<_>>(),
        [Changed, Created, Deleted]
    );
    assert_eq!(changes[0].session, ("claude".into(), "external-1".into()));
    assert!(changes.iter().all(|c| c.messages && c.source == "poll"));
    assert!(state.poll(&rows, 2).1.is_empty());
}

#[test]
fn native_is_immediate_without_advancing_inventory_and_poll_absorbs_echo() {
    let mut row = json!({"harness":"opencode","id":"external-1","status":"idle"});
    let (state, _) = State::default().poll(std::slice::from_ref(&row), 1);
    let event =
        json!({"sessionId":"external-1","kind":"message.updated","nativeType":"message.updated"});
    let (state, out) = state.native("opencode", &event, 5, Launcher);
    assert!(out.connected);
    let change = out.change.unwrap();
    assert_eq!(change.source, "native:opencode:message.updated");
    assert!(change.messages);
    assert_eq!(state.snapshot.as_ref().unwrap()[0], row);
    row["status"] = json!("running");
    let (state, changes) = state.poll(std::slice::from_ref(&row), 7505);
    assert!(changes.is_empty());
    assert!(state.poll(&[row], 7506).1.is_empty());
}

#[test]
fn disconnect_and_failure_have_only_one_owner() {
    let lost = json!({"kind":"process.disconnected"});
    let failed = json!({"kind":"turn.failed","sessionId":"child","data":{"turnId":"failed-turn"}});
    let (state, out) = State::default().native("codex", &lost, 1, Launcher);
    assert!(!out.connected && out.change.is_none());
    assert_eq!(out.route, Forward);
    let (_, out) = state.native("codex", &failed, 2, Launcher);
    assert_eq!(out.route, Forward);
    assert_eq!(out.turn.as_deref(), Some("failed-turn"));
    let (state, out) = State::default().native("codex", &failed, 1, Fallback);
    assert_eq!(out.route, Schedule);
    let (state, out) = state.native("codex", &failed, 2, Fallback);
    assert_eq!(out.route, Ignore);
    let started = json!({"kind":"turn.started","sessionId":"child"});
    let (state, out) = state.native("codex", &started, 3, Fallback);
    assert!(out.clear_resume);
    assert_eq!(
        state.native("codex", &failed, 4, Fallback).1.route,
        Schedule
    );
    assert_eq!(
        State::default()
            .native("codex", &failed, 1, Disabled)
            .1
            .route,
        Ignore
    );
}
