use super::*;

#[tokio::test]
async fn duplicate_registration_restart_and_reconcile_start_and_wake_once() {
    let fixture = Fixture::new();
    let native = Native::new();
    let app = application(&fixture, native.clone(), true);
    let first = call(&app, fixture.create("restart", vec![])).await;
    let rule = reference(&first, "rule_ref");
    let execution = reference(&first, "execution_ref");
    assert_eq!(first["wait"]["phase"], "armed");
    drop(app);
    let restarted = application(&fixture, native.clone(), true);
    let duplicate = call(&restarted, fixture.create("restart", vec![])).await;
    assert_eq!(duplicate["rule_ref"], first["rule_ref"]);
    assert_eq!(duplicate["execution_ref"], first["execution_ref"]);
    fixture.finish();
    fixture
        .execution_until(&execution, |s| s.record.receipt.is_some())
        .await;
    until_phase(&restarted, &rule, "confirmed").await;
    for _ in 0..3 {
        call(&restarted, reconcile(&rule)).await;
    }
    assert_eq!(native.submits.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.wake_intents(), 1);
    assert_eq!(
        fs::read_to_string(fixture.root.join("runs")).unwrap(),
        "run\n"
    );
}

#[tokio::test]
async fn completion_available_during_registration_returns_ready_without_wake() {
    let fixture = Fixture::new();
    let native = Native::new();
    let app = application(&fixture, native.clone(), true);
    let key = fixture.key("instant");
    let argv = vec!["/bin/true".to_owned()];
    let record = fixture
        .store()
        .prepare_start(StartRequest {
            scratch: None,
            io: None,
            principal_ref: "alice".into(),
            session_ref: "parent".into(),
            request_key: key.clone(),
            argv: argv.clone(),
            cwd: fixture.root.clone(),
            deadline_unix_ms: None,
            stop_grace_ms: 100,
        })
        .unwrap();
    fixture
        .store()
        .launch_prepared_with_backend(
            &record.execution_ref,
            Path::new(env!("CARGO_BIN_EXE_herder_process_worker")),
            if cfg!(target_os = "macos") {
                WorkerBackend::LaunchdUser
            } else {
                WorkerBackend::Direct
            },
        )
        .unwrap();
    fixture
        .execution_until(&record.execution_ref, |s| s.record.receipt.is_some())
        .await;
    let value = call(
        &app,
        catalog::Automation::Create {
            session_ref: "parent".into(),
            request_key: key,
            rule: catalog::AutomationRule::ProcessCompletion {
                execution: catalog::ProcessExecution::Start {
                    scratch: None,
                    argv,
                    cwd: fixture.root.display().to_string(),
                    deadline_unix_ms: None,
                    stop_grace_ms: Some(100),
                },
                bindings: vec![],
                wake_message: "Already complete.".into(),
            },
        },
    )
    .await;
    assert_eq!(value["wait"]["phase"], "ready");
    let rule = reference(&value, "rule_ref");
    drop(app);
    let restarted = application(&fixture, native.clone(), true);
    assert_eq!(
        call(&restarted, reconcile(&rule)).await["wait"]["phase"],
        "ready"
    );
    assert_eq!(native.submits.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.wake_intents(), 0);
}

#[tokio::test]
async fn concurrent_reconciliation_admits_one_wake_intent() {
    let fixture = Fixture::new();
    let native = Native::new();
    let app = application(&fixture, native.clone(), true);
    let first = call(&app, fixture.create("concurrent", vec![])).await;
    let rule = reference(&first, "rule_ref");
    fixture.finish();
    fixture
        .execution_until(&reference(&first, "execution_ref"), |s| {
            s.record.receipt.is_some()
        })
        .await;
    let (a, b, c, d) = tokio::join!(
        raw_call(&app, "alice", reconcile(&rule)),
        raw_call(&app, "alice", reconcile(&rule)),
        raw_call(&app, "alice", reconcile(&rule)),
        raw_call(&app, "alice", reconcile(&rule)),
    );
    for result in [a, b, c, d] {
        let value = result.structured_content.unwrap();
        if result.is_error == Some(true) {
            // The existing authority gate is deliberately nonblocking. Contending
            // readers may defer, but every admitted wake must share one intent.
            assert_eq!(value["code"], "scope_unavailable", "{value}");
        } else {
            assert_eq!(value["rule_ref"], rule);
        }
    }
    until_phase(&app, &rule, "confirmed").await;
    assert_eq!(native.submits.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.wake_intents(), 1);
}

