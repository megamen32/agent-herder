use super::*;

/// herder stops by dropping its runtime. From then on tokio cancels every new blocking task,
/// while a workflow that was already advancing still runs to its next step.
#[test]
fn a_run_cut_by_the_stop_of_herder_continues_after_the_start() {
    let directory = tempfile::tempdir().unwrap();
    let child = || Arc::new(FakeChild(Arc::new(AtomicUsize::new(0))));
    let app = hosted(directory.path(), child());
    let (run, source) = immediate_fixture(&app, "cut", "async function main() { return 42; }");

    let stopping = tokio::runtime::Runtime::new().unwrap();
    let handle = stopping.handle().clone();
    stopping.shutdown_background();
    handle.block_on(app.advance_with_cursor(run.id.clone(), source, Journal::new(), None));

    let cut = app.jobs.get(&run.id).unwrap().unwrap();
    assert_eq!((cut.state, cut.error), (JobState::Running, None));
    drop(app);

    let started = tokio::runtime::Runtime::new().unwrap();
    let after = started.block_on(async {
        let app = hosted(directory.path(), child());
        terminal_with_ticks(&app, &run.id).await
    });
    assert_eq!((after.state, after.result, after.error), (JobState::Completed, Some(json!(42)), None));
}

#[tokio::test]
async fn a_followed_pr_read_interrupted_by_restart_is_retried_and_finishes() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(FakeChild(Arc::new(AtomicUsize::new(0))));
    let app = hosted(directory.path(), child.clone());
    let source = "async function main() { async function followChecks() { try { await herder('goal_list', {}); } catch {} } await followChecks(); return 42; }";
    let (run, compiled) = immediate_fixture(&app, "follow-checks-restart", source);
    let StepResult::Suspended(pending) = run_step(&compiled, &Journal::new(), &Value::Null) else {
        panic!("followChecks must suspend on its read")
    };
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].kind, "herder");
    assert_eq!(pending[0].args["tool"], "goal_list");
    let journal = Journal::from([(
        pending[0].key.clone(),
        JournalValue::Err { ok: false, error: UNCONFIRMED_EXTERNAL_EFFECT.into(), rev: 1, issued_rev: 0 },
    )]);
    app.jobs.update(&run.id, |job| {
        job.result = Some(json!({"journal":journal,"pending":pending,"dispatch":{}}));
    }).unwrap();
    drop(app);

    let restarted = hosted(directory.path(), child);
    restarted.advance_with_cursor(run.id.clone(), compiled, journal, None).await;
    let finished = terminal_with_ticks(&restarted, &run.id).await;
    assert_eq!((finished.state, finished.result.as_ref().and_then(|result| result["result"].as_i64()), finished.error),
        (JobState::Completed, Some(42), None));
}
