use super::*;

#[tokio::test]
async fn non_codex_dispatch_omits_unsupported_create_options() {
    let directory = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let child = Arc::new(RecordingChild(Arc::clone(&requests)));
    let application = Arc::new(
        WorkflowApplication::open(&directory.path().join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: child.clone(),
                create_resolver: None,
                deliver: child,
                mcp: RelayLink::off(RelayOffReason::NoPin),
                callback: None,
                reader: Arc::new(NoCompletion),
                instance_ref: "test-instance".into(),
                cwd: directory.path().to_string_lossy().into_owned(),
                reads: OnceLock::new(),
            }),
    );
    let _job = application
        .start_run(
            "non-codex-options".into(),
            "export default async function main() { return await ask('x', { route: [{ model: 'gpt-6.1-terra', harness: 'opencode', effort: 'low' }] }); }".into(),
            Value::Null,
        )
        .unwrap();
    for _ in 0..100 {
        application.tick();
        if requests.lock().unwrap().len() >= 2 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(5)).await;
    }
    let requests = requests.lock().unwrap();
    assert_eq!(requests[0]["model"], Value::Null);
    assert_eq!(requests[0]["effort"], Value::Null);
    assert_eq!(requests[1]["effort"], Value::Null);
}

#[tokio::test]
async fn dispatch_carries_default_and_step_effort_to_create_and_deliver() {
    let directory = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let child = Arc::new(RecordingChild(Arc::clone(&requests)));
    let application = Arc::new(
        WorkflowApplication::open(&directory.path().join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: child.clone(),
                create_resolver: None,
                deliver: child,
                mcp: RelayLink::off(RelayOffReason::NoPin),
                callback: None,
                reader: Arc::new(NoCompletion),
                instance_ref: "test-instance".into(),
                cwd: directory.path().to_string_lossy().into_owned(),
                reads: OnceLock::new(),
            }),
    );
    for (source, expected) in [
        (
            "async function main() { return await ask('x', { route: [{ model: 'gpt-6.1-terra' }] }); }",
            "high",
        ),
        (
            "async function main() { return await ask('x', { route: [{ model: 'gpt-6.1-terra', effort: 'light' }] }); }",
            "low",
        ),
    ] {
        let job = application
            .jobs
            .start("workflow", format!("effort-{expected}"), None)
            .unwrap();
        application
            .advance(job.id.clone(), source.into(), Journal::new())
            .await;
        for _ in 0..100 {
            application.tick();
            if requests.lock().unwrap().len() >= if expected == "high" { 2 } else { 4 } {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
    }
    let requests = requests.lock().unwrap();
    assert_eq!(
        requests[0],
        json!({"kind":"create","model":"gpt-6.1-terra","effort":"high"})
    );
    assert_eq!(requests[1]["effort"], json!("high"));
    assert_eq!(
        requests[2],
        json!({"kind":"create","model":"gpt-6.1-terra","effort":"low"})
    );
    assert_eq!(requests[3]["effort"], json!("low"));
}

#[tokio::test]
async fn empty_final_answer_needs_a_schema_to_get_a_correction() {
    for structured in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let child = Arc::new(RecordingChild(Arc::clone(&requests)));
        let answers = vec![
            String::new(),
            r#"{"ok":true}"#.to_owned(),
        ];
        let application = Arc::new(
            WorkflowApplication::open(&directory.path().join("owner.db"))
                .unwrap()
                .with_host(WorkflowHost {
                    identity: principal(),
                    create: child.clone(),
                    create_resolver: None,
                    deliver: child,
                    mcp: RelayLink::off(RelayOffReason::NoPin),
                    callback: None,
                    reader: Arc::new(super::delivery_sequence::DeliveryBoundCompletion { requests: requests.clone(), answers, refuses_correction: false }),
                    instance_ref: "test-instance".into(),
                    cwd: directory.path().to_string_lossy().into_owned(),
                    reads: OnceLock::new(),
                }),
        );
        let schema = if structured {
            r#"schema: { type: "object", additionalProperties: false, required: ["ok"], properties: { ok: { type: "boolean" } } },"#
        } else {
            ""
        };
        let source = format!(r#"export default async function main() {{
            return await ask("return json", {{ {schema} route: [{{ model: "gpt-6.1-terra", harness: "codex" }}] }});
        }}"#);
        let job = application.start_run("empty-answer".into(), source, Value::Null).unwrap();
        let done = terminal_with_ticks(&application, &job.id).await;
        let requests = requests.lock().unwrap();
        if structured {
            assert_eq!(done.state, JobState::Completed, "{done:?}");
            assert_eq!(done.result, Some(json!({"ok": true})));
            assert_eq!(requests.len(), 3);
            assert_eq!(requests[1]["session_ref"], "recorded-session");
            assert_eq!(requests[2]["session_ref"], requests[1]["session_ref"]);
        } else {
            assert_eq!(done.state, JobState::Failed, "{done:?}");
            assert!(done.error.unwrap().contains("model answered with an empty text"));
            assert_eq!(requests.len(), 2);
        }
    }
}

