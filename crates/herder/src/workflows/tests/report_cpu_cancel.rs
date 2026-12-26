use super::*;

#[tokio::test]
async fn report_is_journaled_and_visible_in_status() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application.start_run(
        "report-test".into(),
        "export default async function main() { await report({count: 1}); await report({count: 2}); return 'done'; }".into(),
        Value::Null,
    ).unwrap();
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    let events = done.metadata.unwrap()["events"].as_array().unwrap().clone();
    assert_eq!(
        events
            .iter()
            .filter(|event| event["kind"] == "report")
            .count(),
        2
    );
    assert_eq!(last_report(&events), json!({"count": 2}));
    let status = application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Status {
                instance_ref: None,
                run_id: job.id,
            }),
        )
        .await
        .unwrap()
        .structured_content
        .unwrap();
    assert_eq!(status["run"]["last_report"], json!({"count": 2}));
}

#[test]
fn report_helper_suspends_through_run_step() {
    let StepResult::Suspended(pending) = run_step(
        "async function main() { await report({count: 1}); }",
        &Journal::new(),
        &Value::Null,
    ) else {
        panic!("report must suspend")
    };
    assert_eq!(pending[0].kind, "report");
    assert_eq!(pending[0].args, json!({"value": {"count": 1}}));
}

#[tokio::test]
async fn cancellation_wins_race_after_schema_correction_claim() {
    let directory = tempfile::tempdir().unwrap();
    let sends = Arc::new(AtomicUsize::new(0));
    let port: Arc<dyn ApplicationPort> = Arc::new(CountingDeliver(sends.clone(), None));
    let application = Arc::new(hosted(directory.path(), port));
    let job = application
        .jobs
        .start("workflow", "correction-cancel-race", None)
        .unwrap();
    let call = PendingCall {
        key: "0:agent.ask".into(),
        kind: "agent.ask".into(),
        args: json!({}),
        issued_rev: 0,
    };
    let dispatch = json!({
        "session_ref":"session:child",
        "native_session_id":"child",
        "schema":{"type":"object","required":["ok"]},
        "schema_attempts":0,
        "schema_retries":2
    });
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.result = Some(json!({
                "pending":[call],
                "dispatch":{"0:agent.ask":dispatch},
                "journal":{}
            }));
        })
        .unwrap();

    let settling = {
        let application = application.clone();
        let id = job.id.clone();
        let call = call.clone();
        let dispatch = dispatch.clone();
        tokio::spawn(async move {
            application
                .settle_agent_answer(
                    &id,
                    "source",
                    &Journal::new(),
                    &call,
                    &dispatch,
                    &WorkflowCompletion {
                        message_id: "bad-answer".into(),
                        text: "{}".into(),
                    },
                    application.host.as_ref().unwrap().clone(),
                )
                .await;
        })
    };
    loop {
        let current = application.jobs.get(&job.id).unwrap().unwrap();
        if current.result.as_ref().unwrap()["dispatch"]["0:agent.ask"]["correction_claim"]
            == json!(1)
        {
            application.jobs.cancel(&job.id).unwrap();
            break;
        }
        tokio::task::yield_now().await;
    }
    settling.await.unwrap();

    assert_eq!(sends.load(Ordering::SeqCst), 0);
    assert_eq!(
        application.jobs.get(&job.id).unwrap().unwrap().state,
        JobState::Cancelling
    );
}

#[tokio::test]
async fn main_without_return_completes_with_null() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .start_run(
            "quiet".into(),
            "export default async function main() {\n  await log(\"done\");\n}".into(),
            Value::Null,
        )
        .unwrap();
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    // JSON null and an absent result read the same; the run is complete either way.
    assert!(done.result.is_none());
    assert_eq!(done.metadata.unwrap()["events"][0]["value"], json!("done"));
}

#[tokio::test]
async fn unsupported_wait_kind_fails_with_an_explanation() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .start_run(
            "wait-session".into(),
            "export default async function main() {\n  await wait({ kind: \"session\", session_ref: \"session:x\" });\n  return 1;\n}".into(),
            Value::Null,
        )
        .unwrap();
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Failed, "{done:?}");
    let error = done.error.unwrap();
    assert!(
        error.contains('\'') && error.contains("session") && error.contains("timer"),
        "{error}"
    );
}

