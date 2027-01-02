use super::*;
use crate::adapters::opencode::background_jobs::JOBS_PATH;
use serde_json::Value;
use std::collections::BTreeSet;

// Finished jobs remain visible until OpenCode delivers their synthetic result.
fn counts(job: &Value, now: u64) -> bool {
    let time = &job["time"];
    job["persistent"] != true
        && time["started"].as_u64().is_some_and(|t| now.saturating_sub(t) <= 3_600_000)
        && (job["status"] == "running"
            || time["completed"].as_u64().is_none_or(|t| now.saturating_sub(t) <= 60_000))
}

impl OpenCodeSessionReader {
    pub(in crate::adapters::opencode) async fn background_jobs(
        &self,
        session: Option<&str>,
    ) -> Option<Vec<Value>> {
        let path = match session {
            Some(id) if valid_native_session_id(id) => format!("{JOBS_PATH}?sessionID={id}"),
            Some(_) => return None,
            None => JOBS_PATH.into(),
        };
        let response = self
            .connection
            .request("herder-jobs", Method::GET, &path)
            .ok()?
            .send()
            .await
            .ok()?;
        if !response.status().is_success() {
            return None;
        }
        response.json::<Value>().await.ok()?.get_mut("data")?.as_array_mut().map(std::mem::take)
    }

    /// Optional on older servers. One unfiltered request covers an entire listing.
    pub async fn job_sessions(&self, session: Option<&str>) -> BTreeSet<String> {
        let jobs = tokio::time::timeout(std::time::Duration::from_secs(2), self.background_jobs(session))
            .await.ok().flatten().unwrap_or_default();
        let now = now_ms() as u64;
        jobs.iter()
            .filter(|job| counts(job, now))
            .filter_map(|job| job["sessionID"].as_str().map(str::to_owned))
            .collect()
    }

    pub async fn has_job(&self, id: &str) -> bool {
        self.job_sessions(Some(id)).await.contains(id)
    }
}

#[test]
fn background_job_age_limits_are_inclusive() {
    let now = 5_000_000_u64;
    for (persistent, status, age, completed_age, expected) in [
        (false, "running", 3_600_000_u64, None, true),
        (false, "running", 3_600_001, None, false),
        (true, "running", 1, None, false),
        (false, "completed", 90_000, Some(60_000_u64), true),
        (false, "failed", 90_000, Some(60_001), false),
        (false, "completed", 3_600_001, Some(1), false),
        (false, "running", 90_000, Some(60_001), true),
    ] {
        let job = serde_json::json!({"persistent":persistent,"status":status,
            "time":{"started":now-age,"completed":completed_age.map(|age| now-age)}});
        assert_eq!(counts(&job, now), expected, "{job}");
    }
}
