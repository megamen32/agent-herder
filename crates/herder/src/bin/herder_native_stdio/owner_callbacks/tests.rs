use super::*;
use herder::domain::address::SessionRef;

#[test]
fn callback_stamp_limits_revision_retries_and_resets_on_a_new_native_stamp() {
    use IndexEnrichment::{Applied, RevisionConflict, Unavailable};
    let stamp = |native, conflicts, pending| CallbackStamp {
        native,
        revision_conflicts: conflicts,
        busy_attempts: 0,
        retry_pending: pending,
    };
    for (previous, native, outcome, expected) in [
        (None, 7, RevisionConflict, stamp(7, 1, true)),
        (Some(stamp(7, 0, false)), 7, RevisionConflict, stamp(7, 1, true)),
        (Some(stamp(7, 1, true)), 7, RevisionConflict, stamp(7, 2, true)),
        (Some(stamp(7, 2, true)), 7, RevisionConflict, stamp(7, 3, false)),
        (Some(stamp(7, 3, false)), 7, RevisionConflict, stamp(7, 4, false)),
        (Some(stamp(7, u8::MAX, false)), 7, RevisionConflict, stamp(7, u8::MAX, false)),
        (Some(stamp(7, 3, false)), 8, RevisionConflict, stamp(8, 1, true)),
        (Some(stamp(7, 1, true)), 7, Applied, stamp(7, 0, false)),
        (Some(stamp(7, 2, true)), 7, Unavailable, stamp(7, 0, false)),
        (None, 7, Applied, stamp(7, 0, false)),
        (None, 7, Unavailable, stamp(7, 0, false)),
    ] {
        let actual = callback_stamp(previous, native, outcome);
        assert_eq!(actual, expected, "previous={previous:?}, native={native}, outcome={outcome:?}");
        let seen = HashMap::from([("child", actual)]);
        assert_eq!(unchanged(&seen, &"child", Some(&native)), !expected.retry_pending);
        assert!(!unchanged(&seen, &"child", Some(&(native + 1))));
        assert!(!unchanged(&seen, &"other", Some(&native)));
        assert!(!unchanged(&seen, &"child", None));
    }
}

#[test]
fn callback_retry_admission_table() {
    use CallbackRetryAdmission::{Allow, Deny, ReadHolds};
    let cases = [
        (None, None, Allow),
        (Some(""), None, Allow),
        (Some("callback_delivery_failure"), None, Allow),
        (Some("Explicit_cloud_delivery"), None, Allow),
        (Some("explicit_cloud_delivery"), None, ReadHolds),
        (Some("explicit_cloud_delivery"), Some(Ok(true)), Allow),
        (Some("explicit_cloud_delivery"), Some(Ok(false)), Deny),
        (Some("explicit_cloud_delivery"), Some(Err(())), Deny),
        (Some("ordinary"), Some(Ok(false)), Allow),
        (Some("ordinary"), Some(Err(())), Allow),
    ];
    for (kind, hold_clear, expected) in cases {
        assert_eq!(
            callback_retry_admission(kind, hold_clear),
            expected,
            "kind={kind:?}, hold_clear={hold_clear:?}",
        );
    }
}

use std::cell::Cell;

#[test]
fn terminal_opencode_event_selects_its_session() {
    for kind in [
        "session.execution.succeeded",
        "session.execution.failed",
        "session.execution.interrupted",
    ] {
        assert_eq!(
            opencode_terminal_session(&json!({
                "type": kind,
                "data": {"sessionID": "ses_child"}
            })),
            Some("ses_child")
        );
    }
    assert_eq!(
        opencode_terminal_session(&json!({
            "type": "session.step.ended",
            "data": {"sessionID": "ses_child"}
        })),
        None
    );
}

#[test]
fn dirty_sessions_are_coalesced_until_taken() {
    let mut dirty = DirtySessions::default();
    let instance = InstanceRef {
        node: herder::domain::address::NodeRef("node".into()),
        instance_id: "instance".into(),
    };
    dirty.mark(&instance, "ses_child");
    dirty.mark(&instance, "ses_child");
    dirty.mark(&instance, "ses_other");

    assert_eq!(dirty.take().len(), 2);
    assert!(dirty.take().is_empty());
}

