use super::*;

#[tokio::test]
async fn stale_poll_cannot_resume_cancelled_or_resolved_workflow() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let dispatch = json!({"native_session_id":"child", "session_ref":"session:child"});
    let mut answer = Journal::new();
    answer.insert(
        "0:agent.ask".into(),
        JournalValue::Ok {
            ok: true,
            value: json!("late"),
            rev: 0,
            issued_rev: 0,
        },
    );
    for resolved in [false, true] {
        let job = application
            .jobs
            .start("workflow", format!("stale-{resolved}"), None)
            .unwrap();
        application.jobs.update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.result = Some(json!({"journal": if resolved {json!({"0:agent.ask":{"ok":true,"value":"first"}})} else {json!({})},
                "pending":[{"key":"0:agent.ask", "kind":"agent.ask", "args":{}}],
                "dispatch":{"0:agent.ask":dispatch}}));
        }).unwrap();
        if !resolved {
            application.jobs.cancel(&job.id).unwrap();
        }
        application.spawn_advance_from_poll(
            job.id.clone(),
            "async function main() {}".into(),
            answer.clone(),
            "0:agent.ask".into(),
            dispatch.clone(),
            Some("late".into()),
        );
        let after = application.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(
            after.state,
            if resolved {
                JobState::Waiting
            } else {
                JobState::Cancelling
            }
        );
    }
}

#[tokio::test]
async fn stale_reader_result_is_discarded_after_child_changes() {
    let directory = tempfile::tempdir().unwrap();
    let started = Arc::new(AtomicBool::new(false));
    let release = Arc::new(AtomicBool::new(false));
    let port: Arc<dyn ApplicationPort> =
        Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None));
    let application = WorkflowApplication::open(&directory.path().join("owner.db"))
        .unwrap()
        .with_host(WorkflowHost {
            identity: principal(),
            create: port.clone(),
            create_resolver: None,
            deliver: port,
            mcp: RelayLink::off(RelayOffReason::NoPin),
            callback: None,
            reader: Arc::new(HeldCompletion(started.clone(), release.clone())),
            instance_ref: "test".into(),
            cwd: directory.path().to_string_lossy().into_owned(),
            reads: OnceLock::new(),
        });
    let job = application
        .jobs
        .start("workflow", "stale-reader", None)
        .unwrap();
    let call = PendingCall {
        key: "0:agent.ask".into(),
        kind: "agent.ask".into(),
        args: json!({}),
        issued_rev: 0,
    };
    let dispatch = json!({"native_session_id":"old", "session_ref":"child", "dispatched":true});
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.result = Some(
                json!({"pending":[call], "dispatch":{"0:agent.ask":dispatch}, "journal":{}}),
            );
        })
        .unwrap();
    assert!(poll_matches(
        &application.jobs.get(&job.id).unwrap().unwrap(),
        &call.key,
        &dispatch
    ));
    application.poll_local(
        &job.id,
        "async function main() {}",
        &Journal::new(),
        &call,
        &dispatch,
        "old",
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        while !started.load(Ordering::SeqCst) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    application
        .jobs
        .update(&job.id, |job| {
            job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["native_session_id"] =
                json!("new")
        })
        .unwrap();
    release.store(true, Ordering::SeqCst);
    tokio::time::timeout(Duration::from_secs(2), async {
        while application
            .inflight
            .lock()
            .unwrap()
            .contains_key(&format!("poll:{}:0:agent.ask", job.id))
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let after = application.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(after.state, JobState::Waiting);
    assert!(!poll_matches(&after, &call.key, &dispatch));
    assert_eq!(after.result.unwrap()["journal"], json!({}));
}

#[tokio::test]
async fn spinner_status_and_cancel_remain_responsive() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application.jobs.start("workflow", "spinner", None).unwrap();
    application.spawn_advance(
        job.id.clone(),
        "async function main() { while (true) {} }".into(),
        Journal::new(),
    );
    tokio::time::sleep(Duration::from_millis(50)).await;
    let status = application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Status {
                instance_ref: None,
                run_id: job.id.clone(),
            }),
        )
        .await
        .unwrap();
    assert_ne!(status.is_error, Some(true));
    application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Cancel {
                instance_ref: None,
                run_id: job.id.clone(),
            }),
        )
        .await
        .unwrap();
    application.tick();
    assert_eq!(
        terminal(&application, &job.id).await.state,
        JobState::Cancelled
    );
}

