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
    let digest: String = Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    Some(digest)
}

#[test]
fn claim_revision_is_lowercase_sha256_hex() {
    let me = format!("{HANDS}run-1");
    let mut task = Task::default();
    task.goal.state = GoalState::Active;
    task.assignee = Some(me.clone());

    let revision = claim_revision(&task, &me).unwrap();
    assert_eq!(revision.len(), 64);
    assert!(
        revision
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    );
}

fn recorded_claim(metadata: &Value, topic: &str, task: &Task, me: &str) -> bool {
    let Some(at) = task.goal.at.as_deref().filter(|at| !at.is_empty()) else { return false };
    let Some(journal) = metadata["journal"].as_object() else { return false };
    journal.iter().any(|(key, entry)| {
        if !key.ends_with(":herder") { return false; }
        // The workflow host retains direct or sequenced successful herder
        // receipts. Only a changed goal_set task receipt qualifies; neither
        // a read-back guess, a model answer nor a missing receipt does.
        let entry = settled(entry);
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
            job.result.as_ref().and_then(|result| result.as_array().or_else(|| result["value"].as_array())).is_some_and(|rows|
                rows.iter().all(|row| row["id"].as_str().is_some_and(|id| !id.is_empty() && id != task.id)))
        }
        // Interrupted can resume; live/missing/unknown is never proof of death.
        _ => false,
    }
}

fn settled(entry: &Value) -> &Value {
    entry.pointer("/settlement/result").unwrap_or(entry)
}

fn pr_in(text: &str) -> Option<&str> {
    static PR: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(||
        regex::Regex::new(r"https://github\.com/[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+/pull/[0-9]+").unwrap());
    PR.find(text).map(|found| found.as_str())
}

fn branch_in(text: &str) -> Option<&str> {
    static BRANCH: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(||
        regex::Regex::new(concat!(
            r"(?i)\bbranch(?:(?::[ \t]*|[ \t]+`)([a-z0-9_][a-z0-9_./-]*)",
            r"|[ \t]+([a-z0-9_][a-z0-9_./-]*); (?:PR https://github\.com/|no PR recorded\b))",
        )).unwrap());
    let captures = BRANCH.captures(text)?;
    captures.get(1).or_else(|| captures.get(2)).map(|name| name.as_str())
}

fn artifact_line(pr: Option<&str>, branch: Option<&str>) -> String {
    match (pr, branch) {
        (Some(pr), Some(branch)) => format!("branch {branch}; PR {pr}"),
        (Some(pr), None) => format!("PR {pr}"),
        (None, Some(branch)) => format!("branch {branch}; no PR recorded"),
        (None, None) => "no branch or PR recorded; check the worker's existing worktree".into(),
    }
}

pub(in crate::application::coordination) fn exit_note(task: &Task, reply: &str) -> String {
    let previous = task.goal.note.as_deref().unwrap_or_default();
    let pr = pr_in(reply).or_else(|| pr_in(previous));
    let branch = branch_in(reply).or_else(|| branch_in(previous));
    format!("Worker exited without an answer; {}.", artifact_line(pr, branch))
}

/// Recover only item-bound work: one run can dispatch several items at once.
pub(in crate::application::coordination) fn recovery_note(job: &JobRecord, topic: &str, task: &Task, reason: &str) -> String {
    let metadata = job.metadata.as_ref().unwrap_or(&Value::Null);
    let result = job.result.as_ref().unwrap_or(&Value::Null);
    let journal = metadata["journal"].as_object().or_else(|| result["journal"].as_object());
    let dispatch = metadata["dispatch"].as_object().or_else(|| result["dispatch"].as_object());
    let latest = dispatch.into_iter().flatten().filter_map(|(key, row)| {
        let item = &row["hand_out_item"];
        if item[0] != topic || item[1] != task.id { return None; }
        let receipt = settled(journal?.get(key)?);
        if receipt["ok"] != true { return None; }
        let answer = &receipt["value"];
        let text = answer["result"].as_str().unwrap_or_default();
        let pr = answer["pr"].as_str().and_then(pr_in).or_else(|| pr_in(text));
        let branch = branch_in(text);
        if pr.is_none() && branch.is_none() { return None; }
        Some((row["dispatched_at"].as_u64().unwrap_or_default(), pr, branch))
    }).max();
    let previous = task.goal.note.as_deref().unwrap_or_default();
    let previous_pr = pr_in(previous);
    let (pr, branch) = latest.map_or_else(
        || (previous_pr, branch_in(previous)),
        |(_, pr, branch)| (pr, branch.or_else(|| {
            // Do not pair a new artifact with a branch from another attempt.
            if pr.is_some() && pr == previous_pr { branch_in(previous) } else { None }
        })),
    );
    let branch = pr.and_then(|pr| journal?.iter().filter_map(|(key, entry)| {
        let entry = settled(entry);
        let value = &entry["value"];
        if !key.ends_with(":git") || entry["ok"] != true || value["url"] != pr { return None; }
        value["branch"].as_str().filter(|branch| !branch.is_empty() && !branch.chars().any(char::is_whitespace))
    }).next()).or(branch);
    // Never use a PR taken from an unbound error or a different item in the run.
    let reason = reason.split("; PR ").next().unwrap_or(reason).split_whitespace().collect::<Vec<_>>().join(" ");
    format!("{}; {}.", reason.chars().take(400).collect::<String>(), artifact_line(pr, branch))
}