#[tokio::test]
async fn busy_parent_defers_background_wake_and_background_releases_its_owner() {
    let fixture = Fixture::new();
    let native = Native::new();
    native.busy.store(true, Ordering::SeqCst);
    let app = application(&fixture, native.clone(), true);
    let first = call(&app, fixture.create("busy", vec![])).await;
    app.start_background(identity("alice"));
    fixture.finish();
    fixture
        .execution_until(&reference(&first, "execution_ref"), |s| {
            s.record.receipt.is_some()
        })
        .await;
    wait_counter(&native.snapshots, 1).await;
    assert_eq!(native.submits.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.wake_intents(), 0);
    native.busy.store(false, Ordering::SeqCst);
    wait_counter(&native.submits, 1).await;
    until_phase(&app, &reference(&first, "rule_ref"), "confirmed").await;
    let weak = Arc::downgrade(&app);
    drop(app);
    tokio::time::timeout(Duration::from_secs(4), async {
        while weak.strong_count() != 0 {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("background task retained its application after owner drop");
    assert_eq!(native.submits.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn paused_and_deleted_wakes_still_recover_failed_lease_finalization() {
    for delete in [false, true] {
        let fixture = Fixture::new();
        let native = Native::new();
        let app = application(&fixture, native.clone(), true);
        let binding = fixture.lease();
        let first = call(&app, fixture.create("cancel-wake", vec![binding.clone()])).await;
        let rule = reference(&first, "rule_ref");
        let execution = reference(&first, "execution_ref");
        fixture
            .execution_until(&execution, |s| s.confirmed_live)
            .await;
        let value = call(
            &app,
            catalog::Automation::Get {
                rule_ref: rule.clone(),
            },
        )
        .await;
        let revision = value["revision"].as_u64().unwrap();
        let action = if delete {
            catalog::Automation::Delete {
                rule_ref: rule.clone(),
                revision,
            }
        } else {
            catalog::Automation::Pause {
                rule_ref: rule.clone(),
                revision,
            }
        };
        let cancelled = call(&app, action).await;
        assert_eq!(cancelled["wait"]["wake_cancelled"], true);
        let cancelled_phase = reference(&cancelled["wait"], "phase");
        assert!(matches!(cancelled_phase.as_str(), "cancelled" | "paused"));
        let marker = fixture.config.resources.root.join("storage.json");
        let original_marker = fs::read(&marker).unwrap();
        fs::write(&marker, b"{temporarily unavailable").unwrap();
        fixture.finish();
        fixture
            .execution_until(&execution, |s| {
                s.record.receipt.is_some() && s.record.finalization_pending
            })
            .await;
        fs::write(&marker, original_marker).unwrap();
        let reconciled = call(&app, reconcile(&rule)).await;
        assert_eq!(reconciled["wait"]["phase"], cancelled_phase);
        assert!(
            claim::read_by_claim_id(
                &fixture.config.resources,
                &binding.resource_ref,
                Authorization::Authorized,
                CLAIM
            )
            .unwrap()
            .is_none(),
            "{reconciled}"
        );
        assert_eq!(native.submits.load(Ordering::SeqCst), 0);
        assert_eq!(fixture.wake_intents(), 0);
    }
}

#[tokio::test]
async fn lost_native_ack_never_resubmits_after_restart() {
    let fixture = Fixture::new();
    let native = Native::new();
    native.lose_ack.store(true, Ordering::SeqCst);
    let app = application(&fixture, native.clone(), true);
    let first = call(&app, fixture.create("lost-ack", vec![])).await;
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
    let restarted = application(&fixture, native.clone(), true);
    call(&restarted, fixture.create("lost-ack", vec![])).await;
    for _ in 0..4 {
        assert_eq!(
            call(&restarted, reconcile(&rule)).await["wait"]["phase"],
            "delivery_unknown"
        );
    }
    assert_eq!(native.submits.load(Ordering::SeqCst), 1);
    assert_eq!(fixture.wake_intents(), 1);
}

#[tokio::test]
async fn wait_status_cancelled_unknown_wake_stays_blocked_after_stop_release_without_resubmit() {
    for cancellation in ["delete", "human_stop"] {
        let fixture = Fixture::new();
        let native = Native::new();
        native.lose_ack.store(true, Ordering::SeqCst);
        let app = application(&fixture, native.clone(), true);
        let first = call(&app, fixture.create(cancellation, vec![])).await;
        let rule = reference(&first, "rule_ref");
        fixture.finish();
        fixture
            .execution_until(&reference(&first, "execution_ref"), |s| {
                s.record.receipt.is_some() && !s.record.finalization_pending
            })
            .await;
        let unknown = until_phase(&app, &rule, "delivery_unknown").await;
        assert_eq!(native.submits.load(Ordering::SeqCst), 1);
        assert_eq!(
            call(&app, native_wait_query("native-parent")).await["blocked"],
            true
        );
        if cancellation == "delete" {
            let deleted = call(
                &app,
                catalog::Automation::Delete {
                    rule_ref: rule.clone(),
                    revision: unknown["revision"].as_u64().unwrap(),
                },
            )
            .await;
            assert_eq!(deleted["wait"]["phase"], "cancelled");
        } else {
            fixture
                .authority()
                .stop(
                    &identity("alice"),
                    &base_grants(),
                    "global",
                    "fixture stop after uncertain wake",
                    "now",
                )
                .unwrap();
            assert_eq!(
                call(&app, native_wait_query("native-parent")).await["reason"],
                "human_stop_active"
            );
            let metadata = fs::metadata(&fixture.gate).unwrap();
            let _gate = acquire_pinned(&fixture.gate, metadata.dev(), metadata.ino()).unwrap();
            let connection = Connection::open(&fixture.db).unwrap();
            let version: i64 = connection
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap();
            connection
                .create_scalar_function(
                    "herder_writer_version",
                    0,
                    FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
                    move |_| Ok(version),
                )
                .unwrap();
            // An independently authorized later hold release cannot erase the
            // old native handoff's still uncertain receipt.
            connection
                .execute(
                    "UPDATE humanstop_holds SET released_at='later' WHERE scope_ref='global'",
                    [],
                )
                .unwrap();
        }
        drop(app);
        let restarted = application(&fixture, native.clone(), true);
        let before_reads = (
            native.snapshots.load(Ordering::SeqCst),
            native.recoveries.load(Ordering::SeqCst),
            native.reconciliations.load(Ordering::SeqCst),
        );
        let status = call(&restarted, native_wait_query("native-parent")).await;
        assert_eq!(status["blocked"], true, "{cancellation}: {status}");
        assert_eq!(status["ruleRefs"], serde_json::json!([rule]));
        assert_eq!(
            (
                native.snapshots.load(Ordering::SeqCst),
                native.recoveries.load(Ordering::SeqCst),
                native.reconciliations.load(Ordering::SeqCst)
            ),
            before_reads
        );
        let result = call(&restarted, reconcile(&rule)).await;
        assert_eq!(result["wait"]["phase"], "cancelled");
        assert_eq!(
            call(&restarted, native_wait_query("native-parent")).await["blocked"],
            true
        );
        assert_eq!(native.submits.load(Ordering::SeqCst), 1);
        assert_eq!(fixture.wake_intents(), 1);
        {
            let metadata = fs::metadata(&fixture.gate).unwrap();
            let _gate = acquire_pinned(&fixture.gate, metadata.dev(), metadata.ino()).unwrap();
            let connection = Connection::open(&fixture.db).unwrap();
            let version: i64 = connection
                .pragma_query_value(None, "user_version", |row| row.get(0))
                .unwrap();
            connection
                .create_scalar_function(
                    "herder_writer_version",
                    0,
                    FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
                    move |_| Ok(version),
                )
                .unwrap();
            // A row under the original computed task with a foreign binding is
            // inconsistent evidence, never proof that this wake had no intent.
            assert_eq!(
                connection
                    .execute(
                        "UPDATE intents SET target='foreign-session' WHERE task_id=?1",
                        [unknown["wait"]["delivery_task"].as_str().unwrap()]
                    )
                    .unwrap(),
                1
            );
        }
        assert_eq!(
            call(&restarted, native_wait_query("native-parent")).await["blocked"],
            true
        );
        assert_eq!(native.submits.load(Ordering::SeqCst), 1);
    }
}

#[tokio::test]
async fn installed_process_grant_and_session_grant_are_both_required() {
    let fixture = Fixture::new();
    let native = Native::new();
    let app = application(&fixture, native.clone(), true);
    let denied = raw_call(&app, "mallory", fixture.create("denied-principal", vec![])).await;
    assert_eq!(denied.is_error, Some(true));
    assert_eq!(
        denied.structured_content.unwrap()["code"],
        "process_grant_required"
    );
    let no_session = application(&fixture, native.clone(), false);
    let denied = raw_call(
        &no_session,
        "alice",
        fixture.create("denied-session", vec![]),
    )
    .await;
    assert_eq!(denied.is_error, Some(true));
    assert_eq!(
        denied.structured_content.unwrap()["code"],
        "session_grant_required"
    );
    assert_eq!(
        fs::read_dir(&fixture.config.execution_root)
            .unwrap()
            .filter_map(Result::ok)
            .filter(|e| e.file_name().to_string_lossy().starts_with("exec-"))
            .count(),
        0
    );
    assert_eq!(native.submits.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn human_stop_then_release_does_not_reauthorize_an_old_wake() {
    let fixture = Fixture::new();
    let native = Native::new();
    native.busy.store(true, Ordering::SeqCst);
    let app = application(&fixture, native.clone(), true);
    let request = fixture.create("human-stop", vec![]);
    let first = call(&app, request.clone()).await;
    let rule = reference(&first, "rule_ref");
    fixture
        .authority()
        .stop(
            &identity("alice"),
            &base_grants(),
            "global",
            "test HumanStop",
            "now",
        )
        .unwrap();
    {
        let metadata = fs::metadata(&fixture.gate).unwrap();
        let _gate = acquire_pinned(&fixture.gate, metadata.dev(), metadata.ino()).unwrap();
        let writer = Connection::open(&fixture.db).unwrap();
        let version: i64 = writer
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .unwrap();
        writer
            .create_scalar_function(
                "herder_writer_version",
                0,
                FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
                move |_| Ok(version),
            )
            .unwrap();
        // Simulate an independently authorized later release of the global hold.
        writer
            .execute(
                "UPDATE humanstop_holds SET released_at='later' WHERE scope_ref='global'",
                [],
            )
            .unwrap();
    }
    native.busy.store(false, Ordering::SeqCst);
    fixture.finish();
    fixture
        .execution_until(&reference(&first, "execution_ref"), |s| {
            s.record.receipt.is_some()
        })
        .await;
    drop(app);
    let restarted = application(&fixture, native.clone(), true);
    let replay = call(&restarted, request).await;
    assert_eq!(replay["wait"]["wake_cancelled"], true);
    for _ in 0..3 {
        assert_eq!(
            call(&restarted, reconcile(&rule)).await["wait"]["wake_cancelled"],
            true
        );
    }
    assert_eq!(native.submits.load(Ordering::SeqCst), 0);
    assert_eq!(fixture.wake_intents(), 0);
}