#[tokio::test]
async fn completion_poll_does_not_block_tick() {
    let directory = tempfile::tempdir().unwrap();
    let port: Arc<dyn ApplicationPort> =
        Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None));
    let application = WorkflowApplication::open(&directory.path().join("owner.db"))
        .unwrap()
        .with_host(WorkflowHost {
            identity: principal(),
            create: port.clone(),
            create_resolver: None,
            deliver: port,
            mcp: RelayLink::off(RelayOffReason::NoPin),
            callback: None,
            reader: Arc::new(SlowCompletion),
            instance_ref: "test".into(),
            cwd: directory.path().to_string_lossy().into_owned(),
            reads: OnceLock::new(),
        });
    let job = application.jobs.start("workflow", "poll", None).unwrap();
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.result = Some(json!({"source":"async function main() {}", "journal":{},
            "pending":[{"key":"0:agent.ask", "kind":"agent.ask", "args":{}}],
            "dispatch":{"0:agent.ask":{"dispatched":true,"native_session_id":"child"}}}));
        })
        .unwrap();
    let start = std::time::Instant::now();
    application.tick();
    assert!(
        start.elapsed() < Duration::from_millis(250),
        "poll blocked tick: {:?}",
        start.elapsed()
    );
}

#[tokio::test]
async fn waiting_workflow_without_snapshot_fails() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .jobs
        .start("workflow", "missing-snapshot", None)
        .unwrap();
    application
        .jobs
        .update(&job.id, |job| job.state = JobState::Waiting)
        .unwrap();
    application.tick();
    let job = application.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(job.state, JobState::Failed);
    assert_eq!(job.error.as_deref(), Some("workflow_snapshot_missing"));
}

#[tokio::test]
async fn cancel_reaches_a_terminal_state() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .jobs
        .start("workflow", "cancel-test", None)
        .unwrap();
    application
        .advance(
            job.id.clone(),
            "async function main() { await sleep(60000); return \"slept\"; }".into(),
            Journal::new(),
        )
        .await;
    assert_eq!(
        application.jobs.get(&job.id).unwrap().unwrap().state,
        JobState::Waiting
    );
    let cancelled = application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Cancel {
                instance_ref: None,
                run_id: job.id.clone(),
            }),
        )
        .await
        .unwrap();
    assert_ne!(cancelled.is_error, Some(true));
    application.tick();
    assert_eq!(
        application.jobs.get(&job.id).unwrap().unwrap().state,
        JobState::Cancelled
    );
}

#[tokio::test]
async fn long_args_still_produce_a_run() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let args = json!({"repos": (0..6)
        .map(|index| json!({"path": format!("/home/roomhacker/agents-projects/repo-{index:02}"), "main": "origin/main"}))
        .collect::<Vec<_>>()});
    assert!(args.to_string().len() > 240);
    let job = application
        .start_run(
            "long-args".into(),
            "export default async function main(args: { repos: unknown[] }) {\n  const t = await now();\n  return { count: args.repos.length, t };\n}".into(),
            args,
        )
        .unwrap();
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.result.unwrap()["count"], json!(6));
}

