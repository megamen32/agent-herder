//! Synthetic compiled-source identity at the resume admission boundary.
use super::*;

const SOURCE: &str = "async function main() { return 7; }";
const CHANGED: &str = "async function main() { return 8; }";

fn fixture(application: &WorkflowApplication, latest: &str) -> (JobRecord, Journal) {
    application.workflows.save_source("latest-resume", latest, None).unwrap();
    let compiled = compile_workflow(&compose_source(&application.blocks.list().unwrap(), SOURCE)).unwrap();
    let journal = Journal::from([
        ("0:state.get".into(), JournalValue::Ok { ok: true, value: json!(7), rev: 1, issued_rev: 0 }),
        ("1:exec".into(), JournalValue::Exec {
            native_exec: serde_json::from_value(json!({"optionsHash":"synthetic-receipt", "error":{"code":"exec_spawn_failed","message":"synthetic terminal failure"}})).unwrap(),
            rev: 2, issued_rev: 0,
        }),
    ]);
    // Only a stored synthetic receipt; no process descriptor, host, or exec call.
    let job = application.jobs.start("workflow", "latest-resume-fixture", None).unwrap();
    let stored = application.jobs.update(&job.id, |job| {
        job.state = JobState::Failed;
        job.metadata = Some(json!({"workflow_name":"latest-resume","source":compiled,
            "journal":journal,"dispatch":{},"events":[]}));
    }).unwrap().unwrap();
    (stored, journal)
}

#[tokio::test]
async fn latest_identical_compiled_source_preserves_native_receipts() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let (job, journal) = fixture(&application, SOURCE);
    let resumed = application.resume_run(&job.id, catalog::WorkflowResumeSource::Latest, &[]).await.unwrap();
    assert_ne!(resumed.state, JobState::Failed);
    let metadata = resumed.metadata.as_ref().unwrap();
    assert!(metadata.get("journal").is_none());
    assert_eq!(resumed.result.as_ref().unwrap()["journal"], json!(journal));
    assert!(metadata["events"].as_array().unwrap().iter().any(|event|
        event["kind"] == "resume" && event["kept"] == 2 && event["dropped"] == 0));
    if let Some(result) = resumed.result.as_ref().filter(|value| value.get("journal").is_some()) {
        assert_eq!(result["journal"], json!(journal));
    }
}

#[tokio::test]
async fn latest_changed_compiled_source_still_refuses_native_receipt_replay() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let (job, _) = fixture(&application, CHANGED);
    assert_eq!(application.resume_run(&job.id, catalog::WorkflowResumeSource::Latest, &[]).await,
        Err("exec_idempotency_conflict"));
    assert_eq!(application.jobs.get(&job.id).unwrap().unwrap(), job);
}

#[tokio::test]
async fn resume_returns_the_accepted_plan_before_scheduler_progress() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application.jobs.start("workflow", "resume-acceptance-fixture", None).unwrap();
    let journal = Journal::new();
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Failed;
        job.metadata = Some(json!({
            "source": SOURCE, "journal": journal, "dispatch": {}, "events": [],
        }));
    }).unwrap();

    // A real local registry claim is synchronous; its spawned advance cannot
    // be polled before these assertions on this single-thread test runtime.
    // The guest is a pure constant expression and no external host is attached.
    let accepted = application.resume_run(
        &job.id, catalog::WorkflowResumeSource::Same, &[],
    ).await.unwrap();
    let current = application.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(current.state, JobState::Running);
    assert_eq!(accepted.state, JobState::Waiting);
    assert_eq!(accepted.status_message.as_deref(), Some("workflow resumed"));
    let plan = accepted.result.as_ref().unwrap();
    assert_eq!(plan["source"], SOURCE);
    assert_eq!(plan["journal"], json!(Journal::new()));
    assert_eq!(plan["resume_intent"], true);
    assert_eq!(accepted.metadata.as_ref().unwrap()["events"], json!([
        {"kind":"resume", "from_state":JobState::Failed, "kept":0, "dropped":0}
    ]));
}
