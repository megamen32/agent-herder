//! Synthetic recovery of an admitted resume before its first new snapshot.
use super::*;

#[test]
fn resumed_plan_is_recoverable_after_claim_owner_stops_before_snapshot() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("owner.db");
    let source = "async function main() { return 7; }";

    // A current-thread runtime makes the boundary deterministic: the resume
    // transaction and its scheduler claim persist synchronously. Do not yield
    // after that claim. Dropping this runtime discards the unpolled task and
    // releases its owner, without executing the guest or any external call.
    let first = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let claimed = first.block_on(async {
        let application = WorkflowApplication::open(&database).unwrap();
        let job = application.jobs.start("workflow", "resume-recovery-fixture", None).unwrap();
        application.jobs.update(&job.id, |job| {
            job.state = JobState::Failed;
            job.metadata = Some(json!({
                "source": source, "journal": Journal::new(), "dispatch": {}, "events": [],
            }));
        }).unwrap();
        application.resume_run(
            &job.id, catalog::WorkflowResumeSource::Same, &[],
        ).await.unwrap();
        let claimed = application.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(claimed.state, JobState::Running);
        let plan = claimed.result.as_ref().unwrap();
        assert_eq!(plan["source"], source);
        assert_eq!(plan["journal"], json!(Journal::new()));
        assert_eq!(plan["pending"], json!([]));
        claimed
    });
    drop(first);

    let second = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    second.block_on(async {
        let application = WorkflowApplication::open(&database).unwrap();
        // Opening the registry records Interrupted for the abandoned owner.
        let recovered = application.jobs.get(&claimed.id).unwrap().unwrap();
        assert_eq!(recovered.state, JobState::Interrupted);
        assert_eq!(recovered.result, claimed.result);
        assert_eq!(recovered.metadata, claimed.metadata);

        // The ordinary scheduler recovers the saved plan. This proves it is
        // claimable after owner exit, not that any guest/provider ran.
        application.tick();
        let next = application.jobs.get(&claimed.id).unwrap().unwrap();
        assert_eq!(next.state, JobState::Running);
        assert_eq!(next.status_message.as_deref(), Some("workflow running"));
        assert_eq!(next.result, claimed.result);
        // The resume receipt is the only new metadata; the saved plan and
        // all metadata that existed before the interruption must survive.
        let mut metadata = next.metadata.unwrap();
        let receipt = metadata
            .as_object_mut()
            .unwrap()
            .remove(crate::application::automation_jobs::WORKFLOW_OWNER_RECOVERY);
        assert_eq!(receipt, Some(json!(recovered.updated_at_ms)));
        assert_eq!(Some(metadata), claimed.metadata);
    });
    drop(second);
}