#[tokio::test]
async fn same_args_run_twice_execute_effects_once() {
    let directory = tempfile::tempdir().unwrap();
    let deliveries = Arc::new(AtomicUsize::new(0));
    let application = hosted(
        directory.path(),
        Arc::new(CountingDeliver(deliveries.clone(), None)),
    );
    let source = "async function main() {\n  await deliver({ session_ref: \"session:x\", message: \"hello\" });\n  await sleep(60000);\n  return \"done\";\n}";
    let first = application
        .start_run("once".into(), source.into(), json!({"key": "same"}))
        .unwrap();
    for _ in 0..1000 {
        if deliveries.load(Ordering::SeqCst) == 1
            && application.jobs.get(&first.id).unwrap().unwrap().state == JobState::Waiting
        {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    assert_eq!(deliveries.load(Ordering::SeqCst), 1);
    let second = application
        .start_run("once".into(), source.into(), json!({"key": "same"}))
        .unwrap();
    assert_eq!(second.id, first.id);
    tokio::time::sleep(std::time::Duration::from_millis(300)).await;
    assert_eq!(
        deliveries.load(Ordering::SeqCst),
        1,
        "a retry replayed the delivery"
    );
}

#[tokio::test]
async fn tick_does_not_run_a_second_advance_while_one_is_in_flight() {
    let directory = tempfile::tempdir().unwrap();
    let deliveries = Arc::new(AtomicUsize::new(0));
    let application = hosted(
        directory.path(),
        Arc::new(CountingDeliver(
            deliveries.clone(),
            Some(std::time::Duration::from_millis(1500)),
        )),
    );
    let job = application
        .jobs
        .start("workflow", "tick-twice", None)
        .unwrap();
    application
        .advance(
            job.id.clone(),
            "async function main() {\n  await sleep(0);\n  await deliver({ session_ref: \"session:x\", message: \"hello\" });\n  return \"done\";\n}".into(),
            Journal::new(),
        )
        .await;
    assert_eq!(
        application.jobs.get(&job.id).unwrap().unwrap().state,
        JobState::Waiting
    );
    application.tick();
    // The first advance is still blocked inside the slow delivery.
    application.tick();
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(
        deliveries.load(Ordering::SeqCst),
        1,
        "a second advance delivered again"
    );
}

#[tokio::test]
async fn save_reports_compiler_diagnostics_and_accepts_eager_args() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let save = |name: &str, source: &str| {
        let name = name.to_owned();
        let source = source.to_owned();
        let application = application.clone_for_task();
        async move {
            application
                .call(
                    &principal(),
                    catalog::Request::Workflow(catalog::Workflow::Save {
                        instance_ref: None,
                        name,
                        source: Some(source),
                        triggers: None,
                        expected_revision: None,
                        keep_days: None,
                    }),
                )
                .await
                .unwrap()
        }
    };
    // clone_for_task keeps the same stores, so the repository sees both saves.
    let broken = save(
        "broken",
        "export default async function main() {\n  return missingVariable;\n}",
    )
    .await;
    assert_eq!(broken.is_error, Some(true));
    let error = broken.structured_content.unwrap();
    assert_eq!(error["code"], json!("workflow_compile_failed"));
    let message = error["message"].as_str().unwrap();
    assert!(
        message.contains("missingVariable") && message.contains("workflow.ts.typecheck.ts"),
        "{error}"
    );
    assert!(
        !message.contains('\u{1b}'),
        "diagnostics must be plain text: {error}"
    );
    let eager = save(
        "eager-args",
        "export default async function main(args: { repos: unknown[] }) {\n  return { count: args.repos.length };\n}",
    )
    .await;
    assert_ne!(eager.is_error, Some(true), "{eager:?}");
    assert!(application.workflows.get("eager-args").unwrap().is_some());
}

#[test]
fn builtin_api_documents_parallel_ask_factories() {
    let reference = builtin_workflows()
        .into_iter()
        .find(|workflow| workflow.name == "example.api")
        .unwrap()
        .source;
    assert!(reference.contains("Promise.all(tasks.map(task => task()))"));
}
