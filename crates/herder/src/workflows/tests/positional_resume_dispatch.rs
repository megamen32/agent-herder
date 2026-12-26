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
    let dispatch = json!({(key):{"stage":"awaiting","session_ref":"synthetic-unfinished"}});
    let job = application.jobs.start("workflow", "positional-resume-fixture", None).unwrap();
    let before = application.jobs.update(&job.id, |job| {
        job.state = JobState::Failed;
        job.metadata = Some(json!({
            "workflow_name": "positional-resume", "source": compiled,
            "journal": journal, "dispatch": dispatch, "events": [],
        }));
        job.result = Some(json!({
            "source": compiled, "journal": journal, "dispatch": dispatch, "pending": old,
        }));
    }).unwrap().unwrap();

    // No evidence settles the old call. The edit must not reopen that slot
    // under the new prompt. Reconciliation, not a new send, is required.
    assert_eq!(
        application.resume_run(&job.id, catalog::WorkflowResumeSource::Latest, &[]).await,
        Err("workflow_resume_requires_reconciliation"),
    );
    assert_eq!(application.jobs.get(&job.id).unwrap().unwrap(), before);
}
