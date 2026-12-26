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
