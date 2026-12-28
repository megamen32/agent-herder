use super::*;
use serde_json::json;
use std::time::Duration;

#[test]
fn option_id_denies_first_then_remembers_allow() {
    for (deny, remember, want) in [
        (true, false, "deny"),
        (true, true, "deny"),
        (false, false, "allowOnce"),
        (false, true, "allowAlways"),
    ] {
        assert_eq!(
            option_id(deny, remember),
            want,
            "deny={deny} remember={remember}"
        );
    }
}

#[test]
fn native_mode_accepts_yolo_aliases_and_refuses_everything_else_before_io() {
    let cases: Vec<(Value, Result<&str, &str>)> = vec![
        (json!({"mode": "yolo"}), Ok("yolo")),
        (json!({"mode": "fullAuto"}), Ok("yolo")),
        (json!({"mode": "yolo", "allowedTools": ""}), Ok("yolo")),
        (json!({"mode": "yolo", "allowedTools": null}), Ok("yolo")),
        (
            json!({"mode": "yolo", "allowedTools": "Read,Edit"}),
            Err(PER_TOOL_RULES),
        ),
        (
            json!({"mode": "yolo", "allowedTools": ["Read"]}),
            Err(PER_TOOL_RULES),
        ),
        (
            json!({"mode": "yolo", "allowedTools": []}),
            Err(PER_TOOL_RULES),
        ),
        (
            json!({"mode": "yolo", "allowedTools": {"Read": true}}),
            Err(PER_TOOL_RULES),
        ),
        (
            json!({"mode": "yolo", "allowedTools": true}),
            Err(PER_TOOL_RULES),
        ),
        (
            json!({"mode": "yolo", "allowedTools": 0}),
            Err(PER_TOOL_RULES),
        ),
        (json!({"allowedTools": "Read"}), Err(PER_TOOL_RULES)),
        (json!({}), Err(MODE_REQUIRED)),
        (json!({"mode": ""}), Err(MODE_REQUIRED)),
        (json!({"mode": null}), Err(MODE_REQUIRED)),
        (
            json!({"mode": "default"}),
            Err("Unsupported ZCode permission mode: default"),
        ),
        (
            json!({"mode": "autoEdit"}),
            Err("Unsupported ZCode permission mode: autoEdit"),
        ),
        (
            json!({"mode": 3}),
            Err("Unsupported ZCode permission mode: 3"),
        ),
    ];
    for (options, want) in cases {
        assert_eq!(
            native_mode(&options),
            want.map_err(String::from),
            "{options}"
        );
    }
}

#[test]
fn mode_guard_checks_identity_then_pending_requests() {
    let cases = [
        (json!({"sessionId": "s1"}), "s1", Ok(())),
        (
            json!({"session": {"sessionId": "s1"}, "runtime": {"pendingRequestIds": []}}),
            "s1",
            Ok(()),
        ),
        (json!({"sessionId": "s2"}), "s1", Err(IDENTITY)),
        (
            json!({"runtime": {"pendingRequestIds": []}}),
            "s1",
            Err(IDENTITY),
        ),
        (
            json!({"sessionId": "s1", "runtime": {"pendingRequestIds": ["r1"]}}),
            "s1",
            Err(PENDING),
        ),
        (
            json!({"sessionId": "s1", "runtime": {"pendingRequestIds": "r1"}}),
            "s1",
            Err(PENDING),
        ),
        (
            json!({"sessionId": "s2", "runtime": {"pendingRequestIds": ["r1"]}}),
            "s1",
            Err(IDENTITY),
        ),
    ];
    for (before, id, want) in cases {
        assert_eq!(mode_guard(&before, id), want, "{before}");
    }
}