#[test]
fn fragmented_sse_frames_are_parsed_once() {
    let mut buffer = Vec::new();
    assert!(
        sse_events(
            &mut buffer,
            b"event: message\r\ndata: {\"type\":\"session.execution."
        )
        .is_empty()
    );
    let events = sse_events(
        &mut buffer,
        b"succeeded\",\"data\":{\"sessionID\":\"ses_child\"}}\r\n\r\n",
    );
    assert_eq!(events.len(), 1);
    assert_eq!(opencode_terminal_session(&events[0]), Some("ses_child"));
    assert!(buffer.is_empty());
}
// BEGIN shared causal fixture: also run unchanged on the extracted parent scan.
fn causal_scan(changed: &[bool]) -> (usize, usize, usize) {
    let auth = Cell::new(0);
    let control = Cell::new(0);
    let reads = Cell::new(0);
    for (index, changed) in changed.iter().copied().enumerate() {
        let _ = scan_work(
            changed && index < FULL_READ_BUDGET,
            true,
            || {
                auth.set(auth.get() + 1);
                Some(())
            },
            |_| !changed,
            |_| {
                control.set(control.get() + 1);
                false
            },
            |_| reads.set(reads.get() + 1),
        );
    }
    (auth.get(), control.get(), reads.get())
}
#[test]
fn causal_unchanged_rows_do_no_authorization_or_control_work() {
    assert_eq!(causal_scan(&[false; 20]), (0, 0, 0));
}
#[test]
fn causal_changed_rows_never_exceed_control_budget() {
    assert_eq!(causal_scan(&[true; 20]), (8, 8, 8));
}
// END shared causal fixture.
#[test]
fn removed_registration_readded_with_same_stamp_is_read_again() {
    let mut seen = HashMap::from([("child", CallbackStamp::settled(7))]);
    reconcile_seen(&mut seen, &HashSet::new());
    reconcile_seen(&mut seen, &HashSet::from(["child"]));
    let rows = [("child", !unchanged(&seen, &"child", Some(&7)), true)];
    let selected = select_candidates(&rows, &mut VecDeque::new());
    let auth = Cell::new(0);
    let reads = Cell::new(0);
    let _ = scan_work(
        selected.contains("child"),
        true,
        || {
            auth.set(auth.get() + 1);
            Some(())
        },
        |_| false,
        |_| false,
        |_| reads.set(reads.get() + 1),
    );
    assert_eq!((auth.get(), reads.get()), (1, 1));
}

#[test]
fn pending_registration_that_becomes_unchanged_is_removed() {
    let mut pending = VecDeque::new();
    let rows: Vec<_> = (0..9).map(|i| (i, true, true)).collect();
    select_candidates(&rows, &mut pending);
    assert_eq!(pending.front(), Some(&8));
    let rows: Vec<_> = (0..9).map(|i| (i, i != 8, true)).collect();
    assert!(!select_candidates(&rows, &mut pending).contains(&8));
    assert!(!pending.contains(&8));
}

#[test]
fn controlled_scan_bounds_actual_work_and_eventually_visits_every_row() {
    let rows: Vec<_> = (0..21).map(|id| (id, true, true)).collect();
    let mut pending = VecDeque::new();
    let mut visited = HashSet::new();
    for _ in 0..3 {
        let selected = select_candidates(&rows, &mut pending);
        assert!(selected.len() <= FULL_READ_BUDGET);
        visited.extend(selected);
    }
    assert_eq!(visited.len(), rows.len());
}

#[test]
fn fallback_scan_visits_every_changed_row_in_one_pass() {
    let rows: Vec<_> = (0..21).map(|id| (id, true, true)).collect();
    assert_eq!(
        select_candidates_with_budget(&rows, &mut VecDeque::new(), usize::MAX).len(),
        rows.len()
    );
}

#[test]
fn reactive_scan_does_not_reorder_legacy_pending_children() {
    let dirty = HashSet::new();
    let mut pending = VecDeque::from([9, 10]);
    let selected =
        select_for_scan(&[(1, true, true)], &mut pending, ScanKind::Reactive(&dirty));

    assert_eq!(selected, HashSet::from([1]));
    assert_eq!(pending, VecDeque::from([9, 10]));
    assert!(select_for_scan(&[(1, true, true)], &mut pending, ScanKind::InputPolling).is_empty());
    assert_eq!(pending, VecDeque::from([9, 10]));
}

#[test]
fn registration_keys_distinguish_same_child_parent_and_completion() {
    let parent = DeliveryPeer {
        host_id: "host".into(),
        harness: "codex".into(),
        native_session_id: "parent-a".into(),
    };
    let mut row = TrackedChild {
        input_intent: None,
        reference: "ref".into(),
        target: DeliveryPeer {
            native_session_id: "native".into(),
            ..parent.clone()
        },
        parent: parent.clone(),
        completion: None,
    };
    let key = |row: &TrackedChild| {
        registration_key(std::path::Path::new("db"), "generation", "owner", row)
    };
    let base = key(&row);
    row.parent.native_session_id = "parent-b".into();
    let other = key(&row);
    row.parent = parent.clone();
    row.completion = Some(CloudCompletion {
        sender: parent,
        turn_id: "turn".into(),
        name: None,
    });
    let explicit = key(&row);
    let seen = HashMap::from([(base.clone(), CallbackStamp::settled(7))]);
    assert!(unchanged(&seen, &base, Some(&7)));
    assert!(!unchanged(&seen, &other, Some(&7)));
    assert!(!unchanged(&seen, &explicit, Some(&7)));
    let selected = select_candidates(
        &[(other, true, true), (explicit, true, true)],
        &mut VecDeque::new(),
    );
    assert_eq!(selected.len(), 2);
}

