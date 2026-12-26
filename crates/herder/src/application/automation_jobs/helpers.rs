use super::types::JobRecord;
#[cfg(test)]
use super::types::JobState;
use std::{io, time::{SystemTime, UNIX_EPOCH}};

pub(super) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

pub(super) fn hex_digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(super) fn invalid_store(error: impl std::fmt::Display) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, error.to_string())
}

pub(super) fn lock_error<T>(_: std::sync::PoisonError<T>) -> io::Error {
    io::Error::other("job registry unavailable")
}

/// The record to write after a change, or nothing when it stayed the same. A
/// tick may repeat what it already recorded, and every write replaces the whole
/// job file.
pub(super) fn stamped_if_changed(before: &JobRecord, after: &JobRecord, now_ms: u64) -> Option<JobRecord> {
    (before != after).then(|| JobRecord { updated_at_ms: now_ms, ..after.clone() })
}

/// Whether a change must survive a power cut before its author goes on. How far
/// a run got and how long it computed is only told; everything else decides
/// what happens next.
pub(super) fn must_reach_disk(before: &JobRecord, after: &JobRecord) -> bool {
    decisive(before) != decisive(after)
}

fn decisive(job: &JobRecord) -> JobRecord {
    let mut job = JobRecord { updated_at_ms: 0, progress: 0, status_message: None, ..job.clone() };
    if let Some(metadata) = job.metadata.as_mut().and_then(serde_json::Value::as_object_mut) {
        metadata.remove("cpu_ms");
        metadata.remove("cpu_limit_ms");
        if metadata.is_empty() {
            job.metadata = None;
        }
    }
    job
}

#[test]
fn table_only_progress_may_be_lost_in_a_power_cut() {
    use serde_json::json;
    type Change = fn(&mut JobRecord);
    let job: JobRecord = serde_json::from_value(json!({
        "id":"job-1","kind":"workflow","request_key":"k","state":"running","created_at_ms":1,"updated_at_ms":1,
        "owner_session_id":null,"progress":0,"status_message":null,"result":{"journal":{}},"metadata":{"cpu_ms":1},"error":null
    })).unwrap();
    let cases: [(&str, bool, Change); 7] = [
        ("nothing", false, |_| ()),
        ("progress", false, |job| { job.progress = 5; job.status_message = Some("working".into()); job.updated_at_ms = 9; }),
        ("cpu time", false, |job| job.metadata = Some(json!({"cpu_ms": 7, "cpu_limit_ms": 9}))),
        ("state", true, |job| job.state = JobState::Cancelling),
        ("settlement", true, |job| job.result = Some(json!({"journal": {"0:mcp": {}}}))),
        ("metadata", true, |job| job.metadata = Some(json!({"cpu_ms": 1, "source": "x"}))),
        ("error", true, |job| job.error = Some("lost".into())),
    ];
    for (name, expected, change) in cases {
        let mut after = job.clone();
        change(&mut after);
        assert_eq!(must_reach_disk(&job, &after), expected, "{name}");
    }
}

#[test]
fn only_a_changed_record_is_stamped_for_writing() {
    let before: JobRecord = serde_json::from_value(serde_json::json!({
        "id":"job-1","kind":"workflow","request_key":"k","state":"cancelling","created_at_ms":1,"updated_at_ms":1,
        "owner_session_id":null,"progress":0,"status_message":null,"result":null,"error":null
    })).unwrap();
    assert_eq!(stamped_if_changed(&before, &before.clone(), 9), None);
    let after = JobRecord { progress: 5, ..before.clone() };
    assert_eq!(stamped_if_changed(&before, &after, 9), Some(JobRecord { updated_at_ms: 9, ..after }));
}
