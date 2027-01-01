//! The job store on disk while nobody uses the owner: finished runs pile up
//! (a cron workflow adds one a minute) and must not be rewritten with every
//! change of a live job.
use super::*;
use std::{fs, path::Path};

const FINISHED: usize = 300;
const DAY_MS: u64 = 86_400_000;

fn finished(at: u64, key: &str) -> serde_json::Value {
    let id = helpers::hex_digest(&serde_json::to_vec(&("workflow", key)).unwrap());
    serde_json::json!({
        "id": format!("job-{id}"), "kind": "workflow", "request_key": key,
        "state": "completed", "created_at_ms": at, "updated_at_ms": at,
        "owner_session_id": null, "progress": 100, "status_message": null,
        "result": {"payload": "x".repeat(4000)}, "metadata": {"workflow": "discovery"}, "error": null,
    })
}

/// A store as production has it: yesterday's finished runs in the one file.
fn yesterday(path: &Path, count: usize) {
    let at = helpers::now_ms() - DAY_MS;
    let jobs: Vec<_> = (0..count).map(|n| finished(at + n as u64, &format!("cron:{n}"))).collect();
    fs::write(path, serde_json::to_vec(&serde_json::json!({"jobs": jobs})).unwrap()).unwrap();
}

fn open(path: &Path) -> JobRegistry {
    JobRegistry::open_with_history(path, |_| false, |job| !job.request_key.starts_with("keep:")).unwrap()
}

#[test]
fn workflow_upgrade_preserves_live_and_archived_jobs_after_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.workflow-jobs.json");
    yesterday(&path, FINISHED);
    let mut before = JobRegistry::read_store(&path).unwrap();
    let recent = finished(helpers::now_ms(), "keep:recent");
    before.jobs.push(serde_json::from_value(recent).unwrap());
    fs::write(&path, serde_json::to_vec(&before).unwrap()).unwrap();
    drop(open(&path));
    assert_eq!(JobRegistry::read_store(&path).unwrap().jobs.len(), 1);
    let after = open(&path).list().unwrap();
    assert_eq!(after.len(), before.jobs.len());
    for job in before.jobs { assert!(after.contains(&job)); }
}

#[test]
fn a_live_job_update_does_not_rewrite_finished_history() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    yesterday(&path, FINISHED);
    let registry = open(&path);
    let live = registry.start("workflow", "live", None).unwrap();
    registry.update(&live.id, |job| job.progress = 1).unwrap();
    let rewritten = fs::metadata(&path).unwrap().len();
    assert!(rewritten < 10_000, "one update rewrites {rewritten} bytes");
    assert_eq!(registry.live().unwrap().len(), 1);
}

/// server-100, 26.12: 195 runs finished within the last hour were 3.0 of the
/// 3.6 MB that every change of a live job wrote again.
#[test]
fn runs_finished_minutes_ago_are_not_rewritten_with_a_live_job() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let now = helpers::now_ms();
    // One run ends every 18 seconds, the last one just now.
    let jobs: Vec<_> = (0..195u64).map(|n| finished(now - n * 18_000, &format!("cron:{n}"))).collect();
    fs::write(&path, serde_json::to_vec(&serde_json::json!({"jobs": jobs})).unwrap()).unwrap();
    let before = fs::metadata(&path).unwrap().len();
    let registry = open(&path);
    let live = registry.start("workflow", "live", None).unwrap();
    registry.update(&live.id, |job| job.progress = 1).unwrap();
    let rewritten = fs::metadata(&path).unwrap().len();
    assert!(rewritten * 10 < before, "one update rewrites {rewritten} of {before} bytes");
    assert_eq!(registry.list().unwrap().len(), 196);
}

