use super::*;

#[tokio::test]
async fn wait_status_is_read_only_and_cancelled_wait_stays_blocked_until_finalization() {
    let fixture = Fixture::new();
    let native = Native::new();
    let app = application(&fixture, native.clone(), true);
    let missing = call(&app, native_wait_query("not-registered")).await;
    assert_eq!(missing["complete"], true);
    assert_eq!(missing["mapped"], false);
    assert_eq!(missing["blocked"], false);
    assert_eq!(
        call(&app, native_wait_query("native-parent")).await["blocked"],
        false
    );
    let first = call(&app, fixture.create("readonly-wait", vec![])).await;
    let rule = reference(&first, "rule_ref");
    let status = call(&app, native_wait_query("native-parent")).await;
    assert_eq!(status["blocked"], true);
    assert_eq!(status["sessionRefs"], serde_json::json!(["parent"]));
    assert_eq!(status["ruleRefs"], serde_json::json!([rule]));
    call(
        &app,
        catalog::Automation::Delete {
            rule_ref: rule.clone(),
            revision: first["revision"].as_u64().unwrap(),
        },
    )
    .await;
    assert_eq!(
        call(&app, native_wait_query("native-parent")).await["blocked"],
        true
    );
    fixture.finish();
    fixture
        .execution_until(&reference(&first, "execution_ref"), |s| {
            s.record.receipt.is_some() && !s.record.finalization_pending
        })
        .await;
    assert_eq!(
        call(&app, native_wait_query("native-parent")).await["blocked"],
        false
    );
    fixture
        .authority()
        .stop(
            &identity("alice"),
            &base_grants(),
            "global",
            "completed fixture stop",
            "now",
        )
        .unwrap();
    assert_eq!(
        call(&app, native_wait_query("native-parent")).await["reason"],
        "human_stop_active"
    );
    let unregistered = call(&app, native_wait_query("unregistered-after-stop")).await;
    assert_eq!(unregistered["mapped"], false);
    assert_eq!(unregistered["blocked"], true);
    assert_eq!(unregistered["reason"], "human_stop_active");
    assert_eq!(native.submits.load(Ordering::SeqCst), 0);
    assert_eq!(native.snapshots.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.wake_intents(), 0);
}

#[tokio::test]
async fn wait_status_fences_registration_crash_unknown_delivery_and_human_stop() {
    let fixture = Fixture::new();
    let native = Native::new();
    let app = application(&fixture, native.clone(), true);
    let first = call(&app, fixture.create("readonly-crash", vec![])).await;
    let rule = reference(&first, "rule_ref");
    let scope = "automation:process-completion:alice";
    let key = format!("state:{rule}");
    {
        let metadata = fs::metadata(&fixture.gate).unwrap();
        let _gate = acquire_pinned(&fixture.gate, metadata.dev(), metadata.ino()).unwrap();
        let writer = Connection::open(&fixture.db).unwrap();
        let version: i64 = writer
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        writer
            .create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
                move |_| Ok(version),
            )
            .unwrap();
        // Crash after immutable rule admission but before its state write.
        writer
            .execute(
                "DELETE FROM settings WHERE scope=?1 AND setting_key=?2",
                [scope, key.as_str()],
            )
            .unwrap();
    }
    assert_eq!(
        call(&app, native_wait_query("native-parent")).await["blocked"],
        true
    );
    {
        let metadata = fs::metadata(&fixture.gate).unwrap();
        let _gate = acquire_pinned(&fixture.gate, metadata.dev(), metadata.ino()).unwrap();
        let mut writer = Writer::open_file(&fixture.db).unwrap();
        let mut state = first["wait"].clone();
        state["phase"] = serde_json::json!("delivery_unknown");
        writer
            .put_setting_once(scope, &key, &serde_json::to_string(&state).unwrap(), "now")
            .unwrap();
    }
    fixture.finish();
    fixture
        .execution_until(&reference(&first, "execution_ref"), |s| {
            s.record.receipt.is_some() && !s.record.finalization_pending
        })
        .await;
    assert_eq!(
        call(&app, native_wait_query("native-parent")).await["blocked"],
        true
    );
    let wrong_owner = raw_call(&app, "mallory", native_wait_query("native-parent")).await;
    assert_eq!(wrong_owner.is_error, Some(true));
    fixture
        .authority()
        .stop(
            &identity("alice"),
            &base_grants(),
            "global",
            "fixture stop",
            "now",
        )
        .unwrap();
    assert_eq!(
        call(&app, native_wait_query("native-parent")).await["reason"],
        "human_stop_active"
    );
    assert_eq!(native.submits.load(Ordering::SeqCst), 0);
    assert_eq!(native.snapshots.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.wake_intents(), 0);
}

