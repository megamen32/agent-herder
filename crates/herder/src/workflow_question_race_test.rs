#[tokio::test]
async fn claimed_question_survives_sibling_advance() {
    let directory = tempfile::tempdir().unwrap();
    let fixture = QuestionFixture::new(&[], "", "");
    let app = question_host(directory.path(), fixture.clone());
    let job = app.jobs.start("workflow", "sibling", None).unwrap();
    let call = PendingCall {
        key: "1:agent.ask".into(),
        kind: "agent.ask".into(),
        args: json!({"prompt": "inspect B"}),
        issued_rev: 0,
    };
    let dispatch = json!({
        "session_ref": "child-session", "native_session_id": "child-native", "delivery_key": "initial",
        "question": {"id": "q2", "state": "leader", "text": "decide"}
    });
    app.jobs
        .update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.metadata = Some(json!({"leader": {"session_ref": "leader-session"}}));
            job.result = Some(json!({
                "pending": [call, {"key": "sibling"}], "journal": {},
                "dispatch": {&call.key: dispatch, "sibling": {"question": {"state": "leader", "id": "q1"}}}
            }));
            assert!(!questions::next(job, &call.key, &dispatch));
            job.result.as_mut().unwrap()["dispatch"]["sibling"]["question"] = Value::Null;
        })
        .unwrap();
    // Current-thread runtime: claim the sibling before the spawned route can run.
    app.drive_question(&job.id, &call, &dispatch);
    assert!(app.jobs.claim_workflow(&job.id, |_| true).unwrap());
    let key = format!("leaderq:{}:{}", job.id, call.key);
    tokio::time::timeout(Duration::from_secs(2), async {
        while app.inflight.lock().unwrap().contains_key(&key) {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    let mut current = app.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(
        current.result.as_ref().unwrap()["dispatch"][&call.key]["question"]["leader_dispatched"],
        true
    );
    assert_eq!(deliveries(&fixture.requests()).len(), 1);
    current.result.as_mut().unwrap()["dispatch"][&call.key]["delivery_key"] =
        json!("wf-answer:later");
    assert!(!questions::current(&current, &call.key, &dispatch));
    current.state = JobState::Cancelled;
    assert!(!questions::current(
        &current,
        &call.key,
        &current.result.as_ref().unwrap()["dispatch"][&call.key]
    ));
}