#[tokio::test]
async fn schema_mismatch_after_two_corrections_falls_back_to_the_next_route() {
    let directory = tempfile::tempdir().unwrap();
    let deliveries = Arc::new(AtomicUsize::new(0));
    let answers = Arc::new(Mutex::new(std::collections::VecDeque::from([
        r#"{"wrong":1}"#.to_owned(),
        r#"{"wrong":2}"#.to_owned(),
        r#"{"wrong":3}"#.to_owned(),
        r#"{"ok":true}"#.to_owned(),
    ])));
    let application = Arc::new(
        WorkflowApplication::open(&directory.path().join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: Arc::new(FakeChild(Arc::clone(&deliveries))),
                create_resolver: None,
                deliver: Arc::new(FakeChild(Arc::clone(&deliveries))),
                mcp: RelayLink::off(RelayOffReason::NoPin),
                callback: None,
                reader: Arc::new(SequenceCompletion(answers)),
                instance_ref: "test-instance".into(),
                cwd: directory.path().to_string_lossy().into_owned(),
                reads: OnceLock::new(),
            }),
    );
    let job = application
        .start_run(
            "schema-fallback".into(),
            r#"export default async function main() {
                    return await ask("return json", { schema: {
                        type: "object", additionalProperties: false, required: ["ok"],
                        properties: { ok: { type: "boolean" } }
                    }, route: [{ model: "gpt-6.1-terra", harness: "codex" }, { model: "gpt-6.2-sol", harness: "codex" }] });
                }"#
            .into(),
            Value::Null,
        )
        .unwrap();
    let done = terminal_with_ticks(&application, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.result, Some(json!({"ok": true})));
    assert_eq!(deliveries.load(Ordering::SeqCst), 7);
}

#[tokio::test]
async fn refused_schema_correction_falls_back_to_the_next_route() {
    let directory = tempfile::tempdir().unwrap();
    let requests = Arc::new(Mutex::new(Vec::new()));
    let answers = vec![
        r#"{"wrong":true}"#.to_owned(),
        r#"{"ok":true}"#.to_owned(),
    ];
    let application = Arc::new(
        WorkflowApplication::open(&directory.path().join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: Arc::new(RefusingSchemaCorrectionChild(Arc::clone(&requests))),
                create_resolver: None,
                deliver: Arc::new(RefusingSchemaCorrectionChild(Arc::clone(&requests))),
                mcp: RelayLink::off(RelayOffReason::NoPin),
                callback: None,
                reader: Arc::new(super::delivery_sequence::DeliveryBoundCompletion { requests: requests.clone(), answers, refuses_correction: true }),
                instance_ref: "test-instance".into(),
                cwd: directory.path().to_string_lossy().into_owned(),
                reads: OnceLock::new(),
            }),
    );
    let job = application
        .start_run(
            "schema-refusal-fallback".into(),
            r#"export default async function main() {
                    return await ask("return json", { schema: {
                        type: "object", additionalProperties: false, required: ["ok"],
                        properties: { ok: { type: "boolean" } }
                    }, route: [{ model: "gpt-6.1-terra", harness: "codex" }, { model: "gpt-6.2-sol", harness: "codex" }] });
                }"#
            .into(),
            Value::Null,
        )
        .unwrap();
    let done = terminal_with_ticks(&application, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.result, Some(json!({"ok": true})));
    let creates = requests
        .lock()
        .unwrap()
        .iter()
        .filter(|request| request["kind"] == "create")
        .map(|request| request["model"].clone())
        .collect::<Vec<_>>();
    assert_eq!(creates, vec![json!("gpt-6.1-terra"), json!("gpt-6.2-sol")]);
}

