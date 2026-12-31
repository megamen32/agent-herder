use super::*;

/// Server-100, 28.12: a working child moved about once a second, and each move rewrote the 12 MB job file.
#[tokio::test]
async fn a_working_child_does_not_rewrite_the_job_file_on_every_move() {
    let directory = tempfile::tempdir().unwrap();
    let application = hosted(directory.path(), Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))));
    let key = "0:agent.ask";
    let job = application.jobs.start("workflow", "activity-writes", None).unwrap();
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.result = Some(json!({"source": "", "journal": {},
                "pending": [{"key": key, "kind": "agent.ask", "args": {}, "issued_rev": 0}],
                "dispatch": {key: {"dispatched": true, "dispatched_at": 1, "session_ref": "child", "turn_id": "turn-1"}}}));
        })
        .unwrap();
    let saved = || application.jobs.get(&job.id).unwrap().unwrap();
    let look = |activity: String, terminal_turn: bool| {
        let dispatch = saved().result.unwrap()["dispatch"][key].clone();
        let observed = AskObservation { activity: Some(activity), terminal_turn, ..AskObservation::default() };
        application.record_ask_activity(&job.id, key, &dispatch, &observed)
    };
    look("move-0".into(), false);
    let first = saved();
    for step in 1..20 {
        let seen = look(format!("move-{step}"), false);
        assert_eq!(seen["activity"], format!("move-{step}"), "the poll itself works with the fresh activity");
        assert!(seen["last_activity_at"].as_u64() >= first.result.as_ref().unwrap()["dispatch"][key]["last_activity_at"].as_u64());
    }
    assert_eq!(saved().result, first.result, "plain movement is not written");

    look("move-20".into(), true);
    let ended = saved().result.unwrap()["dispatch"][key].clone();
    assert_eq!((&ended["activity"], &ended["terminal_turn"]), (&json!("move-20"), &json!(true)), "an ended turn is written at once");

    application
        .jobs
        .update(&job.id, |job| job.result.as_mut().unwrap()["dispatch"][key]["last_activity_at"] = json!(1))
        .unwrap();
    look("move-21".into(), true);
    assert_eq!(saved().result.unwrap()["dispatch"][key]["activity"], "move-21", "an old mark is renewed");
}

#[tokio::test]
async fn a_successful_read_clears_the_interrupted_read_marker() {
    let directory = tempfile::tempdir().unwrap();
    let application = hosted(directory.path(), Arc::new(FakeChild(Arc::new(AtomicUsize::new(0)))));
    let key = "0:agent.ask";
    let job = application.jobs.start("workflow", "read-recovers", None).unwrap();
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Waiting;
        job.result = Some(json!({"source": "", "journal": {},
            "pending": [{"key": key, "kind": "agent.ask", "args": {}, "issued_rev": 0}],
            "dispatch": {key: {"dispatched": true, "owner_read_interrupted": true, "read_retry_started_at": 10}}}));
    }).unwrap();
    let dispatch = application.jobs.get(&job.id).unwrap().unwrap().result.unwrap()["dispatch"][key].clone();
    let observed = AskObservation { activity: Some("still-running".into()), ..AskObservation::default() };
    application.record_ask_activity(&job.id, key, &dispatch, &observed);
    let recovered = application.jobs.get(&job.id).unwrap().unwrap().result.unwrap()["dispatch"][key].clone();
    assert_ne!(recovered["owner_read_interrupted"], true);
}
