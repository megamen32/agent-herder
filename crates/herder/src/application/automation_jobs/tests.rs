use super::*;
use std::fs;

#[test]
fn workflow_open_sweeps_only_unreferenced_records() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.workflow-jobs.json");
    let registry = JobRegistry::open(&path).unwrap();
    let job = registry.start("workflow", "live", None).unwrap();
    let orphan = path.with_extension(format!("run-{}", "0".repeat(64)));
    fs::write(&orphan, []).unwrap();
    let other = JobRegistry::open(&path).unwrap();
    assert!(!orphan.exists());
    assert_eq!(JobRegistry::read_store(&other.path).unwrap().jobs[0].id, job.id);
}

#[test]
fn workflow_sync_keeps_a_digest_republished_during_the_wait() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.workflow-jobs.json");
    let registry = JobRegistry::open(&path).unwrap();
    let job = registry.start("workflow", "restored", None).unwrap();
    let original = JobRegistry::read_store(&path).unwrap();
    let other = JobRegistry::open(&path).unwrap();
    *registry.on_sync.lock().unwrap() = Some(Box::new(move || {
        let (guard, _) = other.load().unwrap();
        other.persist(guard, &original, false).unwrap();
    }));
    registry.cancel(&job.id).unwrap();
    assert_eq!(*JobRegistry::read_store(&path).unwrap().jobs[0], job);
}

#[test]
fn wf1729_truncated() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.workflow-jobs.json");
    let registry = JobRegistry::open(&path).unwrap();
    let bad = registry.start("workflow", "bad", None).unwrap();
    let good = registry.start("workflow", "good", None).unwrap();
    drop(registry);
    let digest = super::helpers::hex_digest(&serde_json::to_vec(&bad).unwrap());
    fs::write(path.with_extension(format!("run-{digest}")), []).unwrap();
    let registry = JobRegistry::open(path).unwrap();
    assert!(registry.get(&good.id).unwrap().is_some());
    assert!(registry.get(&bad.id).unwrap().is_none());
}

#[test]
fn wf1729_bounded() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("state.workflow-jobs.json");
    let registry = JobRegistry::open(path).unwrap();
    let job = registry.start("workflow", "progress", None).unwrap();
    for progress in 1..=50 {
        registry.update(&job.id, |job| job.progress = progress).unwrap();
    }
    let count = || fs::read_dir(dir.path()).unwrap().flatten().filter(|e| e.file_name().to_string_lossy().starts_with("state.workflow-jobs.run-")).count();
    let before = count();
    registry.cancel(&job.id).unwrap();
    assert!(before <= 2 && count() == 1, "before {before}, after {}", count());
}

#[test]
fn unchanged_observation_shares_the_record() {
    let directory = tempfile::tempdir().unwrap();
    let jobs = JobRegistry::open(directory.path().join("jobs.json")).unwrap();
    let job = jobs.start("workflow", "pending", None).unwrap();
    let live = jobs.live().unwrap();
    let observed = jobs.update_shared(&job.id, |record| {
        assert!(std::sync::Arc::ptr_eq(record, &live[0]));
    }).unwrap().unwrap();
    assert!(std::sync::Arc::ptr_eq(&observed, &live[0]));
}

#[test]
fn second_client_observes_running_job() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let owner = JobRegistry::open(&path).unwrap();
    let job = owner.start("session-convert", "peer-read", None).unwrap();
    owner
        .update(&job.id, |job| job.state = JobState::Running)
        .unwrap();
    let peer = JobRegistry::open(path).unwrap();
    let observed = peer.get(&job.id).unwrap().unwrap().state;
    assert_eq!(observed, JobState::Running);
}

#[test]
fn restart_marks_non_terminal_job_interrupted_and_keeps_terminal_receipt() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let registry = JobRegistry::open(&path).unwrap();
    let job = registry
        .start("session-convert", "same-key", Some("session".into()))
        .unwrap();
    registry
        .update(&job.id, |job| {
            job.state = JobState::Completed;
            job.progress = 100;
            job.result = Some(serde_json::json!({"complete": true}));
        })
        .unwrap();
    let pending = registry.start("browser-wake", "pending", None).unwrap();
    drop(registry);
    let reopened = JobRegistry::open(&path).unwrap();
    assert_eq!(
        reopened
            .start("session-convert", "same-key", None)
            .unwrap()
            .state,
        JobState::Completed
    );
    assert_eq!(
        reopened.get(&pending.id).unwrap().unwrap().state,
        JobState::Interrupted
    );
}

#[test]
fn restart_does_not_make_a_cancel_requested_job_resumable() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let registry = JobRegistry::open(&path).unwrap();
    let job = registry
        .start("workflow", "stop-before-restart", None)
        .unwrap();
    assert_eq!(
        registry.cancel(&job.id).unwrap().unwrap().state,
        JobState::Cancelling
    );
    drop(registry);

    let registry = JobRegistry::open(&path).unwrap();
    assert_eq!(
        registry.get(&job.id).unwrap().unwrap().state,
        JobState::Cancelling
    );
    assert_eq!(
        registry.resume_interrupted(&job.id).unwrap().unwrap().state,
        JobState::Cancelling
    );
}

