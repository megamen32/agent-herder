use super::*;

#[test]
fn lifecycle_profile_is_partial() {
    for method in [
        "createSession",
        "renameSession",
        "archiveSession",
        "getSessionSettings",
        "getPermissionState",
        "setPermissions",
    ] {
        assert!(METHODS.contains(&method), "{method}");
    }
    for method in [
        "sendMessage", "sendActiveMessage", "getMessageAdmission",
        "getCoordinationMessageAdmission", "stopTurn", "resumeSession",
    ] {
        assert!(METHODS.contains(&method), "{method}");
    }
    assert!(!METHODS.contains(&"cancelTurn"));
    let init = profile(METHODS).initialize_result();
    let caps = crate::domain::harness_caps::HarnessCaps::from_init(&init).unwrap();
    assert!(caps.quota_wait && caps.quota_retry_429);
    assert!(!caps.quota_fallback && !caps.quota_operator);
    assert_eq!(caps.stop_hook_ingress.as_deref(), Some("codex-stop-hook-v1"));
    assert!(!caps.single_turn);
    assert!(caps.quick_snapshot_or_native && caps.full_list && caps.quick_skip_models);
    assert!(caps.native_parent && caps.cold_capacity_recovery && caps.cold_interrupted_recovery && caps.cold_busy_queue);
    assert!(!caps.quick_snapshot && !caps.cold_transport_recovery);
    assert!(caps.stop_fence && caps.stop_check_idle && caps.observe_held && caps.adopt_running && caps.retry_busy_writer);
    assert!(caps.semantic_recovery && caps.inventory && caps.native_inventory && caps.reconcile_inventory && caps.settle_completed);
    assert!(!caps.quota_fallback && !caps.resume_loaded && !caps.fleet_bypass && !caps.operator_question);
}

#[test]
fn missing_thread_is_not_a_transport_failure() {
    let remote = |msg: &str| {
        Err(CodexReadError::Rpc(RpcError::Remote {
            request_id: 1,
            code: Some(-32600),
            message: msg.into(),
        }))
    };
    assert_eq!(
        reconcile(remote("thread not loaded: a"), None, "host").unwrap(),
        Value::Null
    );
    assert!(reconcile(remote("permission denied"), None, "host").is_err());
}

#[test]
fn scoped_sessions_and_live_catalog() {
    let thread = json!({"id":"a","cwd":"/a","updatedAt":1700000000,"status":{"type":"active","activeFlags":["waitingOnApproval"]}});
    let page = json!({"data":[thread,{"archived":true},{"cwd":"/b"}]});
    let rows = sessions(&page, "host", &json!("/a")).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["status"], "needs_input");
    assert!(session(&Value::Null, "host", None).is_err());
    let catalog = [crate::application::models::ObservedModel::new("model")];
    assert_eq!(models(&catalog, true).unwrap(), json!(["model"]));
    assert_eq!(models(&catalog, false).unwrap()["models"][0]["id"], "model");
}

