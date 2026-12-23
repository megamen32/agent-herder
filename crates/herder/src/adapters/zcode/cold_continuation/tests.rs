use super::*;

fn row(v: Value) -> Row {
    v.as_object().cloned().expect("object fixture")
}

/// A fully eligible persisted state: one finished turn, one model selection, no pending work.
fn base() -> Persisted {
    Persisted {
        session: Some(row(
            json!({"id":"s1","directory":"/repo","workspace_id":null,"revert":null,
            "time_deleted":null,"permission":"{\"mode\":\"build\"}","last_outcome":null,"time_updated":5}),
        )),
        turns: vec![row(
            json!({"turn_id":"t1","user_message_id":"m1","status":"completed",
            "started_at":10,"completed_at":20,"cancelled_by_user":0,"model_request_count":1,
            "model_retry_count":0,"tool_call_count":0}),
        )],
        model_rows: vec![row(
            json!({"data":"{\"modelSelection\":{\"providerId\":\"p\",\"modelId\":\"m\"}}"}),
        )],
        messages: vec![row(
            json!({"id":"m1","sequence":1,"time_created":1,"time_updated":1,"data":"{}"}),
        )],
        ..Persisted::default()
    }
}

fn session_mut(p: &mut Persisted) -> &mut Row {
    p.session.as_mut().unwrap()
}

#[test]
fn canonical_sorts_keys_recursively_and_quotes_strings() {
    assert_eq!(
        canonical(&json!({"b":1,"a":[{"z":null,"y":"s"}]})),
        r#"{"a":[{"y":"s","z":null}],"b":1}"#
    );
    assert_eq!(canonical(&json!([])), "[]");
}

#[test]
fn fingerprint_is_stable_for_equal_values_and_changes_with_content() {
    let a = fingerprint(&json!({"x":1,"y":[2]}));
    assert_eq!(a, fingerprint(&json!({"y":[2],"x":1})));
    assert_ne!(a, fingerprint(&json!({"x":2,"y":[2]})));
    assert_eq!(a.len(), 64);
}

#[test]
fn eligible_state_yields_exact_preflight() {
    let pre = preflight("s1", &base()).unwrap();
    assert_eq!(pre.session_id, "s1");
    assert_eq!(pre.workspace_path, "/repo");
    assert_eq!(pre.last_turn_id.as_deref(), Some("t1"));
    assert_eq!(pre.message_count, 1);
    assert_eq!(pre.model_selection["providerId"], "p");
    assert_eq!(pre.permission["mode"], "build");
    assert_eq!(
        pre.fingerprint,
        preflight("s1", &base()).unwrap().fingerprint
    );
}

/// Observed on ZCode 4.1.2: a session created with the registered root keeps its trailing slash.
#[test]
fn a_trailing_slash_of_the_native_directory_is_the_same_workspace() {
    for workspace in [json!(null), json!("/repo")] {
        let mut state = base();
        session_mut(&mut state).insert("directory".into(), json!("/repo/"));
        session_mut(&mut state).insert("workspace_id".into(), workspace);
        assert_eq!(preflight("s1", &state).unwrap().workspace_path, "/repo");
    }
}