#[test]
fn finished_history_stays_readable_and_keeps_its_request_keys() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    yesterday(&path, FINISHED);
    let registry = open(&path);
    let live = registry.start("workflow", "live", None).unwrap();
    // This registry and one opened later read the same history.
    for registry in [&registry, &open(&path)] {
        let all = registry.list().unwrap();
        assert_eq!(all.len(), FINISHED + 1);
        assert_eq!(all[0].request_key, "cron:0");
        assert_eq!(all[FINISHED].id, live.id);
        let old = registry.get(&all[7].id).unwrap().unwrap();
        assert_eq!(old, all[7]);
        let (again, created) = registry.start_new("workflow", "cron:7", None).unwrap();
        assert!(!created, "a finished request key must not run twice");
        assert_eq!(again, old);
        assert_eq!(registry.find("workflow", "cron:7").unwrap(), Some(old.clone()));
        assert_eq!(JobRegistry::read_job(&path, &old.id).unwrap(), Some(old.clone()));
        // A finished job is not changed by a late update.
        assert_eq!(registry.update(&old.id, |job| job.progress = 3).unwrap(), Some(old));
    }
}

#[test]
fn an_archived_job_can_be_reopened_and_its_new_state_wins() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    yesterday(&path, FINISHED);
    let registry = open(&path);
    registry.start("workflow", "live", None).unwrap();
    let id = registry.list().unwrap()[3].id.clone();
    registry.reopen(&id, |job| job.state = JobState::Waiting).unwrap();
    assert_eq!(registry.get(&id).unwrap().unwrap().state, JobState::Waiting);
    let all = registry.list().unwrap();
    assert_eq!(all.len(), FINISHED + 1);
    assert_eq!(all.iter().filter(|job| job.id == id).count(), 1);
    assert_eq!(all.iter().find(|job| job.id == id).unwrap().state, JobState::Waiting);
}

#[test]
fn jobs_the_owner_still_consults_and_small_histories_stay_in_the_store() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let at = helpers::now_ms() - DAY_MS;
    let jobs: Vec<_> = (0..FINISHED).map(|n| finished(at, &format!("keep:{n}"))).collect();
    fs::write(&path, serde_json::to_vec(&serde_json::json!({"jobs": jobs})).unwrap()).unwrap();
    let registry = open(&path);
    registry.start("workflow", "live", None).unwrap();
    assert_eq!(registry.live().unwrap().len(), FINISHED + 1);
    assert_eq!(fs::read_dir(directory.path()).unwrap().filter(|entry| {
        entry.as_ref().unwrap().file_name().to_string_lossy().ends_with("history.jsonl")
    }).count(), 0);
}

#[test]
fn a_torn_history_line_loses_nothing_else() {
    use std::io::Write;
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    yesterday(&path, FINISHED);
    let registry = open(&path);
    registry.start("workflow", "live", None).unwrap();
    let history = path.with_extension("history.jsonl");
    // The owner died in the middle of an append.
    fs::OpenOptions::new().append(true).open(&history).unwrap().write_all(b"{\"id\":\"job-to").unwrap();
    assert_eq!(open(&path).list().unwrap().len(), FINISHED + 1);
    let mut store: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let at = helpers::now_ms() - DAY_MS;
    store["jobs"].as_array_mut().unwrap().extend((0..FINISHED).map(|n| finished(at, &format!("late:{n}"))));
    fs::write(&path, serde_json::to_vec(&store).unwrap()).unwrap();
    let registry = open(&path);
    registry.start("workflow", "live-2", None).unwrap();
    assert_eq!(registry.live().unwrap().len(), 2);
    assert_eq!(registry.list().unwrap().len(), 2 * FINISHED + 2);
}

#[test]
fn a_selection_of_the_history_is_the_same_part_of_the_list() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    yesterday(&path, FINISHED);
    let registry = open(&path);
    registry.start("workflow", "cron:live", None).unwrap();
    registry.start("workflow", "other", None).unwrap();
    // One record of another shape does not hide the others.
    let history = path.with_extension("history.jsonl");
    let foreign = b"{\"id\":\"job-x\",\"request_key\":\"cron:x\"}\n";
    std::io::Write::write_all(&mut fs::OpenOptions::new().append(true).open(&history).unwrap(), foreign).unwrap();
    let expected: Vec<_> = registry.list().unwrap().into_iter().filter(|job| job.request_key.starts_with("cron:")).collect();
    assert_eq!(expected.len(), FINISHED + 1);
    assert_eq!(registry.list_keyed(|key| key.starts_with("cron:")).unwrap(), expected);
    // A history that cannot be read is an error, not a shorter answer.
    fs::remove_file(&history).unwrap();
    fs::create_dir(&history).unwrap();
    assert!(registry.list_keyed(|key| key.starts_with("cron:")).is_err());
}