#[tokio::test]
async fn lost_wake_ack_is_recovered_after_restart_without_another_native_turn() {
    let fixture = Fixture::new();
    let native = Native::new();
    native.lose_ack.store(true, Ordering::SeqCst);
    let app = application(&fixture, native.clone(), true);
    let first = call(&app, fixture.create("recover-wake-ack", vec![])).await;
    let rule = reference(&first, "rule_ref");
    fixture.finish();
    fixture
        .execution_until(&reference(&first, "execution_ref"), |s| {
            s.record.receipt.is_some()
        })
        .await;
    until_phase(&app, &rule, "delivery_unknown").await;
    assert_eq!(native.submits.load(Ordering::SeqCst), 1);
    drop(app);
    // The native session exposes the original admission after reconnect.
    native.recovery_enabled.store(true, Ordering::SeqCst);
    let restarted = application(&fixture, native.clone(), true);
    let recovered = until_phase(&restarted, &rule, "confirmed").await;
    assert_eq!(recovered["wait"]["wake_cancelled"], false);
    assert_eq!(native.submits.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.wake_intents(), 1);
    let reads = native.recoveries.load(Ordering::SeqCst);
    assert!(reads > 0);
    for _ in 0..3 {
        assert_eq!(
            call(&restarted, reconcile(&rule)).await["wait"]["phase"],
            "confirmed"
        );
    }
    assert_eq!(native.submits.load(Ordering::SeqCst), 1);
    assert_eq!(native.recoveries.load(Ordering::SeqCst), reads);
}