#[test]
fn running_or_unauthorized_work_never_counts_as_a_full_read() {
    let reads = Cell::new(0);
    assert!(
        scan_work::<(), ()>(
            true,
            true,
            || None,
            |_| false,
            |_| false,
            |_| reads.set(reads.get() + 1)
        )
        .is_none()
    );
    assert!(
        scan_work(
            true,
            true,
            || Some(()),
            |_| false,
            |_| true,
            |_| reads.set(reads.get() + 1)
        )
        .is_none()
    );
    assert_eq!(reads.get(), 0);
}
#[test]
fn pending_queue_drops_removed_rows_and_moves_failed_rows_behind_waiters() {
    let rows: Vec<_> = (0..20).map(|i| (i, true, true)).collect();
    let mut pending = VecDeque::new();
    let first = select_candidates(&rows, &mut pending);
    assert!(first.contains(&0));
    // Simulate denied, invalid and cyclic rows: none completes a read.
    for id in first {
        let _ = scan_work::<(), ()>(
            true,
            true,
            || if id % 2 == 0 { None } else { Some(()) },
            |_| false,
            |_| true,
            |_| (),
        );
    }
    let next: Vec<_> = rows.into_iter().filter(|(id, _, _)| *id != 8).collect();
    let second = select_candidates(&next, &mut pending);
    assert!(!second.contains(&8));
    assert!(second.contains(&9));
    assert!(!second.contains(&0));
}

#[test]
fn uncontrolled_adapters_do_not_share_the_controlled_budget() {
    let reads = Cell::new(0);
    for _ in 0..16 {
        let _ = scan_work(
            true,
            false,
            || Some(()),
            |_| false,
            |_| panic!("control called"),
            |_| reads.set(reads.get() + 1),
        );
    }
    assert_eq!(reads.get(), 16);
}

#[test]
fn pending_registration_survives_reorder_and_new_arrivals() {
    let mut pending = VecDeque::new();
    let first: Vec<_> = (0..16).map(|i| (i, true, true)).collect();
    assert!(!select_candidates(&first, &mut pending).contains(&8));
    let second: Vec<_> = (8..24).map(|i| (i, true, true)).collect();
    assert!(select_candidates(&second, &mut pending).contains(&8));
}
#[test]
fn a_thread_without_a_stamp_is_always_read_and_a_known_stamp_is_read_once() {
    let child = SessionRef("session:child".into());
    let mut seen = HashMap::new();
    // No index row: the only safe choice is the full read.
    assert!(!unchanged(&seen, &child, None));
    assert!(!unchanged(&seen, &child, Some(&7)));
    seen.insert(child.clone(), CallbackStamp::settled(7));
    assert!(unchanged(&seen, &child, Some(&7)));
    assert!(!unchanged(&seen, &child, Some(&8)));
    assert!(!unchanged(
        &seen,
        &SessionRef("session:other".into()),
        Some(&7)
    ));
}

#[test]
fn adopted_parents_cannot_wake_each_other_in_a_cycle() {
    let parents = std::collections::HashMap::from([("a", "b"), ("b", "a"), ("leaf", "root")]);
    assert!(cyclic(&"a", &parents));
    assert!(!cyclic(&"leaf", &parents));
}

#[test]
fn spooled_enrollment_becomes_a_local_register_call() {
    let now = 1_800_000_000_000;
    let raw = json!({
        "action": "register", "instance_ref": "codex-100", "native_session_id": "019a",
        "request_key": "cloud-completion:019a:turn", "created_at_ms": now - 1000,
        "cloud_completion": {"sender": {"hostId": "claude-web", "harness": "claude",
            "nativeSessionId": "session_01abc"}, "turn_id": "turn", "name": "w1"},
    })
    .to_string();
    let SpoolEntry::Register {
        instance_ref,
        arguments,
    } = spool_entry(raw.as_bytes(), now)
    else {
        panic!("valid spool entry rejected");
    };
    assert_eq!(instance_ref, "codex-100");
    assert!(arguments.get("created_at_ms").is_none());
    let request = herder::mcp::catalog::dispatch("session_register", arguments)
        .expect("register request");
    assert!(matches!(
        request.request,
        herder::mcp::catalog::Request::Session(herder::mcp::catalog::Session::Register {
            cloud_completion: Some(_),
            ..
        })
    ));
    assert_eq!(
        spool_entry(raw.as_bytes(), now + SPOOL_MAX_AGE_MS + 2000),
        SpoolEntry::Drop("expired")
    );
    assert_eq!(
        spool_entry(b"not json", now),
        SpoolEntry::Drop("invalid_json")
    );
}

#[test]
fn only_a_sure_refusal_ends_a_callback_row() {
    for (code, ends) in [
        ("cloud_session_archived", true),
        ("cloud_session_needs_trusted_device", true),
        ("cloud_session_not_found", true),
        ("cloud_send_failed", false),
        ("cloud_send_timeout", false),
    ] {
        match refusal_ends_the_row(Err(ParentSinkError::unknown(code))) {
            Ok(receipt) => assert!(ends && receipt == Some(json!({"outcome":code})), "{code}"),
            Err(error) => assert!(!ends && error.code == code, "{code}"),
        }
    }
}