#[test]
fn readable_child_titles_keep_meaning_and_omit_job_ids() {
    assert_eq!(
        child_title("review", Some("development"), "ignored"),
        "review · development"
    );
    assert_eq!(
        child_title("review", None, "Fix, the tests!\nextra"),
        "review · Fix the tests"
    );
    assert_eq!(
        child_title(
            "review",
            None,
            "one two three four five six seven eight nine ten"
        ),
        "review · one two three four five six seven eight"
    );
    let title = child_title(
        "a-very-long-workflow-name-that-should-be-shortened-significantly",
        Some("development"),
        "ignored",
    );
    assert!(title.chars().count() <= 60 && title.ends_with("development"));
    assert!(!child_title("job-abcd", None, "job-123 fix").contains("job-"));
    let title = child_title("review", None, "Fix job-abcd1234 and run-9876abcd now");
    assert!(
        !title.contains("abcd1234") && !title.contains("9876abcd"),
        "{title}"
    );
}

#[tokio::test]
async fn opt_in_cpu_budget_stops_spinning_workflow() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .start_run_with_limit(
            "budget".into(),
            "export default async function main() { while (true) {} }".into(),
            Value::Null,
            Some(30),
            None,
        )
        .unwrap();
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Failed);
    assert!(done.error.unwrap().starts_with("cpu_budget_exceeded:"));
}

#[tokio::test]
async fn manual_retry_uses_requested_cpu_budget() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let start = |limit| application.admit_workflow_run(
        "budget-retry".into(),
        "export const limits = { cpuMs: 30 }; export default async function main() { while (true) {} }".into(),
        Value::Null, limit, Some("retry".into()), None,
    );
    let job = start(None).unwrap();
    assert_eq!(terminal(&application, &job.id).await.state, JobState::Failed);
    assert_eq!(start(None).unwrap().id, job.id);
    assert_eq!(start(Some(30)).unwrap_err(), "workflow_request_key_conflict");
}

#[tokio::test]
async fn exported_cpu_budget_stops_spinning_workflow() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application.start_run("exported-budget".into(), "export const limits = { cpuMs: 30 }; export default async function main() { while (true) {} }".into(), Value::Null).unwrap();
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Failed);
    assert!(done.error.unwrap().starts_with("cpu_budget_exceeded:"));
}

#[tokio::test]
async fn exported_cpu_budget_survives_prior_global_this_assignment() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    // The global assignment must not hide a later exported limits declaration.
    // A finite CPU loop keeps the negative case bounded even without a budget.
    let source = r#"globalThis.Math = Math;
        export const limits = { cpuMs: 30 };
        export default async function main() {
            let sum = 0;
            for (let i = 0; i < 30000000; i++) sum += i;
            return sum;
        }"#;
    let job = application.start_run("exported-budget-global-this".into(), source.into(), Value::Null).unwrap();
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Failed, "{done:?}");
    assert!(done.error.unwrap().starts_with("cpu_budget_exceeded:"));
}

#[tokio::test]
async fn exported_cpu_budget_interrupts_top_level_loop() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application.start_run("exported-top-level-budget".into(), "export const limits = { cpuMs: 30 }; while (true) {} export default async function main() { return 1; }".into(), Value::Null).unwrap();
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Failed);
    assert!(done.error.unwrap().starts_with("cpu_budget_exceeded:"));
}

#[tokio::test]
async fn cpu_budget_does_not_count_time_spent_waiting() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .start_run_with_limit(
            "waiting-budget".into(),
            "export default async function main() { await sleep(300); return 42; }".into(),
            Value::Null,
            Some(100),
            None,
        )
        .unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        application.tick();
        let current = application.jobs.get(&job.id).unwrap().unwrap();
        if current.state.terminal() {
            assert_eq!(current.state, JobState::Completed, "{current:?}");
            break;
        }
        assert!(Instant::now() < deadline);
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
}

#[tokio::test]
async fn cancellation_stops_open_child_and_records_outcome() {
    let directory = tempfile::tempdir().unwrap();
    let stops = Arc::new(AtomicUsize::new(0));
    let port: Arc<dyn ApplicationPort> = Arc::new(CountingDeliver(stops.clone(), None));
    let application = hosted(directory.path(), port.clone());
    application.attach_reads(port);
    let job = application
        .jobs
        .start("workflow", "cancel-child", None)
        .unwrap();
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.result = Some(
                json!({"pending":[{"key":"0:agent.ask", "kind":"agent.ask", "args":{}}],
            "dispatch":{"0:agent.ask":{"session_ref":"session:child"}}, "journal":{}}),
            );
        })
        .unwrap();
    application.jobs.cancel(&job.id).unwrap();
    application.tick();
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Cancelled);
    assert_eq!(stops.load(Ordering::SeqCst), 1);
    assert_eq!(done.metadata.unwrap()["events"][0]["kind"], "cancel");
}