#[tokio::test]
async fn stop_after_durable_registration_before_launch_prevents_a_new_build_after_restart() {
    let fixture = Fixture::new();
    let native = Native::new();
    let binding = fixture.lease();
    let resource_ref = binding.resource_ref.clone();
    let request = fixture.create("crash-before-launch", vec![binding]);
    let catalog::Automation::Create {
        session_ref,
        request_key,
        rule:
            catalog::AutomationRule::ProcessCompletion {
                execution,
                bindings,
                wake_message,
            },
    } = request
    else {
        panic!("expected process fixture")
    };
    let catalog::ProcessExecution::Start {
        argv,
        cwd,
        deadline_unix_ms,
        stop_grace_ms,
        ..
    } = &execution
    else {
        panic!("expected supervised start")
    };
    let record = fixture
        .store()
        .prepare_start(StartRequest {
            scratch: None,
            io: None,
            principal_ref: "alice".into(),
            session_ref: session_ref.clone(),
            request_key: request_key.clone(),
            argv: argv.clone(),
            cwd: cwd.into(),
            deadline_unix_ms: *deadline_unix_ms,
            stop_grace_ms: stop_grace_ms.unwrap_or(2000),
        })
        .unwrap();
    herder::application::process_bindings::write_delegation(
        &fixture.store(),
        &record.execution_ref,
        "alice",
        &fixture.config.resources,
        bindings.clone(),
    )
    .unwrap();
    for binding in &bindings {
        claim::bind_execution(
            &fixture.config.resources,
            &binding.resource_ref,
            Authorization::Authorized,
            &binding.claim_id,
            "alice",
            binding.revision,
            &record.execution_ref,
        )
        .unwrap();
    }
    let rule = format!(
        "process-rule:{}",
        record.execution_ref.trim_start_matches("exec-")
    );
    let immutable = serde_json::json!({"version":1,"rule_ref":rule,"principal":"alice",
        "session_ref":session_ref,"request_key":request_key,"execution_ref":record.execution_ref,
        "execution":execution,"bindings":bindings,"wake_message":wake_message});
    {
        let metadata = fs::metadata(&fixture.gate).unwrap();
        let _gate = acquire_pinned(&fixture.gate, metadata.dev(), metadata.ino()).unwrap();
        let mut writer = Writer::open_file(&fixture.db).unwrap();
        writer
            .put_setting_once(
                "automation:process-completion:alice",
                &format!("rule:{rule}"),
                &immutable.to_string(),
                "now",
            )
            .unwrap();
        // Simulate a crash before the initial WaitState and supervisor launch.
    }
    fixture
        .authority()
        .stop(
            &identity("alice"),
            &base_grants(),
            "global",
            "stop before launch",
            "now",
        )
        .unwrap();
    let restarted = application(&fixture, native.clone(), true);
    let held = call(&restarted, reconcile(&rule)).await;
    assert_eq!(held["wait"]["phase"], "cancelled");
    assert!(held["execution"]["record"]["process"].is_null());
    assert!(held["execution"]["record"]["started_at_unix_ms"].is_null());
    assert_eq!(
        held["execution"]["record"]["receipt"]["tree_complete"],
        true
    );
    assert_eq!(
        held["execution"]["record"]["receipt"]["process_may_be_running"],
        false
    );
    assert_eq!(held["execution"]["record"]["finalization_pending"], false);
    assert!(
        claim::read_current(
            &fixture.config.resources,
            &resource_ref,
            Authorization::Authorized
        )
        .unwrap()
        .is_none()
    );
    assert_eq!(
        call(&restarted, native_wait_query("native-parent")).await["blocked"],
        true
    );
    {
        let metadata = fs::metadata(&fixture.gate).unwrap();
        let _gate = acquire_pinned(&fixture.gate, metadata.dev(), metadata.ino()).unwrap();
        let connection = Connection::open(&fixture.db).unwrap();
        let version: i64 = connection
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        connection
            .create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
                move |_| Ok(version),
            )
            .unwrap();
        connection
            .execute(
                "UPDATE humanstop_holds SET released_at='later' WHERE scope_ref='global'",
                [],
            )
            .unwrap();
    }
    for _ in 0..3 {
        let value = call(&restarted, reconcile(&rule)).await;
        assert_eq!(value["wait"]["phase"], "cancelled");
        assert!(value["execution"]["record"]["process"].is_null());
        assert!(value["execution"]["record"]["started_at_unix_ms"].is_null());
    }
    assert!(!fixture.root.join("runs").exists());
    assert_eq!(
        call(&restarted, native_wait_query("native-parent")).await["blocked"],
        false
    );
    assert_eq!(native.submits.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.wake_intents(), 0);
}


