use super::*;

pub(super) fn add(journal: &mut Journal, key: &str, value: Value) {
    journal.insert(
        key.into(),
        JournalValue::Ok {
            ok: true,
            value,
            rev: 0,
            issued_rev: 0,
        },
    );
}

pub(super) fn cron_test_run(occurrence: &CronOccurrence) -> JobRecord {
    JobRecord {
        id: "run".into(),
        kind: "workflow".into(),
        request_key: "key".into(),
        state: JobState::Completed,
        created_at_ms: 1,
        updated_at_ms: 1,
        owner_session_id: None,
        progress: 100,
        status_message: None,
        result: None,
        metadata: Some(json!({
            "args": occurrence.event(),
            "definition_revision": occurrence.definition_revision,
            "cron_automation_revision": occurrence.automation_revision,
        })),
        error: None,
    }
}

pub(super) fn immediate_fixture(app: &WorkflowApplication, key: &str, source: &str) -> (JobRecord, String) {
    let compiled = compile_workflow(source).unwrap();
    let run = app.jobs.admit("workflow", key, None,
        Some(json!({"workflow":"sample","source":compiled})), |_| false).unwrap().0;
    app.jobs.update(&run.id, |job| job.state = JobState::Running).unwrap();
    (run, compiled)
}

pub(super) fn principal() -> ConnectionIdentity {
    ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId("owner".into()),
        }),
        None,
    )
}

pub(super) fn hosted(directory: &Path, deliver: Arc<dyn ApplicationPort>) -> Arc<WorkflowApplication> {
    Arc::new(
        WorkflowApplication::open(&directory.join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: deliver.clone(),
                create_resolver: None,
                deliver,
                mcp: None,
                callback: None,
                reader: Arc::new(NoCompletion),
                instance_ref: "test-instance".into(),
                cwd: directory.to_string_lossy().into_owned(),
                reads: OnceLock::new(),
            }),
    )
}

/// Wait until the run reaches a terminal state and return its record.
pub(super) async fn terminal(application: &WorkflowApplication, id: &str) -> JobRecord {
    for _ in 0..1000 {
        if let Some(job) = application.jobs.get(id).unwrap()
            && job.state.terminal()
        {
            return job;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!(
        "run did not finish: {:?}",
        application.jobs.get(id).unwrap()
    );
}

pub(super) async fn terminal_with_ticks(application: &WorkflowApplication, id: &str) -> JobRecord {
    for _ in 0..1000 {
        application.tick();
        if let Some(job) = application.jobs.get(id).unwrap()
            && job.state.terminal()
        {
            return job;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    let job = application.jobs.get(id).unwrap();
    panic!("run did not finish; leader: {:?}; pending: {:?}; dispatch: {:?}; events: {:?}; inflight tasks: {:?}", job.as_ref().and_then(|j| j.metadata.as_ref()).map(|m| &m["leader"]), job.as_ref().and_then(|j| j.result.as_ref()).map(|r| &r["pending"]), job.as_ref().and_then(|j| j.result.as_ref()).map(|r| &r["dispatch"]), job.as_ref().and_then(|j| j.metadata.as_ref()).map(|m| &m["events"]), application.inflight.lock().unwrap());
}

pub(super) async fn wait_for_cancel_attempt(application: &WorkflowApplication, id: &str) {
    let claim = format!("cancel:{id}");
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if !application.inflight.lock().unwrap().contains_key(&claim) {
                return;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
}

pub(super) fn fixture_key(native_or_session: &str) -> String {
    native_or_session
        .trim_end_matches("-native")
        .trim_end_matches("-session")
        .to_owned()
}

pub(super) fn question_host(directory: &Path, fixture: Arc<QuestionFixture>) -> Arc<WorkflowApplication> {
    Arc::new(
        WorkflowApplication::open(&directory.join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: fixture.clone(),
                create_resolver: None,
                deliver: fixture.clone(),
                mcp: None,
                callback: None,
                reader: fixture,
                instance_ref: "test-instance".into(),
                cwd: directory.to_string_lossy().into_owned(),
                reads: OnceLock::new(),
            }),
    )
}

pub(super) fn deliveries(requests: &[Value]) -> Vec<Value> {
    requests
        .iter()
        .filter(|request| request["kind"] == "deliver")
        .cloned()
        .collect()
}

pub(super) async fn cancellation_after_stop_response(response: Value) -> JobRecord {
    struct StopResponse(Value);
    impl ApplicationPort for StopResponse {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                assert!(matches!(request, catalog::Request::Stop(_)));
                Some(CallToolResult::structured(self.0.clone()))
            })
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let port: Arc<dyn ApplicationPort> = Arc::new(StopResponse(response));
    let application = hosted(directory.path(), port.clone());
    application.attach_reads(port);
    let job = application
        .jobs
        .start("workflow", "stop-response", None)
        .unwrap();
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Cancelling;
        job.result = Some(json!({"pending":[{"key":"0:agent.ask"}], "dispatch":{"0:agent.ask":{"session_ref":"session:child"}}, "journal":{}}));
    }).unwrap();
    application.tick();
    wait_for_cancel_attempt(&application, &job.id).await;
    application.jobs.get(&job.id).unwrap().unwrap()
}