#[test]
fn interrupted_job_can_be_reopened_without_reopening_other_terminal_states() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let registry = JobRegistry::open(&path).unwrap();
    let job = registry.start("workflow", "resume", None).unwrap();
    drop(registry);
    let registry = JobRegistry::open(&path).unwrap();
    assert_eq!(
        registry.resume_interrupted(&job.id).unwrap().unwrap().state,
        JobState::Waiting
    );
    registry
        .update(&job.id, |job| job.state = JobState::Completed)
        .unwrap();
    assert_eq!(
        registry.resume_interrupted(&job.id).unwrap().unwrap().state,
        JobState::Completed
    );
}

#[test]
fn native_exec_durable_cancellation_requires_process_receipt_after_restart() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let registry = JobRegistry::open(&path).unwrap();
    let job = registry.start("workflow", "native-stop", None).unwrap();
    registry.cancel(&job.id).unwrap();
    drop(registry);
    let reopened = JobRegistry::open_with_queued(&path, |job| job.kind == "workflow").unwrap();
    assert_eq!(
        reopened.get(&job.id).unwrap().unwrap().state,
        JobState::Cancelling,
        "a durable process supervisor must confirm tree completion before cancellation is terminal"
    );
}

#[test]
fn native_exec_terminal_intent_survives_restart_but_explicit_cancel_wins() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let registry = JobRegistry::open(&path).unwrap();
    let job = registry
        .start("workflow", "native-finishing", None)
        .unwrap();
    registry
        .update(&job.id, |job| {
            job.state = JobState::Cancelling;
            job.metadata = Some(serde_json::json!({"native_exec_protocol":1,
            "native_finalization":{"state":"completed","result":"winner"}}));
        })
        .unwrap();
    drop(registry);
    let registry = JobRegistry::open_with_queued(&path, |job| {
        job.metadata
            .as_ref()
            .is_some_and(|metadata| metadata["native_exec_protocol"] == 1)
    })
    .unwrap();
    let saved = registry.get(&job.id).unwrap().unwrap();
    assert_eq!(saved.state, JobState::Cancelling);
    assert_eq!(
        saved.metadata.as_ref().unwrap()["native_finalization"]["result"],
        "winner"
    );
    let stopped = registry.cancel(&job.id).unwrap().unwrap();
    assert_eq!(stopped.state, JobState::Cancelling);
    assert!(
        stopped
            .metadata
            .as_ref()
            .unwrap()
            .get("native_finalization")
            .is_none(),
        "an explicit STOP must override automatic finalization's result"
    );
}

#[test]
fn reopened_job_reacquires_its_owner_lock() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let registry = JobRegistry::open(&path).unwrap();
    let job = registry.start("workflow", "resume-lock", None).unwrap();
    registry
        .update(&job.id, |job| job.state = JobState::Failed)
        .unwrap();
    registry
        .reopen(&job.id, |job| job.state = JobState::Waiting)
        .unwrap();
    let observer = JobRegistry::open(&path).unwrap();
    assert_eq!(
        observer.get(&job.id).unwrap().unwrap().state,
        JobState::Waiting
    );
}

#[test]
fn reopen_releases_a_new_owner_lock_when_persist_fails() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let registry = JobRegistry::open(&path).unwrap();
    let job = registry.start("workflow", "resume-error", None).unwrap();
    registry
        .update(&job.id, |job| job.state = JobState::Failed)
        .unwrap();
    fs::create_dir(path.with_extension("tmp")).unwrap();
    assert!(
        registry
            .reopen(&job.id, |job| job.state = JobState::Waiting)
            .is_err()
    );
    fs::remove_dir(path.with_extension("tmp")).unwrap();
    let observer = JobRegistry::open(&path).unwrap();
    observer
        .reopen(&job.id, |job| job.state = JobState::Waiting)
        .unwrap();
}

#[cfg(unix)]
#[test]
fn review_stop_post_rename_sync_failure_reports_unknown_effect() {
    let directory = tempfile::tempdir().unwrap();
    let registry = JobRegistry::open(directory.path().join("jobs.json")).unwrap();
    let job = registry.start("workflow", "stop-publication-failure", None).unwrap();
    registry.fail_next_directory_sync();
    let error = registry.cancel(&job.id).unwrap_err();
    assert!(publication_unconfirmed(&error));
    assert_eq!(registry.get(&job.id).unwrap().unwrap().state, JobState::Cancelling);
}

#[cfg(unix)]
#[test]
fn workflow_records_survive_unconfirmed_index_publication() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.workflow-jobs.json");
    let registry = JobRegistry::open(&path).unwrap();
    let job = registry.start("workflow", "retained-record", None).unwrap();
    let old_records: Vec<_> = fs::read_dir(directory.path()).unwrap()
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().contains(".run-"))
        .map(|entry| entry.path())
        .collect();

    registry.fail_next_directory_sync();
    assert!(registry.cancel(&job.id).is_err());
    assert!(old_records.iter().all(|record| record.exists()));
}

#[test]
fn native_job_publication_opens_directory_before_rename() {
    use std::os::unix::fs::PermissionsExt;
    if unsafe { libc::geteuid() } == 0 { return; }
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("jobs.json");
    let registry = JobRegistry::open(&path).unwrap();
    registry.start("workflow", "existing", None).unwrap();
    let before = fs::read(&path).unwrap();
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o300)).unwrap();
    let failed = registry.start("workflow", "not-published", None);
    fs::set_permissions(root.path(), fs::Permissions::from_mode(0o700)).unwrap();
    assert!(failed.is_err());
    assert_eq!(fs::read(path).unwrap(),before, "a directory-open failure must not publish Queued work");
}
