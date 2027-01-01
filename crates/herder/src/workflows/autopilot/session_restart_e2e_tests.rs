use super::*;

/// 31.12.2026, pro100 / opencode-noticeplace-local: the executor had DONE and a green PR,
/// but the restart turned a successful run into "progress timed out".
#[test]
fn session_e2e_owner_exit_resumes_same_run_and_reports_done() {
    let directory = tempfile::tempdir().unwrap();
    let herder = Arc::new(Herder::default());
    let callbacks = Arc::new(Callbacks::default());
    let app = application(directory.path(), &herder, &callbacks);
    tick(&app, &herder, T0);
    herder.put(WORK, "user", COMMAND, T0 + 1_000, false, "idle");
    herder.put(
        WORK,
        "assistant",
        "DONE: PR #2037",
        T0 + 2_000,
        true,
        "idle",
    );
    let load = |app: &WorkflowApplication| {
        edge::load_chat(&app.workflows, tick_edge::WORKFLOW, "oc", WORK, None)
            .unwrap()
            .0
    };
    let mut summary = VecDeque::from([GOAL.to_owned()]);
    let mut verdict = VecDeque::from([DONE.to_owned()]);
    let mut prompts = Vec::new();
    let mut now = T0 + 3_000;
    for _ in 0..10 {
        tick(&app, &herder, now);
        answer_asks(&app, &mut summary, &mut verdict, &mut prompts);
        now += 1_000;
        if verdict.is_empty() {
            break;
        }
    }
    assert_eq!(ask_count(&app), 2);
    assert!(verdict.is_empty(), "the leader already answered");
    let before = load(&app);
    let id = before.active.as_ref().unwrap().run_id.as_deref().unwrap();
    // Drive the already admitted handle to its first durable sleep before
    // dropping the owner. The session fixture does not run the scheduler.
    let claimed = app
        .jobs
        .update(id, |job| job.state = JobState::Running)
        .unwrap()
        .unwrap();
    let source = claimed.metadata.unwrap()["source"]
        .as_str()
        .unwrap()
        .to_owned();
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
        .block_on(app.advance(id.to_owned(), source, Default::default()));
    let sleeping = app
        .jobs
        .update(id, |job| {
            assert_eq!(job.state, JobState::Waiting);
            let result = job.result.as_mut().unwrap();
            assert_eq!(result["pending"][0]["kind"], "sleep");
            let key = result["pending"][0]["key"].as_str().unwrap().to_owned();
            // The test controls the discovery clock. Keep the handle's
            // unrelated timer pending regardless of the scheduler's wall clock.
            result["due_at"] = json!(u64::MAX);
            result["timer_deadlines"][&key] = json!(u64::MAX);
        })
        .unwrap()
        .unwrap();
    drop(app);
    let app = application(directory.path(), &herder, &callbacks);
    let interrupted = app.jobs.get(id).unwrap().unwrap();
    assert_eq!(interrupted.state, JobState::Interrupted);
    assert_eq!(
        interrupted.error.as_deref(),
        Some("owner exited before job completion")
    );
    // Use the time of the real registry's interruption as the resumed sweep's
    // wall clock; the fixture's earlier turns already exceed the timeout.
    now = (T0 + 60 * 60_000).max(interrupted.updated_at_ms + 1_000);
    assert_eq!(
        tick_edge::clear_stale_active(&app, "oc", now).unwrap(),
        Vec::<String>::new()
    );
    assert_eq!(
        load(&app),
        before,
        "the interruption must preserve the active chat"
    );

    // Recover via the ordinary scheduler. With no timer due, reopening a
    // durable wait is synchronous and must not replace its saved continuation.
    tick_edge::register(&app.workflows, false).unwrap();
    app.tick();
    let resumed = app.jobs.get(id).unwrap().unwrap();
    assert_eq!(resumed.state, JobState::Waiting);
    assert_eq!(resumed.result, sleeping.result);
    assert!(resumed.error.is_none());
    // A missed read on the first resumed sweep is not executor standstill.
    herder.fail_messages.store(true, Ordering::SeqCst);
    tick(&app, &herder, now);
    let after = load(&app);
    assert_eq!(after.active, before.active);
    assert_eq!(after.runtime.pending, before.runtime.pending);
    assert!(after.last_stop.is_none());
    tick(&app, &herder, now + 60_000);

    assert_eq!(
        ask_count(&app),
        2,
        "the delivered questions were not asked again"
    );
    assert!(herder.deliver_calls.lock().unwrap().is_empty());
    assert!(load(&app).active.is_none(), "the original run ended");
    let sent = callbacks.attempts.lock().unwrap();
    assert_eq!(sent.len(), 1, "{sent:?}");
    assert_eq!(sent[0].0, CALLBACK);
    assert_eq!(
        sent[0].2,
        format!("{}:finish", before.active.unwrap().start.manual_key)
    );
    assert!(
        sent[0].1.contains("готова") && sent[0].1.contains("DONE: PR #2037"),
        "{sent:?}"
    );
}