#[tokio::test]
async fn dispatch_success_or_failure_cannot_overwrite_a_requested_stop() {
    struct StopOnDelivery(Arc<JobRegistry>, String, bool);
    impl ApplicationPort for StopOnDelivery {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                if matches!(request, catalog::Request::Deliver(_)) {
                    self.0.cancel(&self.1).unwrap();
                    return Some(if self.2 {
                        CallToolResult::structured(json!({"outcome":"confirmed"}))
                    } else {
                        CallToolResult::structured_error(
                            json!({"code":"refused","effect":"none"}),
                        )
                    });
                }
                Some(CallToolResult::structured(
                    json!({"session_ref":"worker","address":{"native_session_id":"native"}}),
                ))
            })
        }
    }
    for delivered in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = app
            .jobs
            .start("workflow", "stop-dispatch-race", None)
            .unwrap();
        app.jobs
            .update(&job.id, |job| job.state = JobState::Waiting)
            .unwrap();
        let child = Arc::new(StopOnDelivery(app.jobs.clone(), job.id.clone(), delivered));
        let host = Arc::new(WorkflowHost {
            identity: principal(),
            create: child.clone(),
            deliver: child,
            create_resolver: None,
            reader: Arc::new(SequenceCompletion(Arc::new(Mutex::new(Default::default())))),
            mcp: RelayLink::off(RelayOffReason::NoPin),
            callback: None,
            instance_ref: "fixture".into(),
            cwd: "/tmp/worktree".into(),
            reads: OnceLock::new(),
        });
        let call = PendingCall {
            key: "0:agent.ask".into(),
            kind: "agent.ask".into(),
            args: json!({"prompt":"fixture","mutating":true}),
            issued_rev: 0,
        };
        app.jobs
            .update(&job.id, |job| {
                job.result = Some(json!({"pending": [&call], "dispatch": {}}));
            })
            .unwrap();
        app.dispatch_agent(job.id.clone(), String::new(), Journal::new(), call, host)
            .await;
        let stopped = app.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(stopped.state, JobState::Cancelling, "delivered={delivered}");
        assert_eq!(
            repair_worker(&stopped).is_some(),
            delivered,
            "delivered={delivered}"
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn a_failed_mutating_worker_fences_an_aliased_worktree_until_confirmed() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("checkout");
    let alias = directory.path().join("alias");
    let other_path = directory.path().join("other");
    fs::create_dir(&path).unwrap();
    fs::create_dir(&other_path).unwrap();
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    let answers = Arc::new(Mutex::new(std::collections::VecDeque::new()));
    let child = Arc::new(FakeChild(Arc::new(AtomicUsize::new(0))));
    let app = WorkflowApplication::open(&directory.path().join("owner.db"))
        .unwrap()
        .with_host(WorkflowHost {
            identity: principal(),
            create: child.clone(),
            deliver: child,
            create_resolver: None,
            reader: Arc::new(SequenceCompletion(answers.clone())),
            mcp: RelayLink::off(RelayOffReason::NoPin),
            callback: None,
            instance_ref: "fixture".into(),
            cwd: "/tmp/worktree".into(),
            reads: OnceLock::new(),
        });
    let metadata = json!({"args":{"repo":"owner/repo","pr":2,"worktree":path},
        "repair_worker":{"native_session_id":"worker","key":"2:agent.ask"}});
    let (job, _) = app
        .jobs
        .admit(
            "workflow",
            "coderabbit-fix:previous",
            None,
            Some(metadata),
            |_| false,
        )
        .unwrap();
    app.jobs
        .update(&job.id, |job| job.state = JobState::Failed)
        .unwrap();
    let candidate =
        json!({"args":{"repo":"owner/repo","pr":3,"worktree":alias},"isolated_policy":"pin"});
    let failed = app.jobs.get(&job.id).unwrap().unwrap();
    assert!(repair_conflicts(&failed, &candidate, true));
    assert!(repair_conflicts(&failed, &candidate, false));
    let mut alternative = candidate.clone();
    alternative["args"]["worktree"] = json!(format!("{}/", path.display()));
    assert!(repair_conflicts(&failed, &alternative, false));
    alternative["args"]["worktree"] = json!(other_path);
    assert!(!repair_conflicts(&failed, &alternative, false));
    let (queued, _) = app
        .jobs
        .admit(
            "workflow",
            "coderabbit-fix:github:1:3",
            None,
            Some(candidate.clone()),
            |_| false,
        )
        .unwrap();
    app.tick();
    assert_eq!(
        app.jobs.get(&queued.id).unwrap().unwrap().state,
        JobState::Queued
    );
    answers.lock().unwrap().push_back("done".into());
    app.tick();
    let confirmed = app.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(confirmed.updated_at_ms, failed.updated_at_ms);
    assert_eq!(confirmed.state, JobState::Failed);
    assert!(!repair_conflicts(&confirmed, &candidate, true));
    assert_eq!(
        app.jobs.get(&queued.id).unwrap().unwrap().state,
        JobState::Queued
    );
}