#[test]
fn session_id_prefers_a_non_empty_nested_session() {
    let cases = [
        (json!({"sessionId": "s1"}), Some("s1")),
        (
            json!({"session": {"sessionId": "s2"}, "sessionId": "s1"}),
            Some("s2"),
        ),
        (json!({"session": {}, "sessionId": "s1"}), Some("s1")),
        (
            json!({"session": {"sessionId": ""}, "sessionId": "s1"}),
            None,
        ),
        (json!({"sessionId": "  "}), None),
        (json!({"sessionId": 7}), None),
        (json!({}), None),
    ];
    for (payload, want) in cases {
        assert_eq!(session_id(&payload), want, "{payload}");
    }
}

#[test]
fn native_permission_mode_reads_only_settings_permission_mode() {
    let cases = [
        (
            json!({"settings": {"permission": {"mode": "yolo"}}}),
            Some("yolo"),
        ),
        (json!({"settings": {"permission": {"mode": "  "}}}), None),
        (json!({"settings": {"permission": {"mode": 5}}}), None),
        (json!({"settings": {}}), None),
        (json!({"permission": {"mode": "yolo"}}), None),
        (json!({}), None),
    ];
    for (snapshot, want) in cases {
        assert_eq!(native_permission_mode(&snapshot), want, "{snapshot}");
    }
}

#[test]
fn mode_is_confirmed_only_with_matching_identity_and_mode() {
    let yolo = json!({"sessionId": "s1", "settings": {"permission": {"mode": "yolo"}}});
    let nested =
        json!({"session": {"sessionId": "s1"}, "settings": {"permission": {"mode": "yolo"}}});
    let cases = [
        (yolo.clone(), "s1", "yolo", true),
        (nested, "s1", "yolo", true),
        (yolo.clone(), "s2", "yolo", false),
        (yolo, "s1", "default", false),
        (json!({"sessionId": "s1"}), "s1", "yolo", false),
    ];
    for (payload, id, mode, want) in cases {
        assert_eq!(
            mode_confirmed(&payload, id, mode),
            want,
            "{payload} {id} {mode}"
        );
    }
}

#[test]
fn permission_state_is_null_for_another_session() {
    let snapshot = json!({"sessionId": "s2", "settings": {"permission": {"mode": "yolo"}}});
    assert_eq!(
        permission_state(&snapshot, "s1", "host", "2026-12-20T00:00:00.000Z"),
        None
    );
}

#[test]
fn permission_state_requires_observed_pending_request_array() {
    let observed = "2026-12-20T00:00:00.000Z";
    for snapshot in [
        json!({"sessionId":"s1"}),
        json!({"sessionId":"s1","runtime":{}}),
        json!({"sessionId":"s1","runtime":{"pendingRequestIds":null}}),
        json!({"sessionId":"s1","runtime":{"pendingRequestIds":"unknown"}}),
        json!({"sessionId":"s1","runtime":{"pendingRequestIds":{}}}),
    ] {
        assert!(permission_state(&snapshot,"s1","host",observed).is_none(),
            "absence or malformed native collection cannot mean zero: {snapshot}");
    }
    let explicit = json!({"sessionId":"s1","runtime":{"pendingRequestIds":[]}});
    assert_eq!(permission_state(&explicit,"s1","host",observed).unwrap()["pendingRequests"], json!([]));
}

#[test]
fn permission_state_joins_pending_ids_with_native_details() {
    let observed = "2026-12-20T00:00:00.000Z";
    let snapshot = json!({
        "sessionId": "s1",
        "settings": {"permission": {"mode": "yolo"}},
        "projection": {"pendingPermissions": [
            {"requestId": "r1", "turnId": "t1", "toolName": "Bash", "command": "ls", "reason": "why"},
            {"requestId": 5, "turnId": "  "}
        ]},
        "runtime": {"pendingRequestIds": ["r1", 5, "r9"]}
    });
    let want = json!({
        "target": {"hostId": "host", "harness": "zcode", "sessionId": "s1"},
        "currentMode": "yolo",
        "scope": "session",
        "supportedModes": ["yolo"],
        "canSetMode": true,
        "pendingRequests": [
            {"id": "r1", "turnId": "t1", "toolName": "Bash", "command": "ls", "reason": "why",
             "canRespond": true, "nativeMethod": "zcode-agent.respondPermission"},
            {"id": "5", "canRespond": true, "nativeMethod": "zcode-agent.respondPermission"},
            {"id": "r9", "canRespond": true, "nativeMethod": "zcode-agent.respondPermission"}
        ],
        "observedAt": observed
    });
    assert_eq!(
        permission_state(&snapshot, "s1", "host", observed),
        Some(want)
    );
}

