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
    hosted_on(directory, deliver, "test-instance")
}

pub(super) fn hosted_on(
    directory: &Path,
    deliver: Arc<dyn ApplicationPort>,
    instance: &str,
) -> Arc<WorkflowApplication> {
    Arc::new(
        WorkflowApplication::open(&directory.join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: deliver.clone(),
                create_resolver: None,
                deliver,
                mcp: RelayLink::off(RelayOffReason::NoPin),
                callback: None,
                reader: Arc::new(NoCompletion),
                instance_ref: instance.into(),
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
    question_host_reading(directory, fixture.clone(), fixture)
}

pub(super) fn question_host_reading(
    directory: &Path,
    fixture: Arc<QuestionFixture>,
    reader: Arc<dyn WorkflowCompletionReader>,
) -> Arc<WorkflowApplication> {
    Arc::new(
        WorkflowApplication::open(&directory.join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: fixture.clone(),
                create_resolver: None,
                deliver: fixture,
                mcp: RelayLink::off(RelayOffReason::NoPin),
                callback: None,
                reader,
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

#[cfg(target_os = "linux")]
pub(super) async fn cancel_native_with_ai_inflight(change_policy: bool) {
    use crate::application::process_bindings::ProcessRuntimeConfig;
    use crate::process::ExecutionStore;
    use native_policy::{NativeExecConfig, NativeExecPolicy};

    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let runtime: ProcessRuntimeConfig = serde_json::from_value(json!({
        "version":1,"node_ref":"test-node","worker":std::env::current_exe().unwrap(),
        "execution_root":directory.path().join("processes"),"administrators":["owner"],
        "resources":{"storage_id":"test","authority_node":"test-node","root":directory.path().join("resources"),"schema":"v1","route":{"type":"local"}}
    })).unwrap();
    let config: NativeExecConfig = serde_json::from_value(json!({
        "enabled":true,"uid":unsafe{libc::geteuid()},"gid":unsafe{libc::getegid()},
        "allowed_cwds":[workspace],"default_cwd":workspace,
        "isolation":{"kind":"trusted_user"}
    }))
    .unwrap();
    let policy = NativeExecPolicy::new(
        config.clone(),
        "owner",
        "test-node",
        "test-instance",
        "test-generation",
        &runtime,
        vec![directory.path().join("owner.db")],
    )
    .unwrap();
    let executor = Arc::new(NativeExec::new(
        ExecutionStore::open(&runtime.execution_root, &runtime.node_ref).unwrap(),
        runtime.worker.clone(),
        policy,
        principal(),
        "test-instance".into(),
    ));
    let stops = Arc::new(AtomicUsize::new(0));
    let port: Arc<dyn ApplicationPort> = Arc::new(CountingDeliver(stops.clone(), None));
    let Ok(application) = Arc::try_unwrap(hosted(directory.path(), port.clone())) else {
        panic!("fixture has a unique application");
    };
    let mut application = Arc::new(application.with_native_exec(executor.clone()));
    application.attach_reads(port);
    let job = application
        .jobs
        .start("workflow", "native-ai-cancel", None)
        .unwrap();
    let prepared = executor
        .prepare("owner", &job.id, "0:exec", &json!({"argv":["/bin/true"]}))
        .unwrap();
    application.jobs.update(&job.id,|job| {
        job.state = JobState::Waiting;
        job.metadata = Some(json!({"owner_principal":"owner","owner_instance_id":"test-instance",
            "native_exec_policy":executor.policy_generation(),"native_exec_protocol":1}));
        job.result = Some(json!({"journal":{},"pending":[
            {"key":"0:exec","kind":"exec","args":{"optionsHash":prepared.options_hash}},
            {"key":"1:agent.ask","kind":"agent.ask","args":{}}
        ],"dispatch":{"0:exec":{"nativeExec":prepared},"1:agent.ask":{"session_ref":"session:child"}}}));
    }).unwrap();
    let inflight = format!("{}:1:agent.ask", job.id);
    application
        .inflight
        .lock()
        .unwrap()
        .insert(inflight.clone(), job.id.clone());
    application.jobs.cancel(&job.id).unwrap();
    if change_policy {
        let policy = NativeExecPolicy::new(config, "owner", "test-node", "test-instance", "rotated-generation", &runtime,
            vec![directory.path().join("owner.db")]).unwrap().with_authority_check(Arc::new(|| false));
        let replacement = Arc::new(NativeExec::new(ExecutionStore::from_existing_root(&runtime.execution_root).unwrap(),
            runtime.worker.clone(), policy, principal(), "test-instance".into()));
        let Ok(existing) = Arc::try_unwrap(application) else { panic!("fixture owns its engine"); };
        application = Arc::new(existing.with_native_exec(replacement));
    }
    application.cancel(&job.id);
    let process = ExecutionStore::from_existing_root(&runtime.execution_root)
        .unwrap()
        .status(&prepared.execution_id)
        .unwrap();
    assert!(
        process
            .record
            .receipt
            .as_ref()
            .is_some_and(|receipt| receipt.tree_complete && !receipt.process_may_be_running),
        "AI dispatch must not delay retirement of an owned native execution"
    );
    assert_eq!(
        application.jobs.get(&job.id).unwrap().unwrap().state,
        JobState::Cancelling
    );
    assert_eq!(stops.load(Ordering::SeqCst), 0);
    application.inflight.lock().unwrap().remove(&inflight);
    application.cancel(&job.id);
    assert_eq!(
        terminal(&application, &job.id).await.state,
        JobState::Cancelled
    );
    assert_eq!(stops.load(Ordering::SeqCst), 1);
}

/// main holds A, B; `merged` stayed behind; `squashed` carries one commit whose patch was
/// cherry-picked onto main; `ahead` holds two fresh commits in a worktree; `remote-work`
/// exists only as a remote-tracking branch.
pub(super) fn fixture_repository(repo: &Path) {
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=fixture@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .current_dir(repo)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    };
    let commit = |message: &str| {
        std::fs::write(repo.join(format!("{message}.txt")), message).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", message]);
    };
    std::fs::create_dir_all(repo).unwrap();
    git(&["init", "-q", "-b", "main"]);
    commit("a");
    commit("b");
    git(&["branch", "merged"]);
    git(&["switch", "-q", "-c", "squashed"]);
    commit("c");
    // main moves on first, so the cherry-pick becomes a separate commit with the same patch.
    git(&["switch", "-q", "main"]);
    commit("base-after");
    git(&["cherry-pick", "squashed"]);
    git(&["branch", "ahead"]);
    git(&["worktree", "add", "-q", "../ahead", "ahead"]);
    for name in ["d", "e"] {
        std::fs::write(repo.join(format!("../ahead/{name}.txt")), name).unwrap();
        git(&["-C", "../ahead", "add", "-A"]);
        git(&["-C", "../ahead", "commit", "-q", "-m", name]);
    }
    git(&["switch", "-q", "-c", "remote-work"]);
    commit("f");
    git(&["switch", "-q", "main"]);
    git(&[
        "update-ref",
        "refs/remotes/origin/remote-work",
        "remote-work",
    ]);
    git(&["branch", "-q", "-D", "remote-work"]);
}

pub(super) fn retry_host(
    directory: &Path,
    child: &Arc<RetryingChild>,
    reader: Arc<dyn WorkflowCompletionReader>,
) -> WorkflowApplication {
    WorkflowApplication::open(&directory.join("owner.db"))
        .unwrap()
        .with_host(WorkflowHost {
            identity: principal(),
            create: child.clone(),
            create_resolver: None,
            deliver: child.clone(),
            mcp: RelayLink::off(RelayOffReason::NoPin),
            callback: None,
            reader,
            instance_ref: "test-instance".into(),
            cwd: directory.to_string_lossy().into_owned(),
            reads: OnceLock::new(),
        })
}

pub(super) fn first_dispatch(application: &WorkflowApplication, id: &str) -> Value {
    application
        .jobs
        .get(id)
        .unwrap()
        .unwrap()
        .result
        .unwrap_or_default()["dispatch"]["0:agent.ask"]
        .clone()
}

pub(super) async fn wait_for_dispatch(application: &WorkflowApplication, id: &str, field: &str) {
    for _ in 0..100 {
        if first_dispatch(application, id)[field] == true {
            return;
        }
        application.tick();
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "dispatch did not set {field}: {:?}",
        first_dispatch(application, id)
    );
}

pub(super) async fn workflow_retry_case(error: &'static str, route: &str) -> (JobRecord, Vec<Value>) {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(RetryingChild::default());
    let application = retry_host(
        directory.path(),
        &child,
        Arc::new(RetryObservation {
            events: child.clone(),
            error,
            terminal: true,
        }),
    );
    let source = format!(
        "async function main() {{ return await ask('original prompt', {{ route: {route} }}); }}"
    );
    let run = application
        .start_run("workflow-retry".into(), source, Value::Null)
        .unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;
    let events = child.0.lock().unwrap().clone();
    (done, events)
}
