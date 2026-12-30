use super::*;

pub(in crate::workflows) fn persisted_run(database: &Path, id: &str) -> Vec<u8> {
    let path = WorkflowApplication::workflow_jobs_path(database);
    let index: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let entry = index["jobs"].as_array().unwrap().iter().find(|row| row["id"] == id).unwrap();
    let digest = entry["digest"].as_str().unwrap();
    fs::read(path.with_extension(format!("run-{digest}"))).unwrap()
}

#[tokio::test]
async fn running_workflow_stores_one_journal_and_recovers_old_and_new_records() {
    let dir = tempfile::tempdir().unwrap();
    let database = dir.path().join("owner.db");
    let app = WorkflowApplication::open(&database).unwrap();
    let source = "async function main() { return (await mcp('server', 'read', {})).length; }";
    let args = json!({});
    let StepResult::Suspended(pending) = run_step(source, &Journal::new(), &args) else {
        panic!("expected the guest to wait for its read");
    };
    let journal = Journal::from([(pending[0].key.clone(), JournalValue::Ok {
        ok: true, value: json!("x".repeat(550_000)), rev: 1, issued_rev: 0,
    })]);

    let new = app.jobs.start("workflow", "new", None).unwrap();
    let (result, metadata) = app.snapshot(&new.id, source, &journal, &[], &args, Some((&pending, None)), None);
    assert!(app.record(&new.id, JobState::Running, None, Some(result.clone()), metadata.clone()));
    let bytes = persisted_run(&database, &new.id);
    let row: Value = serde_json::from_slice(&bytes).unwrap();
    assert_eq!(row["result"]["journal"], json!(journal));
    assert!(row["metadata"].get("journal").is_none());
    assert!(bytes.len() < 1_000_000, "running record: {} bytes", bytes.len());

    // Write the pre-change shape directly, bypassing engine snapshot creation.
    let old = app.jobs.start("workflow", "old", None).unwrap();
    app.jobs.update(&old.id, |job| {
        job.state = JobState::Running;
        job.result = Some(result);
        let mut metadata = metadata;
        metadata["journal"] = json!(journal);
        job.metadata = Some(metadata);
    }).unwrap();
    let legacy: Value = serde_json::from_slice(&persisted_run(&database, &old.id)).unwrap();
    assert_eq!(legacy["metadata"]["journal"], legacy["result"]["journal"]);

    drop(app);
    let reopened = WorkflowApplication::open(&database).unwrap();
    for id in [&old.id, &new.id] {
        let finished = terminal_with_ticks(&reopened, id).await;
        assert_eq!(finished.state, JobState::Completed, "{:?}", finished.error);
        assert_eq!(finished.result, Some(json!(550_000)), "must replay the saved read");
    }
}
