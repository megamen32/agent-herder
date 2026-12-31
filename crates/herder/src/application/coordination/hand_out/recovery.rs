//! A recovery notice may release only the exact still-active hand-out claim.
use super::{HANDS, GoalState, Task};
use crate::application::automation_jobs::{JobRecord, JobState};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub(in crate::application::coordination) fn run_id(me: &str) -> Option<&str> {
    me.strip_prefix(HANDS).filter(|id| !id.is_empty())
}

pub(in crate::application::coordination) fn claim_revision(task: &Task, me: &str) -> Option<String> {
    run_id(me)?;
    if task.goal.state != GoalState::Active || task.assignee.as_deref() != Some(me)
        || task.needs_owner || task.question.is_some() || task.owner_said.is_some() || task.remind
    {
        return None;
    }
    // Exact retained task, including its timestamp, not a guessed run clock.
    let bytes = serde_json::to_vec(task).ok()?;
    Some(format!("{:x}", Sha256::digest(bytes)))
}

fn recorded_claim(metadata: &Value, topic: &str, task: &Task, me: &str) -> bool {
    let Some(at) = task.goal.at.as_deref().filter(|at| !at.is_empty()) else { return false };
    let Some(journal) = metadata["journal"].as_object() else { return false };
    journal.iter().any(|(key, entry)| {
        if !key.ends_with(":herder") { return false; }
        // The workflow host retains direct or sequenced successful herder
        // receipts. Only a changed goal_set task receipt qualifies; neither
        // a read-back guess, a model answer nor a missing receipt does.
        let entry = entry.get("settlement").and_then(|v| v.get("result")).unwrap_or(entry);
        let receipt = &entry["value"];
        let seen = &receipt["task"];
        entry["ok"] == true && receipt["changed"] == true && receipt.get("heldBy") == Some(&Value::Null)
            && seen["topic"] == topic && seen["id"] == task.id && seen["assignee"] == me
            && seen["state"] == "active" && seen["at"] == at
    })
}

pub(in crate::application::coordination) fn matching_recovery(
    job: &JobRecord, topic: &str, task: &Task, me: &str, revision: &str,
) -> bool {
    if run_id(me) != Some(job.id.as_str()) || job.kind != "workflow"
        || claim_revision(task, me).as_deref() != Some(revision)
    { return false; }
    match job.state {
        // Preserve the established terminal recovery policy for these states.
        JobState::Failed | JobState::Cancelled => true,
        JobState::Completed => {
            let Some(metadata) = job.metadata.as_ref() else { return false };
            let Some(name) = metadata["workflow_name"].as_str().filter(|name| !name.is_empty()) else { return false };
            if metadata["workflow"] != name || !recorded_claim(metadata, topic, task, me) {
                return false;
            }
            // Completed workflow output is the ordinary hand-out result array.
            // If it already contains this item's answer, leave it for reconciliation.
            job.result.as_ref().and_then(Value::as_array).is_some_and(|rows|
                rows.iter().all(|row| row["id"].as_str().is_some_and(|id| !id.is_empty() && id != task.id)))
        }
        // Interrupted can resume; live/missing/unknown is never proof of death.
        _ => false,
    }
}