#[test]
fn the_newest_jobs_are_the_head_of_the_sorted_list() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    yesterday(&path, FINISHED);
    let registry = open(&path);
    registry.start("workflow", "live", None).unwrap();
    // A reopened run is in both files: the live record counts, once.
    let again = registry.find("workflow", "cron:299").unwrap().unwrap().id;
    registry.reopen(&again, |job| job.state = JobState::Waiting).unwrap();
    let odd = |job: &JobRecord| !job.request_key.ends_with('8');
    for by in [Newest::Created, Newest::Updated] {
        let mut expected: Vec<_> = registry.list().unwrap().into_iter().filter(odd).collect();
        expected.sort_by_key(|job| std::cmp::Reverse(by.of(job.created_at_ms, job.updated_at_ms)));
        for limit in [0, 1, 5, FINISHED * 2] {
            let head: Vec<_> = expected.iter().take(limit).cloned().collect();
            assert_eq!(registry.newest(by, limit, odd).unwrap(), head, "{by:?} {limit}");
        }
    }
}

/// server-100, 31.12: every look for waiting runs read all finished runs from
/// disk (26 s median) and ran into the owner's read deadline.
#[test]
fn a_listing_of_waiting_runs_does_not_read_the_finished_history() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    yesterday(&path, FINISHED);
    let registry = open(&path);
    registry.start("workflow", "live", None).unwrap();
    for (state, read) in [(Some("waiting"), 1), (Some("running"), 1), (Some("completed"), FINISHED + 1), (None, FINISHED + 1)] {
        let seen = std::cell::Cell::new(0);
        registry
            .newest_in_time(Newest::Updated, 500, |_, _| true, may_be_archived(state), Default::default(), |_| {
                seen.set(seen.get() + 1);
                true
            })
            .unwrap();
        assert_eq!(seen.get(), read, "{state:?}");
    }
}

/// server-100, 01.01: a listing of failed runs read and parsed all 14,000 runs
/// of a 2.7 GB history to find the few, at 300 MB/s without end.
#[test]
fn a_listing_by_state_or_workflow_reads_only_the_runs_filed_under_it() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    yesterday(&path, FINISHED);
    let mut store = JobRegistry::read_store(&path).unwrap();
    let mut failed = finished(helpers::now_ms() - DAY_MS, "cron:failed");
    failed["state"] = "failed".into();
    failed["metadata"] = serde_json::json!({"workflow": "rare"});
    store.jobs.push(serde_json::from_value(failed).unwrap());
    fs::write(&path, serde_json::to_vec(&store).unwrap()).unwrap();
    let registry = open(&path);
    registry.start("workflow", "live", None).unwrap();
    for (listed, expected) in [
        (Listed { workflow: None, state: Some("failed") }, 1),
        (Listed { workflow: Some("rare"), state: None }, 1),
        (Listed { workflow: Some("none-such"), state: None }, 0),
    ] {
        let read = std::cell::Cell::new(0);
        let runs = registry
            .newest_in_time(Newest::Updated, 100, |_, _| true, true, listed, |job| {
                read.set(read.get() + usize::from(job.state.terminal()));
                job.state.terminal() && listed.state.is_none_or(|_| job.state == JobState::Failed)
                    && listed.workflow.is_none_or(|name| job.metadata.as_ref().is_some_and(|m| m["workflow"] == name))
            })
            .unwrap();
        assert_eq!(runs.len(), expected, "{listed:?}");
        assert_eq!(read.get(), expected, "read of the history for {listed:?}");
    }
}