#[test]
fn preflight_rejects_each_unverifiable_condition_with_its_code() {
    type Case = (&'static str, fn(&mut Persisted), Failure);
    let cases: &[Case] = &[
        (
            "missing session",
            |p| {
                p.session = None;
            },
            Failure::SessionUnverified,
        ),
        (
            "other session id",
            |p| {
                session_mut(p).insert("id".into(), json!("other"));
            },
            Failure::SessionUnverified,
        ),
        (
            "reverted",
            |p| {
                session_mut(p).insert("revert".into(), json!("x"));
            },
            Failure::SessionUnverified,
        ),
        (
            "deleted",
            |p| {
                session_mut(p).insert("time_deleted".into(), json!(3));
            },
            Failure::SessionUnverified,
        ),
        (
            "relative directory",
            |p| {
                session_mut(p).insert("directory".into(), json!("repo"));
            },
            Failure::WorkspaceUnverified,
        ),
        (
            "dotdot directory",
            |p| {
                session_mut(p).insert("directory".into(), json!("/a/../b"));
            },
            Failure::WorkspaceUnverified,
        ),
        (
            "double slash directory",
            |p| {
                session_mut(p).insert("directory".into(), json!("/a//b"));
            },
            Failure::WorkspaceUnverified,
        ),
        (
            "foreign workspace id",
            |p| {
                session_mut(p).insert("workspace_id".into(), json!("/other"));
            },
            Failure::WorkspaceUnverified,
        ),
        (
            "presence owner",
            |p| {
                p.presence = vec![row(json!({"owner_id":"o","process_id":1}))];
            },
            Failure::NativeRuntimeOwner,
        ),
        (
            "target goal",
            |p| {
                p.targets = vec![row(json!({"target_id":"g","status":"active"}))];
            },
            Failure::NativeGoal,
        ),
        (
            "pending input",
            |p| {
                p.inputs = vec![row(
                    json!({"id":"i","status":"queued","promoted_message_id":null}),
                )];
            },
            Failure::PendingNativeInput,
        ),
        (
            "unfinished turn",
            |p| {
                p.turns[0].insert("status".into(), json!("running"));
            },
            Failure::UnfinishedNativeTurn,
        ),
        (
            "turn ends before start",
            |p| {
                p.turns[0].insert("completed_at".into(), json!(5));
            },
            Failure::UnfinishedNativeTurn,
        ),
        (
            "latest turn cancelled by user",
            |p| {
                p.turns[0].insert("cancelled_by_user".into(), json!(1));
            },
            Failure::NativeHumanStop,
        ),
        (
            "promoted input without turn",
            |p| {
                p.inputs = vec![row(
                    json!({"id":"i","status":"promoted","promoted_message_id":"zz"}),
                )];
            },
            Failure::PromotedInputUnsettled,
        ),
        (
            "unfinished model request",
            |p| {
                p.model_requests = vec![row(
                    json!({"id":"r","turn_id":"t1","status":"running","started_at":11,"completed_at":12}),
                )];
            },
            Failure::UnfinishedNativeWork,
        ),
        (
            "tool without completion",
            |p| {
                p.tools = vec![row(
                    json!({"id":"x","turn_id":"t1","status":"completed","started_at":11,"completed_at":null}),
                )];
            },
            Failure::UnfinishedNativeWork,
        ),
        (
            "two model selections",
            |p| {
                p.model_rows.push(row(json!({"data":"{}"})));
            },
            Failure::ModelUnverified,
        ),
        (
            "model selection not text",
            |p| {
                p.model_rows[0].insert("data".into(), json!(7));
            },
            Failure::ModelUnverified,
        ),
        (
            "model selection invalid json",
            |p| {
                p.model_rows[0].insert("data".into(), json!("{"));
            },
            Failure::ModelUnverified,
        ),
        (
            "model selection without ids",
            |p| {
                p.model_rows[0].insert("data".into(), json!("{\"modelSelection\":{}}"));
            },
            Failure::ModelUnverified,
        ),
        (
            "oversize model selection",
            |p| {
                p.model_rows[0].insert("data".into(), json!("x".repeat(65_537)));
            },
            Failure::ModelUnverified,
        ),
        (
            "permission not json",
            |p| {
                session_mut(p).insert("permission".into(), json!("{"));
            },
            Failure::PermissionUnverified,
        ),
        (
            "permission unknown mode",
            |p| {
                session_mut(p).insert("permission".into(), json!("{\"mode\":\"root\"}"));
            },
            Failure::PermissionUnverified,
        ),
        (
            "permission absent",
            |p| {
                session_mut(p).insert("permission".into(), Value::Null);
            },
            Failure::PermissionUnverified,
        ),
        (
            "too many turns",
            |p| {
                p.turns = (0..10_001).map(|i| row(json!({"turn_id":format!("t{i}"),"user_message_id":"m1","status":"completed","started_at":1,"completed_at":2,"cancelled_by_user":0}))).collect();
            },
            Failure::SourceUnbounded,
        ),
        (
            "history over 16 MiB",
            |p| {
                p.messages[0].insert("data".into(), json!("x".repeat(16 * 1024 * 1024 + 1)));
            },
            Failure::SourceUnbounded,
        ),
    ];
    for (name, mutate, code) in cases {
        let mut p = base();
        mutate(&mut p);
        assert_eq!(preflight("s1", &p), Err(*code), "case: {name}");
    }
}

#[test]
fn unchanged_requires_same_session_and_fingerprint() {
    let before = preflight("s1", &base()).unwrap();
    assert_eq!(unchanged(&before, &before), Ok(()));
    let mut moved = base();
    moved.turns[0].insert("tool_call_count".into(), json!(2));
    let after = preflight("s1", &moved).unwrap();
    assert_eq!(
        unchanged(&before, &after),
        Err(Failure::PersistedStateChanged)
    );
    let mut other = before.clone();
    other.session_id = "s2".into();
    assert_eq!(
        unchanged(&before, &other),
        Err(Failure::PersistedStateChanged)
    );
}

#[test]
fn probe_accepts_nested_or_root_session_identity_only() {
    assert_eq!(
        probe_from_payload("s1", &json!({"session":{"sessionId":"s1"}})),
        Probe::Loaded
    );
    assert_eq!(
        probe_from_payload("s1", &json!({"sessionId":"s1"})),
        Probe::Loaded
    );
    assert_eq!(
        probe_from_payload("s1", &json!({"session":{"sessionId":"s2"}})),
        Probe::Unavailable
    );
    assert_eq!(
        probe_from_payload("s1", &json!({"session":{},"sessionId":"s1"})),
        Probe::Loaded
    );
    assert_eq!(probe_from_payload("s1", &json!(null)), Probe::Unavailable);
}

#[test]
fn only_the_exact_runtime_not_ready_message_is_a_cold_candidate() {
    assert_eq!(
        probe_from_remote_error("Session runtime is not ready"),
        Probe::RuntimeNotReady
    );
    assert_eq!(
        probe_from_remote_error("Session not found"),
        Probe::Unavailable
    );
    assert_eq!(probe_from_remote_error(""), Probe::Unavailable);
}

#[test]
fn probe_step_table_never_reads_fresh_state_without_proven_absence_of_hold() {
    let cases = [
        (Probe::Loaded, None, Step::Loaded),
        (Probe::Loaded, Some(true), Step::Loaded),
        (Probe::Unavailable, None, Step::Unavailable),
        (Probe::Unavailable, Some(false), Step::Unavailable),
        (Probe::RuntimeNotReady, None, Step::Unavailable),
        (Probe::RuntimeNotReady, Some(true), Step::HumanStop),
        (Probe::RuntimeNotReady, Some(false), Step::CompareFresh),
    ];
    for (probe, held, step) in cases {
        assert_eq!(probe_step(probe, held), step, "{probe:?} held={held:?}");
    }
}

#[test]
fn verdict_is_cold_only_when_fresh_read_matches_the_pre_probe_state() {
    let before = preflight("s1", &base()).unwrap();
    assert_eq!(
        verdict(&before, &Ok(before.clone())),
        Continuation::ColdPreparable {
            fingerprint: before.fingerprint.clone()
        }
    );
    let mut moved = base();
    moved.turns[0].insert("tool_call_count".into(), json!(2));
    assert_eq!(
        verdict(&before, &preflight("s1", &moved)),
        Continuation::Unavailable
    );
    assert_eq!(
        verdict(&before, &Err(Failure::SourceUnavailable)),
        Continuation::Unavailable
    );
}

#[test]
fn annotate_unavailable_and_human_stop_keep_the_session_but_disclaim_native_state() {
    let session = json!({"id":"s1","status":"idle","meta":{"keep":true}});
    assert_eq!(
        annotate(session.clone(), &Continuation::Unavailable, "s1", 99),
        json!({"id":"s1","status":"idle","meta":{"keep":true,"nativeStateObserved":false}})
    );
    assert_eq!(
        annotate(session.clone(), &Continuation::HumanStop, "s1", 99),
        json!({"id":"s1","status":"idle","meta":{"keep":true,"nativeStateObserved":false,"humanStop":true}})
    );
    assert_eq!(
        annotate(Value::Null, &Continuation::Unavailable, "s1", 99),
        Value::Null
    );
}

#[test]
fn annotate_cold_marks_the_exact_fingerprint_and_observation_time() {
    let session = json!({"id":"s1","meta":{}});
    let out = annotate(
        session,
        &Continuation::ColdPreparable {
            fingerprint: "ab".into(),
        },
        "s1",
        1234,
    );
    assert_eq!(
        out["meta"],
        json!({"nativeStateObserved":false,"nativeLoaded":false,"nativeColdContinuation":{
            "contract":CONTRACT,"sessionId":"s1","state":"cold_preparable","fingerprint":"ab","observedAtMs":1234}})
    );
}

#[test]
fn loaded_native_session_is_returned_without_cold_analysis() {
    assert!(already_loaded(&json!({"meta":{"nativeLoaded":true}})));
    assert!(!already_loaded(&json!({"meta":{"nativeLoaded":false}})));
    assert!(!already_loaded(&json!({"meta":"x"})));
    assert!(!already_loaded(&Value::Null));
}

#[test]
fn capability_is_the_cold_contract_only_when_the_cold_source_is_wired() {
    assert_eq!(native_continuation(true), CONTRACT);
    assert_eq!(
        native_continuation(false),
        "unsupported-no-idle-admission-v1"
    );
}

fn size(rows: i64, bytes: i64) -> Size {
    Size { rows, bytes }
}

#[test]
fn size_gate_limits_match_the_ts_proof_and_the_first_failure_wins() {
    let max_model = MAX_MODEL_BYTES as i64;
    let max_rows = MAX_ROWS as i64;
    let max_history = MAX_HISTORY_BYTES as i64;
    let sizes = |model: i64, messages: Size, parts: Size| Sizes {
        model: size(1, model),
        messages,
        parts,
    };
    let cases = [
        (sizes(max_model, size(max_rows, 0), size(0, 0)), Ok(())),
        (
            sizes(max_model + 1, size(0, 0), size(0, 0)),
            Err(Failure::ModelUnverified),
        ),
        (
            sizes(0, size(max_rows + 1, 0), size(0, 0)),
            Err(Failure::SourceUnbounded),
        ),
        (
            sizes(0, size(0, 0), size(max_rows + 1, 0)),
            Err(Failure::SourceUnbounded),
        ),
        (sizes(0, size(1, max_history), size(0, 0)), Ok(())),
        (
            sizes(0, size(1, max_history - 9), size(1, 10)),
            Err(Failure::SourceUnbounded),
        ),
        (
            sizes(max_model + 1, size(max_rows + 1, 0), size(0, 0)),
            Err(Failure::ModelUnverified),
        ),
        (Sizes::default(), Ok(())),
    ];
    for (input, expected) in cases {
        assert_eq!(size_gate(input), expected, "{input:?}");
    }
}

#[test]
fn mark_loaded_sets_native_loaded_and_keeps_the_rest_of_the_session() {
    assert_eq!(mark_loaded(Value::Null, Some("idle")), Value::Null);
    let loaded = mark_loaded(json!({"id":"s1","meta":{"humanStop":false}}), None);
    assert_eq!(loaded["meta"]["nativeLoaded"], json!(true));
    assert_eq!(loaded["meta"]["humanStop"], json!(false));
    assert_eq!(loaded["id"], json!("s1"));
    assert_eq!(
        mark_loaded(json!({"id":"s2"}), None)["meta"],
        json!({"nativeLoaded":true})
    );
}

#[test]
fn live_activity_replaces_the_catalog_guess() {
    let row = json!({"id":"s1","status":"stopped","needsPermission":true});
    let idle = mark_loaded(row.clone(), Some("idle"));
    assert_eq!(idle["status"], "idle");
    assert_eq!(idle["needsPermission"], false);
    let waiting = mark_loaded(row.clone(), Some("needs_input"));
    assert_eq!(waiting["needsPermission"], true);
    assert_eq!(mark_loaded(row, None)["status"], "stopped");
}

#[test]
fn live_status_table() {
    let quiet = json!({"pendingRequestIds":[],"activeTurnId":null});
    let turn = json!({"pendingRequestIds":[],"activeTurnId":"t1"});
    let asks = json!({"pendingRequestIds":["p1"],"activeTurnId":"t1"});
    let cases = [
        ("idle", &quiet, Some("idle")),
        ("completed", &quiet, Some("idle")),
        ("paused", &quiet, Some("idle")),
        ("error", &quiet, Some("idle")),
        ("error", &turn, Some("running")),
        ("running", &quiet, Some("running")),
        ("waiting", &quiet, Some("needs_input")),
        ("idle", &turn, Some("running")),
        ("running", &asks, Some("needs_input")),
        ("new-word", &quiet, None),
    ];
    for (status, runtime, want) in cases {
        let nested = json!({"session":{"sessionId":"s1","status":status},"runtime":runtime});
        assert_eq!(live_status(&nested), want, "{status} {runtime}");
    }
    assert_eq!(live_status(&json!({"status":"idle"})), Some("idle"));
    assert_eq!(live_status(&Value::Null), None);
}

#[test]
fn probe_workspace_prefers_the_proof_and_falls_back_to_the_catalog() {
    let proven = preflight("s1", &base());
    let absent = Err(Failure::SessionUnverified);
    let row = json!({"id":"s1","cwd":"/catalog"});
    assert_eq!(probe_workspace(&proven, &row), Some("/repo"));
    assert_eq!(probe_workspace(&absent, &row), Some("/catalog"));
    assert_eq!(probe_workspace(&absent, &json!({"id":"s1"})), None);
}
