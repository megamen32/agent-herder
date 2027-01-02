use super::*;

#[test]
fn watchdog_synthetic_queue_has_no_prompt_fallback() {
    let opts = json!({"origin":"automation","message":"продолжай","queue":true,"inputId":"auto-continue:k"});
    assert!(control::prompt(opts.clone()).is_err());
    assert!(control::automatic(&opts).is_ok());
    for field in ["steer", "start", "activeTurnOnly"] {
        let mut bad = opts.clone();
        bad[field] = json!(true);
        assert!(control::automatic(&bad).is_err());
    }
    let row = json!({"type":"synthetic","id":"msg_a","sessionID":"ses_x","metadata":{
        "agentHerderInputId":"auto-continue:k","agentHerderSessionId":"ses_x","agentHerderContinuation":"synthetic-queue-v1"}});
    assert!(message(&row).unwrap().is_null());
}

#[test]
fn admission_requires_proof_and_positive_evidence_wins() {
    for status in [0, 200, 429, 503] {
        let r = control::admission("ses_a", "queue", None, status, &Value::Null);
        assert_eq!(r["admissionUnknown"], true);
        assert!(r.get("notSubmitted").is_none());
    }
    let receipt = json!({"data":{"sessionID":"ses_a","delivery":"queue","id":"msg_1"}});
    assert_eq!(control::admission("ses_a","queue",None,200,&receipt)["nativeInputMessageId"],"msg_1");
    assert_eq!(control::admission("ses_a","steer",None,200,&receipt)["admission"],"unknown");
    for (proof, state, quota) in [
        (json!({"error":{"code":"quota_exhausted"}}), "unknown", false),
        (json!({"notSubmitted":true,"error":{"code":"quota_exhausted"}}), "not_submitted", true),
        (json!({"notSubmitted":true,"admissionUnknown":true}), "unknown", false),
        (json!({"notSubmitted":true,"nativeInputMessageId":"msg_a","code":"quota_exhausted"}), "accepted", false),
        (json!({"pending":true}), "pending", false),
        (json!({"sessionID":"ses_other","admitted":true}), "unknown", false),
    ] {
        let result = control::admission("ses_a", "queue", Some("key"), 429, &json!({"data":proof}));
        assert_eq!(result["admission"], state);
        assert_eq!(result["quotaFailure"].is_object(), quota);
        assert_eq!(result["inputId"], "key");
        serde_json::from_value::<wire::ControlResult>(result).unwrap();
    }
}

#[test]
fn cursors_and_exact_parent_are_scoped() {
    let page = OpenCodeSessionPage { sessions: vec![], previous: None, next: Some("opaque".into()) };
    let mut listing = Listing::default();
    assert_eq!(listing.append(page.clone(), None, 1).unwrap(), page.next);
    assert!(listing.append(page, None, 1).is_err());
    let row = json!({"id":"m","info":{"sessionID":"s","parentID":"p"}});
    assert_eq!(parent(&row, "s", "m").as_deref(), Some("p"));
    assert_eq!(parent(&row, "other", "m"), None);
    assert_eq!(parent(&row, "s", "other"), None);
}

#[test]
fn catalog_and_create_use_different_model_ids() {
    let rows = [json!({"providerID":"p","modelID":"m","id":"alias"})];
    let opts = serde_json::from_value(json!({"name":"test","cwd":"/x","model":"p/m"})).unwrap();
    assert_eq!(model_action("listModels", &rows, None).unwrap(), json!(["p/m"]));
    assert_eq!(model_action("readModelCatalog", &rows, None).unwrap()["models"][0]["id"], "p/m");
    assert_eq!(model_action("createSession", &rows, Some(&opts)).unwrap()["model"]["id"], "alias");
    assert!(model_action("createSession", &[], Some(&opts)).is_err());
    assert!(valid("ses_1") && !valid("../other"));
}

#[test]
fn export_keeps_every_row_and_session_metadata() {
    use herder::adapters::opencode::read::OpenCodeSessionTime;
    let first = json!({"data":(0..200).collect::<Vec<_>>()});
    let raw = archive(format!("{first}\n{{\"data\":[200]}}").as_bytes(), "fixture".into()).unwrap();
    let bytes = STANDARD.decode(raw["bytes_base64"].as_str().unwrap()).unwrap();
    assert_eq!(serde_json::from_slice::<Vec<i32>>(&bytes).unwrap(), (0..201).collect::<Vec<_>>());
    let s = OpenCodeSession {
        address: SessionAddress {
            instance: InstanceRef { node: NodeRef("host".into()), instance_id: "local".into() },
            native_session_id: "ses_1".into(),
        },
        time: OpenCodeSessionTime { created: 1., updated: 2., busy: Some(2.), idle: None, archived: None },
        title: None,
        parent_session_id: Some("ses_root".into()),
        project_id: String::new(),
        outcome: None,
        needs_permission: None,
        model: None,
        directory: "/x".into(),
    };
    let v = session(s.clone(), false).unwrap();
    assert_eq!(v["meta"]["parentID"], "ses_root");
    assert_eq!(v["status"], "running");
    for (outcome, blocked) in [("failed", true), ("interrupted", true), ("succeeded", false)] {
        let mut idle = s.clone();
        idle.time.idle = Some(3.);
        idle.outcome = Some(outcome.into());
        assert_eq!(session(idle.clone(), true).unwrap()["status"], "running");
        assert_eq!(session(idle, false).unwrap()["meta"]["continuationBlocked"] == true, blocked);
    }
}

