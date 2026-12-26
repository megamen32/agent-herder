//! A changed positional call must not inherit an unfinished legacy dispatch.
use super::*;

#[tokio::test]
async fn latest_changed_positional_ask_does_not_inherit_unfinished_dispatch() {
    const OLD: &str = "async function main() { return await ask('count apples'); }";
    const LATEST: &str = "async function main() { return await ask('count pears'); }";
    let journal = Journal::new();

    // The local guest evaluator yields inert call descriptions, never a host
    // dispatch. Verify that only the call arguments, not its positional key,
    // have changed.
    let StepResult::Suspended(old) = run_step(OLD, &journal, &Value::Null) else {
        panic!("old fixture should suspend at an ask");
    };
    let StepResult::Suspended(latest) = run_step(LATEST, &journal, &Value::Null) else {
        panic!("latest fixture should suspend at an ask");
    };
    assert_eq!(old.len(), 1);
    assert_eq!(latest.len(), 1);
    assert_eq!(old[0].kind, "agent.ask");
    assert_eq!(old[0].key, latest[0].key);
    assert_ne!(old[0].args, latest[0].args);
    let key = old[0].key.clone();

    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    application.workflows.save_source("positional-resume", LATEST, None).unwrap();
    let compiled = compile_workflow(
        &compose_source(&application.blocks.list().unwrap(), OLD),
    ).unwrap();
    // A persisted legacy slot is unfinished: no matching completed receipt.
    // These are synthetic data only, no host is configured and neither
    // fixture can create or contact a real agent.
    let dispatch = json!({(key.clone()):{"stage":"awaiting","session_ref":"synthetic-unfinished"}});
    let job = application.jobs.start("workflow", "positional-resume-fixture", None).unwrap();
    let before = application.jobs.update(&job.id, |job| {
        job.state = JobState::Failed;
        job.metadata = Some(json!({
            "workflow_name": "positional-resume", "source": compiled,
            "stable_ask_keys": true, "encoded_step_names": true,
            "journal": journal, "dispatch": dispatch, "events": [],
        }));
        job.result = Some(json!({
            "source": compiled, "journal": journal, "dispatch": dispatch, "pending": old,
        }));
    }).unwrap().unwrap();

    // Acceptance does not execute a second preview. The normal controlled
    // replay sees the changed descriptor and must stop before consumption.
    let accepted = application.resume_run(
        &job.id, catalog::WorkflowResumeSource::Latest, &[],
    ).await.unwrap();
    assert_eq!(accepted.state, JobState::Waiting);
    let stopped = terminal(&application, &job.id).await;
    assert_eq!(stopped.state, JobState::Failed);
    assert_eq!(stopped.error.as_deref(), Some("workflow_resume_requires_reconciliation"));
    let saved = stopped.result.as_ref().unwrap();
    assert_eq!(saved["dispatch"][&key]["session_ref"], before.result.as_ref().unwrap()["dispatch"][&key]["session_ref"]);
    assert_eq!(saved["journal"], json!(Journal::new()));
}

#[tokio::test]
async fn latest_unchanged_positional_ask_preserves_unfinished_dispatch() {
    assert_unchanged_positional_ask(false).await;
}

#[tokio::test]
async fn recorded_failure_preserves_unchanged_positional_ask_identity() {
    assert_unchanged_positional_ask(true).await;
}

async fn assert_unchanged_positional_ask(record_failure: bool) {
    const OLD: &str = "async function main() { await ask('count apples'); return 7; }";
    const LATEST: &str = "async function main() { await ask('count apples'); return 8; }";
    let journal = Journal::new();
    let StepResult::Suspended(old) = run_step(OLD, &journal, &Value::Null) else {
        panic!("old fixture should suspend at an ask");
    };
    let StepResult::Suspended(latest) = run_step(LATEST, &journal, &Value::Null) else {
        panic!("latest fixture should suspend at an ask");
    };
    assert_eq!(old.len(), 1);
    assert_eq!(latest.len(), 1);
    assert_eq!(old[0].kind, "agent.ask");
    assert_eq!(old[0].key, latest[0].key);
    assert_eq!(old[0].args, latest[0].args);
    let key = old[0].key.clone();

    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    application.workflows.save_source("positional-resume", LATEST, None).unwrap();
    let blocks = application.blocks.list().unwrap();
    let compiled = compile_workflow(&compose_source(&blocks, OLD)).unwrap();
    let latest_compiled = compile_workflow(&compose_source(&blocks, LATEST)).unwrap();
    assert_ne!(compiled, latest_compiled);

    // Inert legacy observation for the same unfinished call, not authorization
    // of a new send. A later source line changed after the identical call.
    let dispatch = json!({(key.clone()):{"stage":"awaiting","session_ref":"synthetic-unfinished"}});
    let job = application.jobs.start("workflow", "positional-resume-same-fixture", None).unwrap();
    let saved = application.jobs.update(&job.id, |job| {
        job.state = if record_failure { JobState::Running } else { JobState::Failed };
        job.metadata = Some(json!({
            "workflow_name": "positional-resume", "source": compiled,
            "stable_ask_keys": true, "encoded_step_names": true,
            "journal": journal, "dispatch": dispatch, "events": [],
        }));
        job.result = Some(json!({
            "source": compiled, "journal": journal, "dispatch": dispatch, "pending": old,
        }));
    }).unwrap().unwrap();
    if record_failure {
        assert!(application.record(
            &job.id, JobState::Failed, Some("synthetic_failed".into()),
            None, saved.metadata.unwrap(),
        ));
        let failed = application.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(failed.state, JobState::Failed);
        assert_eq!(failed.result.as_ref().unwrap()["pending"], json!([]));
        let slot = &failed.result.as_ref().unwrap()["dispatch"][&key];
        assert!(slot["failed_call_hash"].is_string());
        assert_eq!(slot, &failed.metadata.as_ref().unwrap()["dispatch"][&key]);
        assert!(slot.get("resume_call_hash").is_none());
    }

    // The current-thread fixture does not poll the newly scheduled task, and
    // no actual host is configured. This checks only admission.
    let accepted = application.resume_run(
        &job.id, catalog::WorkflowResumeSource::Latest, &[],
    ).await.unwrap();
    let result = accepted.result.as_ref().unwrap();
    assert_eq!(result["source"], latest_compiled);
    assert_eq!(result["dispatch"][&key]["session_ref"], dispatch[&key]["session_ref"]);
    assert!(!resume_dispatch_guard::positional_call_requires_reconciliation(result, &latest));
}
