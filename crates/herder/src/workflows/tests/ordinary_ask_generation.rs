use super::*;

#[tokio::test]
async fn ordinary_ask_rerun_generation_survives_first_suspended_snapshot() {
    // No host or provider. The current-thread test does not poll the task
    // scheduled by resume; it records an inert suspended descriptor directly.
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application.jobs.start("workflow", "ordinary-generation-fixture", None).unwrap();
    let key = "0:agent.ask";
    let source = "async function main() { return 7; }";
    let journal = Journal::from([(key.into(), JournalValue::Err {
        ok: false, error: "fixture answer lost".into(), rev: 1, issued_rev: 0,
    })]);
    let dispatch = json!({(key):{"stage":"answered"}});
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Failed;
        job.metadata = Some(json!({"source":source,"journal":journal,"dispatch":dispatch,
            "generations":{(key):3}}));
        job.result = Some(json!({"source":source,"journal":journal,"dispatch":dispatch,
            "generations":{(key):3},"pending":[]}));
    }).unwrap();

    let accepted = application.resume_run(&job.id, catalog::WorkflowResumeSource::Same, &[]).await.unwrap();
    let initial = accepted.result.as_ref().unwrap();
    assert_eq!(initial["generations"][key], 4);
    let kept: Journal = serde_json::from_value(initial["journal"].clone()).unwrap();
    assert!(kept.is_empty());
    let pending = [PendingCall {
        key: key.into(), kind: "agent.ask".into(), args: json!({"prompt":"fixture"}), issued_rev: 0,
    }];
    let (result, metadata) = application.snapshot(
        &job.id, source, &kept, &[], &Value::Null, Some((&pending, None)), None,
    );
    assert!(application.record(&job.id, JobState::Waiting, None, Some(result), metadata));
    let stored = application.jobs.get(&job.id).unwrap().unwrap();
    // Ordinary app_dispatch reads this exact persisted field; a missing
    // generation would fall back to zero rather than the admitted rerun.
    assert_eq!(stored.result.as_ref().unwrap()["generations"][key], 4);
    // The next resume counts on from the metadata, the only place a finished run keeps it.
    assert_eq!(stored.metadata.as_ref().unwrap()["generations"][key], 4);
}
