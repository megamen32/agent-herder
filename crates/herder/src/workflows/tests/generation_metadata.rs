use super::*;

fn synthetic_host_run() -> (tempfile::TempDir, WorkflowApplication, String) {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .jobs
        .start("workflow", "generation-fixture", None)
        .unwrap();
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.metadata = Some(json!({"source":"synthetic", "journal":{}, "dispatch":{},
                                  "generations":{"old":2,"same":3},"events":[]}));
            job.result = Some(
                json!({"source":"synthetic","journal":{},"dispatch":{},"pending":[],
                                "generations":{"same":5,"later":4}}),
            );
        })
        .unwrap();
    (directory, application, job.id)
}

#[test]
fn host_generation_survives_snapshot_and_stale_outcome() {
    let (_directory, app, id) = synthetic_host_run();
    let expected = json!({"old":2,"same":5,"later":4});
    let (mut result, mut metadata) = app.snapshot(
        &id,
        "synthetic",
        &Journal::new(),
        &[],
        &Value::Null,
        Some((&[], None)),
        None,
    );
    assert_eq!(metadata["generations"], expected);
    assert_eq!(result["generations"], expected);

    // Host state changed since the old snapshot; an incoming stale snapshot is
    // never the source of generation admission or of a new counter.
    app.jobs
        .update(&id, |job| {
            job.result.as_mut().unwrap()["generations"]["same"] = json!(6);
        })
        .unwrap();
    metadata["generations"] = json!({"same":1,"untrusted":999});
    result["generations"] = json!({"same":1,"untrusted":999});
    assert!(app.record(&id, JobState::Waiting, None, Some(result), metadata));
    let current = app.jobs.get(&id).unwrap().unwrap();
    let expected = json!({"old":2,"same":6,"later":4});
    assert_eq!(current.metadata.unwrap()["generations"], expected);
    assert_eq!(current.result.unwrap()["generations"], expected);
}

#[test]
fn terminal_guest_generation_field_is_not_authoritative_or_rewritten() {
    let (_directory, app, id) = synthetic_host_run();
    let guest = json!({"generations":{"guest-output":999},"value":"synthetic"});
    let (_result, metadata) = app.snapshot(
        &id,
        "synthetic",
        &Journal::new(),
        &[],
        &Value::Null,
        None,
        None,
    );
    assert!(app.record(
        &id,
        JobState::Completed,
        None,
        Some(guest.clone()),
        metadata
    ));
    let current = app.jobs.get(&id).unwrap().unwrap();
    assert_eq!(
        current.metadata.unwrap()["generations"],
        json!({"old":2,"same":5,"later":4})
    );
    assert_eq!(current.result.unwrap(), guest);
}

#[test]
fn malformed_current_counter_keeps_raw_host_record_without_reset() {
    let (_directory, app, id) = synthetic_host_run();
    app.jobs
        .update(&id, |job| {
            job.metadata.as_mut().unwrap()["generations"]["same"] = json!("ambiguous");
        })
        .unwrap();
    let before = app.jobs.get(&id).unwrap().unwrap();
    let (result, metadata) = app.snapshot(
        &id,
        "synthetic",
        &Journal::new(),
        &[],
        &Value::Null,
        Some((&[], None)),
        None,
    );
    assert!(!app.record(&id, JobState::Waiting, None, Some(result), metadata));
    let after = app.jobs.get(&id).unwrap().unwrap();
    // JobRegistry marks attempted updates with a new updated_at timestamp.
    // The actual host receipt and state must remain byte-equivalent.
    assert_eq!(after.metadata, before.metadata);
    assert_eq!(after.result, before.result);
    assert_eq!(after.state, before.state);
    assert_eq!(after.error, before.error);
}

#[tokio::test]
async fn approved_resume_bumps_durable_host_counter_not_guest_output() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let run = app
        .jobs
        .start("workflow", "generation-resume-fixture", None)
        .unwrap();
    let key = "step:two#1";
    let journal = Journal::from([(
        key.into(),
        JournalValue::Ok {
            ok: true,
            value: json!("synthetic"),
            rev: 2,
            issued_rev: 1,
        },
    )]);
    app.jobs
        .update(&run.id, |job| {
            job.state = JobState::Completed;
            job.metadata = Some(
                json!({"source":"async function main(){ return 7; }","args":null,
            "journal":journal,"dispatch":{(key):{}},"events":[],
            "generations":{(key):4,"untouched":9}}),
            );
            job.result = Some(json!({"generations":{(key):999,"guest-output":999}}));
        })
        .unwrap();
    // Pure guest fixture has no external calls or executor operations; the
    // ordinary existing resume gate is used, not an alternate admission.
    let resumed = app
        .resume_run(
            &run.id,
            catalog::WorkflowResumeSource::Same,
            &["two".into()],
        )
        .await
        .unwrap();
    assert_eq!(
        resumed.metadata.unwrap()["generations"],
        json!({(key):5,"untouched":9})
    );
    if !resumed.state.terminal() {
        assert_eq!(
            resumed.result.unwrap()["generations"],
            json!({(key):5,"untouched":9})
        );
    }
}
