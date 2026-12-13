
use super::*;

#[test]
fn native_wait_evidence_is_owner_bound_and_never_a_result_read_bypass() {
    use crate::application::automation_jobs::{JobRecord, JobState};
    let mut job = JobRecord {
        id: "run".into(),
        kind: "workflow".into(),
        request_key: "key".into(),
        state: JobState::Completed,
        created_at_ms: 1,
        updated_at_ms: 2,
        owner_session_id: None,
        progress: 100,
        status_message: None,
        error: None,
        result: Some(json!({"private":"synthetic-canary"})),
        metadata: Some(
            json!({"owner_principal":"alice","owner_instance_id":"instance","native_exec_policy":"generation"}),
        ),
    };
    for (principal, instance, allowed) in [
        ("alice", "instance", true),
        ("bob", "instance", false),
        ("alice", "other", false),
    ] {
        let evidence = workflow_completion_evidence(&job, principal, instance);
        assert_eq!(evidence.is_ok(), allowed);
        if let Ok(Some(value)) = evidence {
            assert_eq!(value["run"]["state"], "completed");
            assert!(!value.to_string().contains("synthetic-canary"));
            assert!(value["run"].get("metadata").is_none());
        } else {
            assert_eq!(evidence.unwrap_err(), "workflow_run_not_found");
        }
    }
    job.state = JobState::Running;
    assert_eq!(
        workflow_completion_evidence(&job, "alice", "instance"),
        Ok(None)
    );
    job.state = JobState::Completed;
    job.metadata = Some(json!({"owner_principal":"alice","owner_instance_id":"instance"}));
    assert_eq!(
        workflow_completion_evidence(&job, "alice", "other")
            .unwrap()
            .unwrap()["run"]["result"],
        job.result.unwrap()
    );
}