#[cfg(test)]
fn failed_workflow(metadata: Value) -> JobRecord {
    JobRecord {
        id: "job".into(), kind: "workflow".into(), request_key: "test".into(), state: JobState::Failed,
        created_at_ms: 0, updated_at_ms: 0, owner_session_id: None, progress: 0, status_message: None, result: None,
        metadata: Some(metadata), error: None,
    }
}

#[test]
fn notes_use_only_the_items_recorded_pr_and_branch() {
    let task = Task { id: "watchdog-tick-on-events".into(), ..Task::default() };
    let pr = "https://github.com/megamen32/agent-herder/pull/2097";
    let other = "https://github.com/megamen32/agent-herder/pull/2096";
    let job = failed_workflow(serde_json::json!({
        "dispatch": {
            "67:agent.ask": {"hand_out_item":["another-topic","watchdog-tick-on-events"],"dispatched_at":20},
            "75:agent.ask": {"hand_out_item":["agent-herder","watchdog-tick-on-events"],"dispatched_at":10}
        },
        "journal":{
            "67:agent.ask":{"ok":true,"value":{"pr":other}},
            "75:agent.ask":{"settlement":{"result":{"ok":true,"value":{"pr":pr}}}},
            "216:git":{"settlement":{"result":{"ok":true,"value":{"url":pr,"branch":"chatgpt/watchdog-tick-on-events"}}}}
        }
    }));
    assert_eq!(recovery_note(&job, "agent-herder", &task, "Run ended\nfailed"),
        format!("Run ended failed; branch chatgpt/watchdog-tick-on-events; PR {pr}."));
    assert_eq!(exit_note(&task, pr), format!("Worker exited without an answer; PR {pr}."));
    assert_eq!(exit_note(&task, "Branch: fix/watchdog"),
        "Worker exited without an answer; branch fix/watchdog; no PR recorded.");
    assert!(exit_note(&task, "").contains("no branch or PR recorded"));
}

#[test]
fn a_branch_only_receipt_survives_another_recovery() {
    let mut task = Task { id: "a".into(), ..Task::default() };
    task.goal.note = Some("PR https://github.com/megamen32/agent-herder/pull/2096".into());
    let job = failed_workflow(serde_json::json!({
        "dispatch": {
            "1:agent.ask": {"hand_out_item":["project","a"],"dispatched_at":1},
            "2:agent.ask": {"hand_out_item":["project","b"],"dispatched_at":2}
        },
        "journal": {
            "1:agent.ask":{"settlement":{"result":{"ok":true,"value":{"result":"Branch: fix/a"}}}},
            "2:agent.ask":{"ok":true,"value":{"result":"Branch: fix/b"}}
        }
    }));
    let note = recovery_note(&job, "project", &task, "Run ended");
    assert_eq!(note, "Run ended; branch fix/a; no PR recorded.");
    task.goal.note = Some(note);
    let empty_job = failed_workflow(Value::Null);
    assert_eq!(recovery_note(&empty_job, "project", &task, "Run ended again"),
        "Run ended again; branch fix/a; no PR recorded.");
    assert_eq!(exit_note(&task, ""), "Worker exited without an answer; branch fix/a; no PR recorded.");
}

#[test]
fn branch_names_round_trip_in_notes_with_a_pr_but_not_in_the_missing_marker() {
    let mut task = Task::default();
    let pr = "https://github.com/megamen32/agent-herder/pull/2097";
    let note = exit_note(&task, &format!("Branch: fix/a; PR {pr}"));
    task.goal.note = Some(note.clone());
    assert_eq!(exit_note(&task, ""), note);
    assert_eq!(branch_in(&artifact_line(None, None)), None);
}
