#[tokio::test]
async fn cancellation_interrupts_a_synchronous_step() {
    let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let flag = Arc::clone(&cancelled);
    let task = tokio::task::spawn_blocking(move || {
        run_step_interruptible(
            "async function main() { while (true) {} }",
            &Journal::new(),
            &Value::Null,
            workflows_core::guest::KeyScheme::CURRENT,
            flag,
            None,
            None,
            None,
        )
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
    let result = tokio::time::timeout(Duration::from_secs(2), task)
        .await
        .expect("step did not stop")
        .unwrap();
    assert!(matches!(result, StepResult::Failed(_)));
}

#[tokio::test]
async fn long_synchronous_workflow_does_not_block_another_run() {
    let directory = tempfile::tempdir().unwrap();
    let mut application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    // Running is recorded before dispatch. Signal from inside the synchronous JS frame.
    let entered = Arc::new(tokio::sync::Notify::new());
    let signal = Arc::clone(&entered);
    let (release, wait) = std::sync::mpsc::channel();
    let wait = Mutex::new(wait);
    application.synchronous_test_gate = Some(Arc::new(move || {
        signal.notify_one();
        wait.lock().unwrap().recv_timeout(Duration::from_secs(10)).is_ok()
    }));
    let slow = application.jobs.start("workflow", "slow", None).unwrap();
    let fast = application.jobs.start("workflow", "fast", None).unwrap();
    application.spawn_advance(
        slow.id.clone(),
        "async function main() { return __testGate(); }".into(),
        Journal::new(),
    );
    tokio::time::timeout(Duration::from_secs(5), entered.notified())
        .await
        .expect("slow script never entered the synchronous gate");
    application.spawn_advance(
        fast.id.clone(),
        "async function main() { return 42; }".into(),
        Journal::new(),
    );
    let done = terminal(&application, &fast.id).await;
    assert_eq!(done.state, JobState::Completed);
    assert_eq!(done.result, Some(json!(42)));
    let slow_record = application.jobs.get(&slow.id).unwrap().unwrap();
    assert_eq!(slow_record.state, JobState::Running, "{slow_record:?}");
    release.send(()).expect("slow script timed out before fast completion");
    let finished = terminal(&application, &slow.id).await;
    assert_eq!(finished.state, JobState::Completed);
    assert_eq!(finished.result, Some(json!(true)));
}