#[tokio::test]
async fn cancellation_retries_started_stop_after_owner_restart() {
    struct Stops(Arc<Mutex<Vec<String>>>);
    impl ApplicationPort for Stops {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                if let catalog::Request::Stop(catalog::Stop::Stop { request_key, .. }) = request
                {
                    self.0.lock().unwrap().push(request_key);
                }
                Some(CallToolResult::structured(json!({"outcome":"confirmed"})))
            })
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(Mutex::new(Vec::new()));
    let port: Arc<dyn ApplicationPort> = Arc::new(Stops(keys.clone()));
    let application = hosted(directory.path(), port.clone());
    let job = application
        .jobs
        .start("workflow", "restart-cancel", None)
        .unwrap();
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Cancelling;
        job.result = Some(json!({"pending":[{"key":"0:agent.ask", "kind":"agent.ask", "args":{}}], "dispatch":{"0:agent.ask":{"session_ref":"session:child"}}, "journal":{}}));
        job.metadata = Some(json!({"events":[{"kind":"cancel", "key":"0:agent.ask", "session_ref":"session:child", "outcome":"started"}]}));
    }).unwrap();
    drop(application);
    let application = hosted(directory.path(), port.clone());
    application.attach_reads(port);
    assert_eq!(
        application.jobs.get(&job.id).unwrap().unwrap().state,
        JobState::Cancelling
    );
    application.tick();
    assert_eq!(
        terminal(&application, &job.id).await.state,
        JobState::Cancelled
    );
    assert_eq!(
        *keys.lock().unwrap(),
        vec![format!("wf-cancel:{}:0:agent.ask", job.id)]
    );
}

#[tokio::test]
async fn cancellation_retries_unavailable_stop_with_the_same_request_key() {
    struct Stops {
        attempts: AtomicUsize,
        keys: Arc<Mutex<Vec<String>>>,
    }
    impl ApplicationPort for Stops {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                let catalog::Request::Stop(catalog::Stop::Stop { request_key, .. }) = request
                else {
                    return None;
                };
                self.keys.lock().unwrap().push(request_key);
                (self.attempts.fetch_add(1, Ordering::SeqCst) > 0)
                    .then(|| CallToolResult::structured(json!({"outcome":"confirmed"})))
            })
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let keys = Arc::new(Mutex::new(Vec::new()));
    let port: Arc<dyn ApplicationPort> = Arc::new(Stops {
        attempts: AtomicUsize::new(0),
        keys: keys.clone(),
    });
    let application = hosted(directory.path(), port.clone());
    application.attach_reads(port);
    let job = application
        .jobs
        .start("workflow", "retry-stop", None)
        .unwrap();
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Cancelling;
        job.result = Some(json!({"pending":[{"key":"0:agent.ask"}], "dispatch":{"0:agent.ask":{"session_ref":"session:child"}}, "journal":{}}));
    }).unwrap();

    application.tick();
    wait_for_cancel_attempt(&application, &job.id).await;
    assert_eq!(
        application.jobs.get(&job.id).unwrap().unwrap().state,
        JobState::Cancelling
    );
    application.tick();
    assert_eq!(
        terminal(&application, &job.id).await.state,
        JobState::Cancelled
    );
    assert_eq!(
        *keys.lock().unwrap(),
        vec![
            format!("wf-cancel:{}:0:agent.ask", job.id),
            format!("wf-cancel:{}:0:agent.ask", job.id),
        ]
    );
}

#[tokio::test]
async fn cancellation_accepts_the_real_local_stop_acknowledgement() {
    struct LocalStop;
    impl ApplicationPort for LocalStop {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                assert!(matches!(request, catalog::Request::Stop(_)));
                Some(CallToolResult::structured(
                    json!({"hold":"active","native_interrupt":"acknowledged"}),
                ))
            })
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let port: Arc<dyn ApplicationPort> = Arc::new(LocalStop);
    let application = hosted(directory.path(), port.clone());
    application.attach_reads(port);
    let job = application
        .jobs
        .start("workflow", "local-stop", None)
        .unwrap();
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Cancelling;
        job.result = Some(json!({"pending":[{"key":"0:agent.ask"}], "dispatch":{"0:agent.ask":{"session_ref":"session:child"}}, "journal":{}}));
    }).unwrap();

    application.tick();
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Cancelled);
    assert_eq!(done.metadata.unwrap()["events"][0]["outcome"], "confirmed");
}
