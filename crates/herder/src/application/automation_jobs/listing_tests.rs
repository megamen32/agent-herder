use super::*;
use crate::application::automation_jobs::JobState;

fn heavy(at: u64) -> JobRecord {
    JobRecord {
        id: format!("job-{at}"),
        kind: "workflow".into(),
        request_key: format!("cadence:{at}"),
        state: JobState::Completed,
        created_at_ms: at,
        updated_at_ms: at + 1,
        owner_session_id: Some("session".into()),
        progress: 100,
        status_message: Some("step ".repeat(500)),
        result: Some(json!({"transcript": "x".repeat(40_000)})),
        metadata: Some(json!({"workflow_name": "cadence", "journal": "y".repeat(20_000)})),
        error: Some("e".repeat(1_000)),
    }
}

#[test]
fn a_listing_is_bounded_with_and_without_a_limit() {
    for (limit, expected) in [(None, 20), (Some(0), 0), (Some(7), 7), (Some(9_000), 500)] {
        assert_eq!(listed(limit), expected, "{limit:?}");
    }
}

#[test]
fn the_default_answer_of_many_heavy_jobs_stays_under_20_kb() {
    let jobs: Vec<JobRecord> = (0..1_000).map(heavy).take(listed(None)).collect();
    let answer = page(&jobs, false).to_string();
    assert!(answer.len() < 20 * 1024, "{} bytes", answer.len());
    let row = &page(&jobs, false)["jobs"][0];
    assert_eq!(row["id"], "job-0");
    assert_eq!(row["workflow"], "cadence");
    assert!(row.get("result").is_none() && row.get("metadata").is_none());
    assert!(row["status_message"].as_str().unwrap().chars().count() <= 161);
}

#[test]
fn whole_jobs_come_on_demand() {
    let jobs = vec![heavy(1)];
    let full = page(&jobs, true);
    assert_eq!(full["jobs"][0]["result"]["transcript"].as_str().unwrap().len(), 40_000);
    assert!(full.get("rows").is_none());
}

#[test]
fn short_texts_stay_whole() {
    let mut job = heavy(2);
    job.status_message = Some("running step 3".into());
    job.error = None;
    let row = summary(&job);
    assert_eq!(row["status_message"], "running step 3");
    assert!(row["error"].is_null());
}
