use super::*;
use catalog::WorkflowRunView;

#[derive(Default)]
pub(super) struct RunListOptions {
    pub updated_since_ms: Option<u64>,
    pub updated_until_ms: Option<u64>,
    pub created_since_ms: Option<u64>,
    pub newest_by_creation: bool,
    pub view: Option<WorkflowRunView>,
}

impl RunListOptions {
    pub fn includes(&self, created_at_ms: u64, updated_at_ms: u64) -> bool {
        self.created_since_ms.is_none_or(|min| created_at_ms >= min)
            && self.updated_since_ms.is_none_or(|min| updated_at_ms >= min)
            && self.updated_until_ms.is_none_or(|max| updated_at_ms <= max)
    }

    pub fn project(&self, job: &JobRecord) -> Value {
        let Some(view) = self.view else { return run_view(job) };
        let metadata = job.metadata.as_ref().unwrap_or(&Value::Null);
        let mut row = json!({
            "id": job.id, "state": job.state, "created_at_ms": job.created_at_ms,
            "updated_at_ms": job.updated_at_ms,
            "metadata": {
                "workflow_name": metadata["workflow_name"].as_str(),
                "workflow": metadata["workflow"].as_str(),
            },
        });
        if view == WorkflowRunView::Verdict && job.state == JobState::Completed
            && let Some(check) = job.result.as_ref().and_then(|result| result.get("check"))
        {
            row["result"] = json!({"check": {
                "kind": check["kind"].as_str(), "step": check["step"].as_str(), "code": check["code"].as_str(),
            }});
        }
        redact_sensitive_json(&mut row, None);
        row
    }
}

#[test]
fn the_window_is_inclusive_and_can_bound_both_times() {
    let opts = RunListOptions {
        created_since_ms: Some(5), updated_since_ms: Some(10), updated_until_ms: Some(20),
        ..Default::default()
    };
    for (creation, update, expected) in [(5, 10, true), (15, 20, true), (4, 10, false), (5, 9, false), (5, 21, false)] {
        assert_eq!(opts.includes(creation, update), expected);
    }
}

#[test]
fn summary_and_verdict_do_not_include_replay_data_or_guest_bodies() {
    let mut job = JobRecord {
        id: "run".into(), kind: "workflow".into(), request_key: "nightly:one".into(),
        state: JobState::Completed, created_at_ms: 5, updated_at_ms: 10,
        owner_session_id: None, progress: 100, status_message: None, error: None,
        metadata: Some(json!({"workflow":"nightly","journal":"private","events":[1]})),
        result: Some(json!({"check":{"kind":"ok","details":"private"},"body":"private"})),
    };
    let summary = RunListOptions { view: Some(WorkflowRunView::Summary), ..Default::default() };
    assert_eq!(summary.project(&job), json!({"id":"run","state":"completed","created_at_ms":5,"updated_at_ms":10,
        "metadata":{"workflow":"nightly","workflow_name":null}}));
    let verdict = RunListOptions { view: Some(WorkflowRunView::Verdict), ..Default::default() };
    assert_eq!(verdict.project(&job)["result"], json!({"check":{"kind":"ok","step":null,"code":null}}));
    job.state = JobState::Waiting;
    assert!(verdict.project(&job).get("result").is_none());
}