#[tokio::test]
async fn process_graph_only_reads_configured_current_owner_and_exact_terminal_evidence() {
    use serde_json::json;
    let fixture = Fixture::new();
    let native = Native::new();
    let app = application(&fixture, native.clone(), true);
    // The local path admitted at creation is an alias for the original cwd.
    // Once the process is live, retargeting the alias must not erase the wait.
    let alias = fixture.root.join("cwd-alias");
    let other = fixture.root.join("other-cwd");
    fs::create_dir(&other).unwrap();
    std::os::unix::fs::symlink(&fixture.root, &alias).unwrap();
    let mut request = fixture.create("graph-read-only", vec![]);
    let catalog::Automation::Create {
        rule: catalog::AutomationRule::ProcessCompletion {
            execution: catalog::ProcessExecution::Start { cwd, .. },
            ..
        },
        ..
    } = &mut request
    else {
        unreachable!()
    };
    *cwd = alias.display().to_string();
    let first = call(&app, request).await;
    let execution = reference(&first, "execution_ref");
    let rule = reference(&first, "rule_ref");
    fixture.execution_until(&execution, |s| s.confirmed_live).await;
    {
        let c = Connection::open(&fixture.db).unwrap();
        let raw: String = c.query_row(
            "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
            rusqlite::params!["automation:process-completion:alice", format!("rule:{rule}")],
            |r| r.get(0),
        ).unwrap();
        let legacy: Value = serde_json::from_str(&raw).unwrap();
        assert_eq!(legacy.as_object().unwrap().len(), 9);
        assert!(legacy.get("admitted_cwd").is_none());
        let companion: String = c.query_row(
            "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
            rusqlite::params!["automation:process-completion:alice", format!("cwd-binding:{rule}")],
            |r| r.get(0),
        ).unwrap();
        let proof: Value = serde_json::from_str(&companion).unwrap();
        assert_eq!(proof["cwd"], fixture.root.display().to_string());
        assert_eq!(proof["execution_ref"], execution);
    }
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&other, &alias).unwrap();
    let running = app.armed_process_waits(&identity("alice")).unwrap();
    assert_eq!(running["scope"], "authorized_process_waits");
    assert_eq!(running["complete"], true);
    assert_eq!(running["external_waits"], json!([
        {"waiter":"parent","kind":"process","target_ref":execution,"status":"running"}
    ]));
    assert!(!running.to_string().contains("herder-fixture"));
    assert!(!running.to_string().contains("Read the completed fixture receipt"));
    assert!(app.armed_process_waits(&identity("mallory")).is_err());
    let denied = application(&fixture, native.clone(), false)
        .armed_process_waits(&identity("alice")).unwrap();
    assert_eq!(denied["complete"], false);
    assert_eq!(denied["external_waits"], json!([]));
    assert!(!denied.to_string().contains(&execution));

    // A companion with a wrong execution payload is not a new grant. The
    // canonical alias cannot justify the projected edge when its proof fails.
    {
        let metadata = fs::metadata(&fixture.gate).unwrap();
        let _gate = acquire_pinned(&fixture.gate, metadata.dev(), metadata.ino()).unwrap();
        let mut writer = Writer::open_file(&fixture.db).unwrap();
        let scope = "automation:process-completion:alice";
        let key = format!("cwd-binding:{rule}");
        let (revision, raw) = writer.get_setting_versioned(scope, &key).unwrap().unwrap();
        let mut proof: Value = serde_json::from_str(&raw).unwrap();
        proof["payload_hash"] = json!("wrong");
        assert!(writer.compare_and_set_setting(scope, &key, revision, &proof.to_string(), "now").unwrap());
        drop(writer);
        drop(_gate);
        let invalid = app.armed_process_waits(&identity("alice")).unwrap();
        assert_eq!(invalid["complete"], false);
        assert_eq!(invalid["external_waits"], json!([]));
        let metadata = fs::metadata(&fixture.gate).unwrap();
        let _gate = acquire_pinned(&fixture.gate, metadata.dev(), metadata.ino()).unwrap();
        let mut writer = Writer::open_file(&fixture.db).unwrap();
        let (revision, _) = writer.get_setting_versioned(scope, &key).unwrap().unwrap();
        assert!(writer.compare_and_set_setting(scope, &key, revision, &raw, "now").unwrap());
    }

    // Create a genuine foreign-instance canonical binding in this fixture.
    // The local configured application must not project its process rule.
    struct ForeignId;
    impl SessionRefIssuer for ForeignId {
        fn issue(&self) -> Result<SessionRef, RegistryUnavailable> { Ok(SessionRef("foreign-session".into())) }
    }
    impl ScopeGenerationIssuer for ForeignId {
        fn issue(&self) -> Result<String, ()> { Ok("scope-foreign".into()) }
    }
    let foreign = InstanceRef { node: NodeRef("foreign-node".into()), instance_id:"foreign-instance".into() };
    let foreign_grant = Grant {
        principal:PrincipalId("alice".into()),
        resource:PrivateResource::Resource(format!("instance:{}", serde_json::to_string(&foreign).unwrap())),
        action:Action::Write,
    };
    let mut foreign_grants = base_grants();
    foreign_grants.push(foreign_grant);
    assert_eq!(fixture.authority().create_fresh_root(
        &identity("alice"), &foreign_grants,
        &Creator(SessionAddress{instance:foreign,native_session_id:"native-foreign".into()}),
        &ForeignId, &ForeignId,
        CreateRequest{intent_id:"foreign-create",task_id:"foreign-task",request_key:"foreign-key",specification:"fixture",now:"now",retain_until:"later"},
    ).unwrap(), CreateResult::Created(SessionRef("foreign-session".into())));
    // Synthetically persist identity-consistent rules with missing and
    // foreign bindings. The local process graph must reveal neither.
    {
        let metadata = fs::metadata(&fixture.gate).unwrap();
        let _gate = acquire_pinned(&fixture.gate, metadata.dev(), metadata.ino()).unwrap();
        let mut writer = Writer::open_file(&fixture.db).unwrap();
        let scope = "automation:process-completion:alice";
        let raw = writer.get_setting(scope, &format!("rule:{rule}")).unwrap().unwrap();
        for session in ["missing-binding", "foreign-session"] {
            let mut row: Value = serde_json::from_str(&raw).unwrap();
            let missing = herder::process::execution_ref_for("alice", session, "synthetic");
            let missing_rule = format!("process-rule:{}", missing.trim_start_matches("exec-"));
            row["session_ref"] = json!(session);
            row["request_key"] = json!("synthetic");
            row["execution_ref"] = json!(missing);
            row["rule_ref"] = json!(missing_rule);
            writer.put_setting_once(scope, &format!("rule:{missing_rule}"), &row.to_string(), "now").unwrap();
            writer.put_setting_once(scope, &format!("state:{missing_rule}"), &first["wait"].to_string(), "now").unwrap();
        }
    }
    let partial = app.armed_process_waits(&identity("alice")).unwrap();
    assert_eq!(partial["complete"], false);
    assert_eq!(partial["external_waits"], running["external_waits"]);
    assert!(!partial.to_string().contains("missing-binding"));
    assert!(!partial.to_string().contains("foreign-session"));
    fixture.finish();
    fixture.execution_until(&execution, |s| s.record.receipt.is_some() && !s.record.finalization_pending).await;
    let ended = app.armed_process_waits(&identity("alice")).unwrap();
    assert_eq!(ended["complete"], false);
    assert_eq!(ended["external_waits"], json!([
        {"waiter":"parent","kind":"process","target_ref":execution,"status":"ended"}
    ]));
    assert_eq!(native.submits.load(Ordering::SeqCst), 0);
    assert_eq!(native.snapshots.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.wake_intents(), 0);
}


