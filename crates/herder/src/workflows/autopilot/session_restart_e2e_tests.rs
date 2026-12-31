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
    // The test port doesn't run the workflow scheduler. Model the chat job
    // left sleeping by the previous owner, then reopen the real job registry.
    app.jobs
        .update(id, |job| job.state = JobState::Waiting)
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

    // Exercise the ordinary scheduler, not a second admission. Disable the
    // cron inside this private app: the test drives the session sweep itself.
    tick_edge::register(&app.workflows, false).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(async {
        tokio::time::timeout(std::time::Duration::from_secs(30), async {
            loop {
                app.tick();
                let job = app.jobs.get(id).unwrap().unwrap();
                if job.state == JobState::Waiting
                    && job
                        .result
                        .as_ref()
                        .is_some_and(|result| result["pending"][0]["kind"] == "sleep")
                {
                    assert!(
                        job.error.is_none(),
                        "owner interruption is no longer an active error"
                    );
                    break;
                }
                assert!(!job.state.terminal(), "{:?}", job.error);
                tokio::time::sleep(std::time::Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("same workflow job resumes sleeping");
    });
    now = now.max(crate::workflows::util::unix_ms() + 1_000);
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