#[test]
fn permission_state_omits_mode_when_native_has_none() {
    let observed = "2026-12-20T00:00:00.000Z";
    let snapshot = json!({"sessionId": "s1", "runtime": {"pendingRequestIds": []}});
    let want = json!({
        "target": {"hostId": "host", "harness": "zcode", "sessionId": "s1"},
        "scope": "session",
        "supportedModes": ["yolo"],
        "canSetMode": true,
        "pendingRequests": [],
        "observedAt": observed
    });
    assert_eq!(
        permission_state(&snapshot, "s1", "host", observed),
        Some(want)
    );
}

#[test]
fn respond_reply_is_ok_only_on_a_clean_rpc_and_names_the_outcome_otherwise() {
    let cases = [
        (Ok(json!(null)), json!({"ok": true})),
        (
            Err(ZcodeConnectionError::RemoteRpcError("bad".into())),
            json!({"ok": false, "error": REJECTED}),
        ),
        (
            Err(ZcodeConnectionError::ServerUnavailable),
            json!({"ok": false, "error": NOT_ATTEMPTED}),
        ),
        (
            Err(ZcodeConnectionError::TimedOut),
            json!({"ok": false, "error": UNKNOWN}),
        ),
        (
            Err(ZcodeConnectionError::ProtocolError),
            json!({"ok": false, "error": UNKNOWN}),
        ),
    ];
    for (rpc, want) in cases {
        assert_eq!(respond_reply(&rpc), want, "{rpc:?}");
    }
}

#[test]
fn failure_reply_matches_the_respond_classification() {
    assert_eq!(
        failure_reply(&ZcodeConnectionError::ServerUnavailable),
        refusal(NOT_ATTEMPTED)
    );
    assert_eq!(
        failure_reply(&ZcodeConnectionError::TimedOut),
        refusal(UNKNOWN)
    );
}

#[test]
fn readback_reply_confirms_only_a_matching_reread_and_is_unknown_when_reread_failed() {
    let yolo = json!({"sessionId": "s1", "settings": {"permission": {"mode": "yolo"}}});
    let other = json!({"sessionId": "s1", "settings": {"permission": {"mode": "default"}}});
    let cases = [
        (Some(&yolo), json!({"ok": true})),
        (Some(&other), refusal(READBACK)),
        (None, refusal(UNKNOWN)),
    ];
    for (after, want) in cases {
        assert_eq!(readback_reply(after, "s1", YOLO), want, "{after:?}");
    }
}

#[test]
fn outer_deadline_exempts_mutations_and_bounds_reads() {
    let cases = [
        ("respondPermission", None),
        ("setPermissions", None),
        ("getPermissionState", Some(Duration::from_secs(15))),
        ("listSessions", Some(Duration::from_secs(15))),
    ];
    for (method, want) in cases {
        assert_eq!(outer_deadline(method), want, "{method}");
    }
}

#[test]
fn timeout_reply_is_null_for_permission_state_and_bad_otherwise() {
    let cases = [
        ("getPermissionState", Some(Value::Null)),
        ("listSessions", None),
        ("respondPermission", None),
        ("setPermissions", None),
    ];
    for (method, want) in cases {
        assert_eq!(timeout_reply(method), want, "{method}");
    }
}

#[test]
fn mode_budget_covers_the_four_stage_timeouts() {
    assert_eq!(MODE_BUDGET, Duration::from_secs(20));
    assert_eq!(budget_reply(), refusal(UNKNOWN));
}
