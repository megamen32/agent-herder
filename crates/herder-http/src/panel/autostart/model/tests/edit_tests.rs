use super::*;

#[test]
fn runtime_missing_required_field_is_rejected() {
    let mut body = runtime_body();
    body.as_object_mut().unwrap().remove("pinActiveSessions");
    assert_eq!(parse_global(&body), Err(invalid(RUNTIME_REQUIRED)));
}
#[test]
fn set_runtime_applies_optional_fields_only_when_given() {
    let GlobalPut::Runtime(runtime) = parse_global(&runtime_body()).unwrap() else {
        panic!("runtime form");
    };
    let base = File {
        wait_for_quota: true,
        ..file()
    };
    let next = set_runtime(base, &runtime);
    assert!(
        next.wait_for_quota,
        "absent waitForQuota keeps the stored value"
    );
    assert_eq!(next.inventory_window_hours, 48);
    assert_eq!(next.judge_model, "judge");
}
#[test]
fn set_harness_writes_enabled_and_clears_quota() {
    let change = Change {
        enabled: Some(true),
        ..Change::default()
    };
    let once = set_harness(file(), "claude", &change, NOW).unwrap();
    assert_eq!(
        once.harnesses,
        vec![HarnessRow {
            harness: "claude".into(),
            enabled: true,
            updated_at: NOW.into(),
        }]
    );
    let again = set_harness(
        once,
        "claude",
        &Change {
            enabled: Some(false),
            ..Change::default()
        },
        LATER,
    )
    .unwrap();
    assert_eq!(again.harnesses.len(), 1, "upserts the same harness");
    assert!(!again.harnesses[0].enabled);
    let quota = set_harness(
        again,
        "claude",
        &Change {
            wait: Some(Some(true)),
            ..Change::default()
        },
        LATER,
    )
    .unwrap();
    assert_eq!(quota.wait_for_quota_harnesses.len(), 1);
    let cleared = set_harness(
        quota,
        "claude",
        &Change {
            wait: Some(None),
            ..Change::default()
        },
        LATER,
    )
    .unwrap();
    assert!(cleared.wait_for_quota_harnesses.is_empty());
}
#[test]
fn set_harness_fallback_inherits_existing_then_global() {
    let global = File {
        fallback_for_quota: true,
        ..file()
    };
    let first = set_harness(
        global,
        "claude",
        &Change {
            wait: Some(Some(true)),
            ..Change::default()
        },
        NOW,
    )
    .unwrap();
    assert!(
        first.wait_for_quota_harnesses[0].fallback_for_quota,
        "inherits global fallback"
    );
    let explicit_off = set_harness(
        first,
        "claude",
        &Change {
            wait: Some(Some(true)),
            fallback: Some(false),
            ..Change::default()
        },
        LATER,
    )
    .unwrap();
    assert!(!explicit_off.wait_for_quota_harnesses[0].fallback_for_quota);
    let kept = set_harness(
        explicit_off,
        "claude",
        &Change {
            wait: Some(Some(false)),
            ..Change::default()
        },
        LATER,
    )
    .unwrap();
    assert!(
        !kept.wait_for_quota_harnesses[0].fallback_for_quota,
        "inherits the existing row"
    );
}
#[test]
fn set_harness_rejects_thread_binding_fallback_and_invalid_harness() {
    let change = Change {
        wait: Some(Some(true)),
        fallback: Some(true),
        ..Change::default()
    };
    assert_eq!(
        set_harness(file(), "codex", &change, NOW),
        Err(invalid(CODEX_ORIGINAL_ONLY))
    );
    assert_eq!(
        set_harness(file(), "invalid/path", &Change::default(), NOW),
        Err(invalid(UNSUPPORTED_HARNESS))
    );
}
#[test]
fn set_session_upserts_by_cwd_and_fallback_chain() {
    let target = session("/w/app");
    let enabled = set_session(
        file(),
        &target,
        &Change {
            enabled: Some(true),
            ..Change::default()
        },
        NOW,
    )
    .unwrap();
    assert_eq!(enabled.sessions.len(), 1);
    assert_eq!(enabled.sessions[0].cwd, "/w/app");

    let other = session("/w/other");
    let two = set_session(
        enabled,
        &other,
        &Change {
            enabled: Some(false),
            ..Change::default()
        },
        NOW,
    )
    .unwrap();
    assert_eq!(two.sessions.len(), 2, "a different cwd is a different row");

    let with_harness_fallback = File {
        wait_for_quota_harnesses: vec![QuotaHarnessRow {
            harness: "zcode".into(),
            wait_for_quota: true,
            fallback_for_quota: true,
            updated_at: NOW.into(),
        }],
        ..file()
    };
    let quota = set_session(
        with_harness_fallback,
        &target,
        &Change {
            wait: Some(Some(true)),
            ..Change::default()
        },
        NOW,
    )
    .unwrap();
    assert!(
        quota.wait_for_quota_sessions[0].fallback_for_quota,
        "falls back to harness row"
    );
}
#[test]
fn delete_session_removes_every_cwd_alias() {
    let target = session("/w/app");
    let file = set_session(
        file(),
        &target,
        &Change {
            enabled: Some(true),
            wait: Some(Some(true)),
            ..Change::default()
        },
        NOW,
    )
    .unwrap();
    let other = set_session(
        file,
        &session("/w/x"),
        &Change {
            enabled: Some(true),
            ..Change::default()
        },
        NOW,
    )
    .unwrap();
    let cleared = delete_session(other, &target);
    assert!(cleared.sessions.iter().all(|r| r.session_id != "s1"));
    assert!(cleared.wait_for_quota_sessions.is_empty());
}
