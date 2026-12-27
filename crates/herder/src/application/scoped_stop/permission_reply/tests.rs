use super::*;
#[test]
fn retained_decision_table_preserves_replay_precedence() {
    let cases = [
        (None, Some("admitted"), RetainedDecision::Fresh),
        (None, None, RetainedDecision::Fresh),
        (
            Some(("old", Some("{\"state\":\"request_gone\"}"))),
            Some("different"),
            RetainedDecision::Refuse("not_attempted"),
        ),
        (
            Some(("old", Some("not JSON"))),
            Some("different"),
            RetainedDecision::Refuse("not_attempted"),
        ),
        (
            Some(("old", Some("{\"state\":\"request_gone\"}"))),
            None,
            RetainedDecision::Refuse("unknown"),
        ),
        (
            Some(("old", Some("{\"state\":\"request_gone\"}"))),
            Some("old"),
            RetainedDecision::Replay(json!({"state":"request_gone"})),
        ),
        (
            Some(("old", Some("{\"state\":\"unknown\"}"))),
            Some("old"),
            RetainedDecision::Replay(json!({"state":"unknown"})),
        ),
        (
            Some(("old", None)),
            Some("old"),
            RetainedDecision::Refuse("unknown"),
        ),
        (
            Some(("old", Some("not JSON"))),
            Some("old"),
            RetainedDecision::Refuse("unknown"),
        ),
        (
            Some(("old", Some("null"))),
            Some("old"),
            RetainedDecision::Replay(Value::Null),
        ),
    ];
    for (previous, payload, expected) in cases {
        assert_eq!(decide_retained(previous, payload), expected);
    }
}

#[test]
fn pending_decision_table_preserves_before_claim_outcomes() {
    let cases = [
        (
            true,
            false,
            None,
            None,
            PendingDecision::Refuse("unsupported"),
        ),
        (
            true,
            true,
            Some("same"),
            Some("same"),
            PendingDecision::Refuse("unsupported"),
        ),
        (
            false,
            true,
            Some("old"),
            None,
            PendingDecision::Refuse("not_attempted"),
        ),
        (false, false, None, Some("current"), PendingDecision::Show),
        (
            false,
            false,
            Some("old"),
            Some("current"),
            PendingDecision::Show,
        ),
        (
            false,
            true,
            Some("old"),
            Some("current"),
            PendingDecision::Changed,
        ),
        (false, true, None, Some("current"), PendingDecision::Changed),
        (
            false,
            true,
            Some("current"),
            Some("current"),
            PendingDecision::Send,
        ),
    ];
    for (held, has_payload, expected_hash, observed_hash, expected) in cases {
        assert_eq!(
            decide_pending(held, has_payload, expected_hash, observed_hash),
            expected
        );
    }
}

#[test]
fn native_actionability_only_exact_unique_pending() {
    let target = Target {
        host_id: "h".into(),
        harness: "opencode".into(),
        session_id: "s".into(),
    };
    let raw = json!({"target":target,"scope":"session","canSetMode":true,"observedAt":"2026-12-25T00:00:00Z","pendingRequests":[{"id":"p","canRespond":true,"toolName":"Fixture tool","command":"printf fixture"}]});
    assert!(select(raw.clone(), &target, Some("p")).is_ok());
    assert_eq!(
        select(raw.clone(), &target, Some("q")).unwrap_err(),
        NoSelection {
            state: "stale",
            pending_count: Some(1)
        }
    );
    let mut bad = raw.clone();
    bad["target"]["hostId"] = json!("other");
    assert_eq!(
        select(bad, &target, Some("p")).unwrap_err().state,
        "unavailable"
    );
    assert_eq!(select(raw.clone(), &target, None).unwrap().id, "p");
    let mut bad = raw;
    bad["pendingRequests"] = json!([{"id":"p","canRespond":true},{"id":"p","canRespond":true}]);
    assert_eq!(
        select(bad.clone(), &target, Some("p")).unwrap_err().state,
        "unavailable"
    );
    assert_eq!(
        select(bad, &target, None).unwrap_err(),
        NoSelection {
            state: "unavailable",
            pending_count: None
        }
    );
    assert!(!valid_id("../x"));
}
#[test]
fn first_replyable_preserves_source_order_and_all_pending_count() {
    let target = Target {
        host_id: "h".into(),
        harness: "opencode".into(),
        session_id: "s".into(),
    };
    let raw = json!({"target":target,"scope":"session","canSetMode":false,"observedAt":"2026-12-25T00:00:00Z","pendingRequests":[
        {"id":"native","canRespond":false,"command":"native"},
        {"id":"b","canRespond":true,"command":"second"},
        {"id":"a","canRespond":true,"command":"third"}]});
    let first = select(raw.clone(), &target, None).unwrap();
    assert_eq!(
        (first.id.as_str(), first.position, first.pending_count),
        ("b", 2, 3)
    );
    assert_eq!(
        select(raw.clone(), &target, Some("a")).unwrap_err(),
        NoSelection {
            state: "unsupported",
            pending_count: Some(3)
        }
    );
    let mut after = raw.clone();
    after["pendingRequests"].as_array_mut().unwrap().remove(1);
    let exact = select(after, &target, Some("a")).unwrap();
    assert_eq!(
        (exact.id.as_str(), exact.position, exact.pending_count),
        ("a", 2, 2)
    );
    let missing = select(raw.clone(), &target, Some("missing")).unwrap_err();
    assert_eq!(
        missing,
        NoSelection {
            state: "stale",
            pending_count: Some(3)
        }
    );
    let mut missing_detail = raw.clone();
    missing_detail["pendingRequests"][1]["command"] = json!(" ");
    assert_eq!(select(missing_detail, &target, None).unwrap().id, "a");
    let mut unavailable = raw;
    unavailable["pendingRequests"] = json!([{"id":"native","canRespond":false}]);
    assert_eq!(
        select(unavailable, &target, None).unwrap_err(),
        NoSelection {
            state: "unsupported",
            pending_count: Some(1)
        }
    );
}
#[test]
fn meaningful_plain_text_is_bounded_without_truncating_the_binding() {
    for (detail, valid) in [
        (
            json!({"toolName":"Fixture","command":"printf \nfixture"}),
            true,
        ),
        (json!({"reason":"  "}), false),
        (json!({"command":"x".repeat(8193)}), false),
        (json!({"command":"\u{202e}fixture"}), false),
        (json!({"command":"a\u{0000}b"}), false),
        (json!({"command":"<literal>"}), true),
    ] {
        let detail: PermissionReplyDetail = serde_json::from_value(detail).unwrap();
        assert_eq!(detail.valid(), valid);
    }
}
#[test]
fn only_exact_typed_receipt_proves_disappearance() {
    let target = Target {
        host_id: "h".into(),
        harness: "opencode".into(),
        session_id: "s".into(),
    };
    let raw = json!({"ok":true,"sessionId":"s","permissionReplyReceipt":{"receiptType":"permission-reply-readback-v1","sessionId":"s","permissionId":"p","response":"allow","acknowledged":true,"state":"request_gone"}});
    assert!(confirmed(&raw, &target, "p", "allow"));
    for (key, value) in [
        ("sessionId", json!("foreign")),
        ("permissionId", json!("other")),
        ("response", json!("deny")),
        ("acknowledged", json!(false)),
        ("state", json!("unknown")),
    ] {
        let mut wrong = raw.clone();
        wrong["permissionReplyReceipt"][key] = value;
        assert!(!confirmed(&wrong, &target, "p", "allow"));
    }
    assert!(!confirmed(&json!({"ok":true}), &target, "p", "allow"));
}