#[test]
fn bounded_head_and_tail() {
    assert_eq!(query("getFirstUserMessage", 3), "limit=5&order=asc&type=user");
    for (n, want) in [(3, 9), (100, 200), (u32::MAX, 200)] {
        assert_eq!(query("getSessionMessages", n), format!("limit={want}&order=desc"));
    }
    assert_eq!(query("getNativeMessageLinkage", 1), "limit=20&order=desc");
    let rows = json!([{"id":"status","type":"step-start"},{"id":"initial","type":"user","text":"first"},{"id":"later","type":"user"}]);
    assert_eq!(project("getFirstUserMessage", rows.as_array().unwrap(), 1).unwrap()["id"], "initial");
    assert_eq!(project("getFirstUserMessage", &[], 1).unwrap(), Value::Null);
}

#[test]
fn identity_is_native_only() {
    let rows = json!([{"id":"msg_a","type":"assistant","turnId":"turn_exact","finish":"stop","info":{"parentID":"msg_callback"},"content":[{"type":"text","text":"OK"}]},
        {"id":"msg_callback","type":"user","metadata":{"agentHerderInputId":"input_exact"},"text":"continue"},
        {"id":"msg_plain","type":"user"}]);
    let rows = rows.as_array().unwrap();
    let tail = project("getSessionMessages", rows, 3).unwrap();
    assert!(tail[0].get("inputId").is_none());
    assert!(tail[0].get("nativeParentMessageId").is_none());
    assert_eq!(tail[1]["inputId"], "input_exact");
    assert_eq!(tail[2]["turnId"], "turn_exact");
    assert_eq!(tail[2]["phase"], "stop");
    assert_eq!(tail[2]["nativeParentMessageId"], "msg_callback");
    assert_eq!(
        project("getNativeMessageLinkage", rows, 1).unwrap(),
        json!({"latestUserId":"msg_callback","finalAssistantId":"msg_a","finalAssistantNativeParentMessageId":"msg_callback"})
    );
    assert_eq!(project("getTranscript", rows, 50).unwrap(), "user: continue\n\nassistant: OK");
    assert_eq!(project("getSessionMessages", &[], 3).unwrap(), json!([]));
    assert_eq!(project("getSessionMessages", &[json!({"type":"step-start"})], 3).unwrap(), Value::Null);
}

#[test]
fn message_history_does_not_infer_completeness_from_projected_row_count() {
    let rows = json!([
        {"type":"user","id":"msg_a","text":"prompt"},
        {"type":"step-start","id":"filtered-out"}
    ]);
    for (cursor, limit, complete) in [
        (json!({"next":"older"}), 200, false),
        (json!({"next":null}), 1, false),
        (json!({"next":null}), 200, true),
    ] {
        let page = message_history(&json!({"data":rows,"cursor":cursor}), "ses_test", limit).unwrap();
        assert_eq!(page["messages"].as_array().unwrap().len(), 1);
        assert_eq!(page["complete"], complete, "{cursor}");
    }
    assert!(message_history(
        &json!({"data":[{"type":"user","id":"msg_a","sessionID":"other"}],"cursor":{"next":null}}),
        "ses_test", 200,
    ).is_err());
}

#[test]
fn stopped_opencode_tool_step_is_not_a_completed_reply() {
    for (marker, expected) in [(Value::Null, false), (json!(false), false), (json!(true), true)] {
        let tool = json!({"type":"tool","tool":"read","state":{"status":"completed","input":{}},
            "metadata":{"providerExecuted":marker}});
        for nested in [false, true] {
            let native = json!({"id":"msg_tool","type":"assistant","finish":"stop",
                "time":{"created":100,"completed":110}});
            let parts = json!([{"type":"text","text":"I checked the file."},tool]);
            let input = if nested {
                json!({"info":native,"parts":parts})
            } else {
                let mut row = native;
                row["content"] = parts;
                row
            };
            let reply = message(&input).unwrap();
            assert_eq!(reply["phase"], "stop");
            assert_eq!(reply["endTurn"] == true, expected, "{input}");
            assert_eq!(reply["completionStatus"] == "finished_successfully", expected, "{input}");
        }
    }
}

#[test]
fn stopped_opencode_reply_exports_only_error_free_completed_evidence() {
    for (time, error, expected) in [
        (json!({"created":100,"completed":110}), Value::Null, json!(true)),
        (json!({"created":100}), Value::Null, Value::Null),
        (json!({"created":100,"completed":90}), Value::Null, Value::Null),
        (json!({"created":100,"completed":110}), json!({"type":"aborted"}), Value::Null),
    ] {
        for nested in [false, true] {
            let native = json!({"id":"msg_a","type":"assistant","finish":"stop",
                "text":"answer","time":time,"error":error});
            let input = if nested { json!({"info":native}) } else { native };
            let reply = message(&input).unwrap();
            assert_eq!(reply["endTurn"], expected);
            assert_eq!(reply["completionStatus"], if expected == true {
                json!("finished_successfully")
            } else { Value::Null });
        }
    }
}