#[test]
fn process_graph_marks_expired_unlaunched_evidence_without_inventing_completion() {
    use serde_json::json;
    let fixture = Fixture::new();
    let native = Native::new();
    let app = application(&fixture, native.clone(), true);
    let request_key = fixture.key("expired-graph");
    let cwd = fixture.root.clone();
    let record = fixture.store().prepare_start(StartRequest {
        principal_ref:"alice".into(), session_ref:"parent".into(), request_key:request_key.clone(),
        argv:vec!["/bin/true".into()], cwd:cwd.clone(), deadline_unix_ms:Some(1),
        stop_grace_ms:100, scratch:None, io:None,
    }).unwrap();
    let rule = format!("process-rule:{}", record.execution_ref.trim_start_matches("exec-"));
    // A persisted armed registration and a reserved local process whose
    // deadline passed, but no launch or terminal receipt is proven.
    {
        let metadata = fs::metadata(&fixture.gate).unwrap();
        let _gate = acquire_pinned(&fixture.gate, metadata.dev(), metadata.ino()).unwrap();
        let mut writer = Writer::open_file(&fixture.db).unwrap();
        let scope = "automation:process-completion:alice";
        let row = json!({"version":1,"rule_ref":rule,"principal":"alice","session_ref":"parent",
            "request_key":request_key,"execution_ref":record.execution_ref,
            "execution":{"mode":"start","argv":["/bin/true"],"cwd":cwd,"deadline_unix_ms":1,"stop_grace_ms":100},
            "bindings":[],"wake_message":"synthetic-private"});
        writer.put_setting_once(scope, &format!("rule:{rule}"), &row.to_string(), "now").unwrap();
        let state = json!({"phase":"armed","detail":null,"delivery_task":null,"wake_cancelled":false,"cancel_generation":0,"wake_message":null});
        writer.put_setting_once(scope, &format!("state:{rule}"), &state.to_string(), "now").unwrap();
    }
    let page = app.armed_process_waits(&identity("alice")).unwrap();
    assert_eq!(page["complete"], true);
    assert_eq!(page["external_waits"], json!([
        {"waiter":"parent","kind":"process","target_ref":record.execution_ref,
         "status":"pending","deadline_unix_ms":1,"expired":true}
    ]));
    assert_eq!(native.submits.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.wake_intents(), 0);
}