#[tokio::test]
async fn overlapping_remote_answers_keep_both_journal_entries() {
    let directory = tempfile::tempdir().unwrap();
    let application = hosted(directory.path(), Arc::new(FakeChild(Arc::default())));
    let source =
        "async function main() { return await Promise.all([ask('first'), ask('second')]); }";
    let initial = Journal::new();
    let StepResult::Suspended(pending) = run_step(source, &initial, &Value::Null) else {
        panic!("both asks should be pending");
    };
    let job = application
        .jobs
        .start("workflow", "parallel", None)
        .unwrap();
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.result =
                Some(json!({"source": source, "journal": initial, "pending": pending}));
        })
        .unwrap();

    // Both remote polls started before either answer was stored.
    let settle = |index: usize| {
        let call = &pending[index];
        let completion = WorkflowCompletion {
            message_id: format!("message-{index}"),
            text: index.to_string(),
        };
        let dispatch = json!({"remote": true});
        let application = &application;
        let id = &job.id;
        let initial = &initial;
        async move {
            application
                .settle_agent_answer(
                    id,
                    source,
                    initial,
                    call,
                    &dispatch,
                    &completion,
                    application.host.as_ref().unwrap().clone(),
                )
                .await;
        }
    };
    settle(0).await;
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            let stored = application.jobs.get(&job.id).unwrap().unwrap();
            if stored.state == JobState::Waiting {
                assert_eq!(stored.result.unwrap()["journal"]["0:agent.ask"]["value"], 0);
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    settle(1).await;
    let done = tokio::time::timeout(Duration::from_secs(2), terminal(&application, &job.id))
        .await
        .expect("both remote answers should complete the workflow");
    assert_eq!(done.state, JobState::Completed);
    assert_eq!(done.result.unwrap(), json!([0, 1]));
}

#[tokio::test]
async fn schema_correction_requires_persisted_claim() {
    let directory = tempfile::tempdir().unwrap();
    let sends = Arc::new(AtomicUsize::new(0));
    let port: Arc<dyn ApplicationPort> = Arc::new(CountingDeliver(sends.clone(), None));
    let application = hosted(directory.path(), port);
    let job = application
        .jobs
        .start("workflow", "correction-claim", None)
        .unwrap();
    let call = PendingCall {
        key: "0:agent.ask".into(),
        kind: "agent.ask".into(),
        args: json!({}),
        issued_rev: 0,
    };
    let dispatch = json!({"session_ref":"session:child", "schema":{"type":"object", "required":["ok"]}, "schema_retries":2});
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.result = Some(json!({"pending":[call], "dispatch":{"0:agent.ask":dispatch}}));
        })
        .unwrap();
    let tmp = WorkflowApplication::workflow_jobs_path(&directory.path().join("owner.db"))
        .with_extension("tmp");
    std::fs::create_dir(&tmp).unwrap();
    application
        .settle_agent_answer(
            &job.id,
            "source",
            &Journal::new(),
            &call,
            &dispatch,
            &WorkflowCompletion {
                message_id: "answer".into(),
                text: "{}".into(),
            },
            application.host.as_ref().unwrap().clone(),
        )
        .await;
    assert_eq!(sends.load(Ordering::SeqCst), 0);
}

#[tokio::test]
async fn schema_correction_does_not_reopen_a_cancelling_workflow() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(RecordingChild(Arc::new(Mutex::new(Vec::new()))));
    let application = Arc::new(
        WorkflowApplication::open(&directory.path().join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: child.clone(),
                create_resolver: None,
                deliver: child.clone(),
                mcp: RelayLink::off(RelayOffReason::NoPin),
                callback: None,
                reader: Arc::new(NoCompletion),
                instance_ref: "test-instance".into(),
                cwd: directory.path().to_string_lossy().into_owned(),
                reads: OnceLock::new(),
            }),
    );
    let call = PendingCall {
        key: "0:agent.ask".into(),
        kind: "agent.ask".into(),
        args: json!({}),
        issued_rev: 0,
    };
    let dispatch = json!({
        "session_ref": "recorded-session",
        "schema": {"type":"object","required":["ok"]},
        "schema_attempts": 0,
        "schema_retries": 2
    });
    let job = application
        .jobs
        .start("workflow", "cancelling", None)
        .unwrap();
    application
        .jobs
        .update(&job.id, |job| {
            job.result = Some(json!({
                "pending": [call],
                "dispatch": {"0:agent.ask": dispatch}
            }));
            job.state = JobState::Waiting;
        })
        .unwrap();
    application.jobs.cancel(&job.id).unwrap();
    let dispatch = json!({
        "session_ref": "recorded-session",
        "schema": {"type":"object","required":["ok"]},
        "schema_attempts": 0,
        "schema_retries": 2
    });
    application
        .settle_agent_answer(
            &job.id,
            "source",
            &Journal::new(),
            &PendingCall {
                key: "0:agent.ask".into(),
                kind: "agent.ask".into(),
                args: json!({}),
                issued_rev: 0,
            },
            &dispatch,
            &WorkflowCompletion {
                message_id: "answer-1".into(),
                text: r#"{"wrong":true}"#.into(),
            },
            application.host.as_ref().unwrap().clone(),
        )
        .await;
    assert!(child.0.lock().unwrap().is_empty());
    assert_eq!(
        application.jobs.get(&job.id).unwrap().unwrap().state,
        JobState::Cancelling
    );
}
