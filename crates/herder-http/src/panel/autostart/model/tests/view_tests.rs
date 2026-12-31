use super::*;

#[test]
fn global_view_reports_source() {
    let persisted = global_view(&file(), true);
    assert_eq!(persisted["source"], "persisted");
    assert_eq!(persisted["waitForQuotaSource"], "global");
    let default = global_view(&file(), false);
    assert_eq!(default["source"], "default");
    assert_eq!(default["waitForQuotaSource"], "default");
}
#[test]
fn harness_view_sources_table() {
    let overridden = set_harness(
        file(),
        "claude",
        &Change {
            enabled: Some(false),
            ..Change::default()
        },
        NOW,
    )
    .unwrap();
    let cases = [
        (
            file(),
            false,
            "claude",
            json!({"enabled": true, "source": "default"}),
        ),
        (
            file(),
            true,
            "claude",
            json!({"enabled": true, "source": "global"}),
        ),
        (
            overridden.clone(),
            true,
            "claude",
            json!({"enabled": false, "source": "harness", "updatedAt": NOW}),
        ),
        (
            overridden,
            true,
            "zcode",
            json!({"enabled": true, "source": "global"}),
        ),
    ];
    for (file, persisted, harness, expected) in cases {
        let view = harness_view(&file, persisted, harness);
        for (key, value) in expected.as_object().unwrap() {
            assert_eq!(&view[key], value, "{harness} {key}");
        }
        assert_eq!(view["harness"], harness);
    }
}
#[test]
fn harness_view_forces_codex_fallback_off_and_reports_override() {
    let with_quota = File {
        wait_for_quota_harnesses: vec![QuotaHarnessRow {
            harness: "codex".into(),
            wait_for_quota: true,
            fallback_for_quota: true,
            updated_at: NOW.into(),
        }],
        ..file()
    };
    let view = harness_view(&with_quota, true, "codex");
    assert_eq!(view["fallbackForQuota"], false);
    assert_eq!(view["waitForQuotaSource"], "harness");
    assert_eq!(view["waitForQuotaOverride"], true);
    let plain = harness_view(&file(), true, "codex");
    assert!(plain.get("waitForQuotaOverride").is_none());
    assert_eq!(plain["waitForQuotaSource"], "global");
}
#[test]
fn session_view_newest_override_wins_and_tie_prefers_opt_out() {
    let base = file();
    let newer_on = File {
        sessions: vec![
            SessionRow {
                harness: "zcode".into(),
                session_id: "s1".into(),
                cwd: "/w/app".into(),
                enabled: false,
                updated_at: NOW.into(),
            },
            SessionRow {
                harness: "zcode".into(),
                session_id: "s1".into(),
                cwd: "/w/app".into(),
                enabled: true,
                updated_at: LATER.into(),
            },
        ],
        ..base.clone()
    };
    let view = session_view(&newer_on, true, &session("/w/app"));
    assert_eq!(view["enabled"], true);
    assert_eq!(view["source"], "session");
    assert_eq!(view["harness"], "zcode");
    assert_eq!(view["sessionId"], "s1");

    let tie = File {
        sessions: vec![
            SessionRow {
                harness: "zcode".into(),
                session_id: "s1".into(),
                cwd: "/w/app".into(),
                enabled: true,
                updated_at: NOW.into(),
            },
            SessionRow {
                harness: "zcode".into(),
                session_id: "s1".into(),
                cwd: "/w/app/".into(),
                enabled: false,
                updated_at: NOW.into(),
            },
        ],
        ..base
    };
    let view = session_view(&tie, true, &session("/w/app"));
    assert_eq!(view["enabled"], false, "opt-out wins an exact tie");
}
#[test]
fn session_view_falls_through_harness_then_global() {
    let harness_row = set_harness(
        file(),
        "zcode",
        &Change {
            enabled: Some(false),
            ..Change::default()
        },
        NOW,
    )
    .unwrap();
    let view = session_view(&harness_row, true, &session("/w/app"));
    assert_eq!(view["source"], "harness");
    assert_eq!(view["enabled"], false);
    assert_eq!(view["cwd"], "/w/app");

    let view = session_view(&file(), false, &session("/w/app"));
    assert_eq!(view["source"], "default");
    assert_eq!(view["enabled"], true);
}
#[test]
fn session_view_quota_precedence_and_codex_fallback() {
    let target = session("/w/app");
    let session_quota = set_session(
        file(),
        &target,
        &Change {
            wait: Some(Some(false)),
            fallback: Some(true),
            ..Change::default()
        },
        NOW,
    )
    .unwrap();
    let view = session_view(&session_quota, true, &target);
    assert_eq!(view["waitForQuotaSource"], "session");
    assert_eq!(view["waitForQuotaOverride"], false);
    assert_eq!(view["fallbackForQuota"], true);

    let codex = Target {
        harness: "codex".into(),
        session_id: "c1".into(),
        cwd: "/w".into(),
    };
    let codex_file = File {
        wait_for_quota_sessions: vec![QuotaSessionRow {
            harness: "codex".into(),
            session_id: "c1".into(),
            cwd: "/w".into(),
            wait_for_quota: true,
            fallback_for_quota: true,
            updated_at: NOW.into(),
        }],
        ..file()
    };
    assert_eq!(
        session_view(&codex_file, true, &codex)["fallbackForQuota"],
        false
    );
}
#[test]
fn failure_body_maps_status() {
    assert_eq!(
        failure_body(&Failure::Invalid("bad".into())),
        (StatusCode::BAD_REQUEST, json!({"error": "bad"}))
    );
    assert_eq!(
        failure_body(&Failure::Unavailable).0,
        StatusCode::SERVICE_UNAVAILABLE
    );
}