#[test]
fn exact_archive_move_preserves_stop_and_history() {
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let db = rusqlite::Connection::open(home.join("state_5.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE threads(id TEXT,rollout_path TEXT)")
        .unwrap();
    let live = home.join("sessions/a");
    let archived = home.join("archived_threads/a");
    std::fs::create_dir(live.parent().unwrap()).unwrap();
    std::fs::create_dir(archived.parent().unwrap()).unwrap();
    std::fs::write(
        &live,
        r#"{"type":"session_meta","timestamp":"2026-10-06T10:00:00Z","payload":{"id":"a","cwd":"/a"}}
{"type":"response_item","payload":{"type":"message","role":"user","content":[{"image_url":"image"}]}}
{"type":"event_msg","payload":{"type":"turn_aborted","reason":"interrupted","turn_id":"t"}}"#,
    )
    .unwrap();
    db.execute("INSERT INTO threads VALUES ('a',?1)", [live.to_str().unwrap()])
        .unwrap();
    let before = rollout(home, "a").unwrap().unwrap();
    std::fs::rename(&live, &archived).unwrap();
    db.execute("UPDATE threads SET rollout_path=?1", [archived.to_str().unwrap()])
        .unwrap();
    let after = rollout(home, "a").unwrap().unwrap();
    assert_eq!(before.messages, after.messages);
    assert_eq!(after.messages[0]["parts"][0]["type"], "image");
    let out = session(&after.metadata, "host", Some(&after)).unwrap();
    assert_eq!(out["meta"]["sessionFilePath"], json!(archived));
    assert_eq!(out["meta"]["automationStop"]["turnId"], "t");
    assert!(rollout(home, "b").unwrap().is_none());
}

#[test]
fn sources_are_disjoint() {
    assert_eq!(source(None).unwrap(), Source::Native(None));
    assert_eq!(
        source(Some("native.rollout.1")).unwrap(),
        Source::Native(Some("rollout.1"))
    );
    assert_eq!(source(Some("rollout.1")).unwrap(), Source::Rollout(1));
    for bad in ["native.", "rollout.-1", "other"] {
        assert!(source(Some(bad)).is_err());
    }
    let item = json!({"turnId":"t","item":{"id":"a","type":"commandExecution","command":"pwd"}});
    let page = native(json!({"data":[item],"nextCursor":"rollout.1"}), None).unwrap();
    assert_eq!(page["nextCursor"], "native.rollout.1");
    assert_eq!(page["data"][0], item);
    assert!(native(json!({"data":[{}]}), None).is_err());
    assert!(native(json!({"data":[],"nextCursor":"a"}), Some("a")).is_err());
}

#[test]
fn public_items_keep_order_phase_and_stop() {
    let rows = [
        json!({"type":"task_started","turn_id":"t"}),
        json!({"type":"message","id":"a","role":"assistant","phase":"commentary","content":[{"text":"progress"}]}),
        json!({"type":"reasoning","summary":"summary","encrypted_content":"SECRET"}),
        json!({"type":"function_call","call_id":"c","name":"command","arguments":"pwd"}),
        json!({"type":"function_call_output","call_id":"c","output":"ok"}),
        json!({"type":"message","id":"b","role":"assistant","phase":"final_answer","content":[{"text":"done"}]}),
        json!({"type":"turn_aborted","turn_id":"t","reason":"interrupted"}),
    ];
    let data = rows
        .iter()
        .enumerate()
        .map(|(i, p)| json!({"type":if i==0||i==6 {"event_msg"} else {"response_item"},"payload":p}).to_string())
        .collect::<Vec<_>>()
        .join("\n");
    let log = project(&data).unwrap();
    assert_eq!(log.stop["reason"], "interrupted");
    let all = tail(&log.messages, 4);
    assert!(!all.to_string().contains("SECRET"));
    assert_eq!(all[2]["parts"][1]["output"], "ok");
    let two = tail(&log.messages, 2);
    assert_eq!(two[0]["id"], "a");
    assert_eq!(two[1]["phase"], "final_answer");
    assert_eq!(two[1]["turnId"], "t");
    let page = events(&log.messages, None, 1).unwrap();
    assert_eq!(page["nextCursor"], "rollout.3");
    assert_eq!(
        events(&log.messages, Some(3), 1).unwrap()["events"][0]["nativeEventId"],
        "c"
    );
}

#[test]
fn edit_receipt_keeps_native_call_identity_and_checkout() {
    let rows = [
        json!({"timestamp":"2026-12-30T00:00:00Z","type":"turn_context","payload":{"turn_id":"t","cwd":"/fixture/checkout"}}),
        json!({"timestamp":"2026-12-30T00:00:01Z","type":"response_item","payload":{"type":"custom_tool_call","call_id":"edit-1","name":"apply_patch","input":"*** Begin Patch\n*** Add File: local.txt\n+fixture\n*** End Patch"}}),
        json!({"timestamp":"2026-12-30T00:00:02Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"edit-1","output":"Success. Updated the following files:\nA local.txt"}}),
    ];
    let data = rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
    let log = project(&data).unwrap();
    let parts = &log.messages[0]["parts"];
    assert_eq!(parts[0]["cwd"], "/fixture/checkout");
    assert_eq!(parts[0]["call_id"], "edit-1");
    assert_eq!(parts[1]["call_id"], "edit-1");
    assert_eq!(parts[1]["timestamp"], "2026-12-30T00:00:02Z");
}

#[test]
fn exec_apply_patch_projects_a_whole_file_receipt() {
    let patch = "*** Begin Patch\n*** Add File: local.txt\n+fixture\n*** End Patch";
    let input = format!(
        "const patch = {};\ntext(await tools.apply_patch(patch))",
        serde_json::to_string(patch).unwrap()
    );
    let rows = [
        json!({"timestamp":"2026-12-30T00:00:00Z","type":"turn_context","payload":{"turn_id":"t","cwd":"/fixture/checkout"}}),
        json!({"timestamp":"2026-12-30T00:00:01Z","type":"response_item","payload":{"type":"custom_tool_call","call_id":"edit-1","name":"exec","input":input}}),
        json!({"timestamp":"2026-12-30T00:00:02Z","type":"response_item","payload":{"type":"custom_tool_call_output","call_id":"edit-1","output":[{"type":"input_text","text":"Script completed\nWall time 0.2 seconds\nOutput:\n"},{"type":"input_text","text":"{}"}]}}),
    ];
    let data = rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
    let log = project(&data).unwrap();
    let parts = &log.messages[0]["parts"];
    assert_eq!(parts[0]["name"], "apply_patch");
    assert_eq!(parts[0]["input"], patch);
    assert_eq!(parts[0]["cwd"], "/fixture/checkout");
    assert_eq!(parts[1]["call_id"], "edit-1");
    assert_eq!(
        parts[1]["output"],
        "Success. Updated the following files:\nA local.txt"
    );
    assert_eq!(parts[1]["timestamp"], "2026-12-30T00:00:02Z");
}
