use super::*;
use serde_json::json;

fn fixture() -> (ChatRecord, JobRecord) {
    let mut record: ChatRecord = serde_json::from_str(include_str!(
        "../../../tests/fixtures/chatgpt-runner/pending_correction.chat_record.json"
    ))
    .unwrap();
    let active = record.active.as_mut().unwrap();
    active.run_id = Some("job-1".into());
    let job = JobRecord {
        id: "job-1".into(),
        kind: "workflow".into(),
        request_key: chat_run::request_key(&active.start.manual_key),
        state: JobState::Waiting,
        created_at_ms: 0,
        updated_at_ms: 0,
        owner_session_id: None,
        progress: 0,
        status_message: None,
        result: None,
        metadata: None,
        error: None,
    };
    (record, job)
}

#[test]
fn workflow_owner_recovery_decision_table() {
    for (state, epoch, consumed, same_job, expected) in [
        (JobState::Waiting, None, None, true, Decision::Keep),
        (
            JobState::Interrupted,
            None,
            None,
            true,
            Decision::WaitForWorkflow,
        ),
        (
            JobState::Waiting,
            Some(12),
            None,
            true,
            Decision::Rebase(12),
        ),
        (
            JobState::Running,
            Some(12),
            Some(11),
            true,
            Decision::Rebase(12),
        ),
        (JobState::Waiting, Some(12), Some(12), true, Decision::Keep),
        (JobState::Waiting, Some(12), Some(13), true, Decision::Keep),
        (JobState::Waiting, Some(12), None, false, Decision::Keep),
        (JobState::Failed, Some(12), None, true, Decision::Keep),
        (JobState::Cancelled, Some(12), None, true, Decision::Keep),
    ] {
        let (mut record, mut job) = fixture();
        record.runtime.owner_recovery_epoch = consumed;
        if !same_job {
            job.id = "job-2".into();
        }
        job.state = state;
        job.metadata = epoch.map(|epoch| json!({"workflow_owner_recovery_epoch": epoch}));
        assert_eq!(decide(&record, &job), expected, "{job:?}");
    }
}

#[test]
fn workflow_owner_recovery_only_adjusts_unobserved_executor_time() {
    for (decision, expected_tick, expected_at, epoch) in [
        (Decision::Keep, true, 100, None),
        (Decision::WaitForWorkflow, false, 100, None),
        (Decision::Rebase(12), true, 5_000, Some(12)),
    ] {
        let (mut record, _) = fixture();
        let state = &mut record.runtime.run.as_mut().unwrap().state;
        state.last_progress_at = 100;
        state.idle_since = Some(99);
        state.pause_deadline = Some(6_000);
        let before = record.clone();
        assert_eq!(apply(&mut record, decision, 5_000), expected_tick);
        let state = &record.runtime.run.as_ref().unwrap().state;
        assert_eq!(state.last_progress_at, expected_at);
        assert_eq!(
            state.idle_since,
            if epoch.is_some() { None } else { Some(99) }
        );
        assert_eq!(state.pause_deadline, Some(6_000));
        assert_eq!(record.runtime.owner_recovery_epoch, epoch);
        assert_eq!(record.runtime.pending, before.runtime.pending);
        assert_eq!(record.active, before.active);
        assert_eq!(record.roles, before.roles);
    }
}
