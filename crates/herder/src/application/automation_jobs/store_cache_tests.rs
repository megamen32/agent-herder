use super::*;
use std::fs;

#[cfg(target_os = "linux")]
#[test]
fn one_step_does_not_write_thirty_other_large_runs() {
    fn written() -> u64 {
        fs::read_to_string("/proc/thread-self/io").unwrap().lines()
            .find_map(|line| line.strip_prefix("wchar: ")).unwrap().parse().unwrap()
    }
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("state.workflow-jobs.json");
    let jobs = registry(&path);
    for i in 0..30 {
        jobs.admit("workflow", i.to_string(), None, Some("x".repeat(65536).into()), |_| false).unwrap();
    }
    let id = jobs.start("workflow", "active", None).unwrap().id;
    let before = written();
    jobs.update(&id, |job| job.progress = 42).unwrap();
    let bytes = written() - before;
    eprintln!("one workflow step wrote {bytes} bytes");
    assert!(bytes < 65536, "one step wrote {bytes} bytes");
    assert_eq!(registry(&path).get(&id).unwrap().unwrap().progress, 42);
}

fn parses(registry: &JobRegistry) -> usize {
    registry.shared.store.lock().unwrap().parses
}

fn registry(path: &std::path::Path) -> JobRegistry {
    JobRegistry::open(path).unwrap()
}

#[test]
fn an_unchanged_store_is_parsed_once_and_own_changes_not_at_all() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    drop(registry(&path).start("workflow", "big", None).unwrap());
    let owner = registry(&path);
    let id = owner.live().unwrap()[0].id.clone();
    owner.resume_interrupted(&id).unwrap();
    let before = parses(&owner);
    for progress in 1..=20 {
        owner.update(&id, |job| job.progress = progress).unwrap();
        assert_eq!(owner.get(&id).unwrap().unwrap().progress, progress);
        assert_eq!(owner.live().unwrap().len(), 1);
    }
    assert_eq!(parses(&owner), before);
    let stored: serde_json::Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(stored["jobs"][0]["progress"], 20);
}

#[test]
fn owners_of_one_file_in_a_process_parse_it_once_together() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let (one, two) = (registry(&path), registry(&path));
    let id = one.start("workflow", "big", None).unwrap().id;
    let before = parses(&one);
    for progress in 1..=20 {
        one.update(&id, |job| job.progress = progress).unwrap();
        assert_eq!(two.get(&id).unwrap().unwrap().progress, progress);
        assert_eq!(JobRegistry::read_job(&path, &id).unwrap().unwrap().progress, progress);
    }
    assert_eq!((parses(&one), parses(&two)), (before, before));
    let elsewhere = registry(&directory.path().join("other.json"));
    assert!(elsewhere.live().unwrap().is_empty());
}

#[test]
fn a_change_by_another_process_is_seen_and_kept() {
    let directory = tempfile::tempdir().unwrap();
    for name in ["jobs.json", "state.workflow-jobs.json"] {
        check_independent_caches(directory.path().join(name));
    }
}

fn check_independent_caches(path: std::path::PathBuf) {
    let (one, mut two) = (registry(&path), registry(&path));
    two.shared = Default::default();
    let (first, second) = (one.start("a", "1", None).unwrap(), two.start("a", "2", None).unwrap());
    // Same length, right after each other: only the file itself is another one.
    for progress in 1..=9 {
        one.update(&first.id, |job| job.progress = progress).unwrap();
        two.update(&second.id, |job| job.progress = progress).unwrap();
        for reader in [&one, &two] {
            for id in [&first.id, &second.id] {
                assert_eq!(reader.get(id).unwrap().unwrap().progress, progress);
            }
        }
    }
}

#[test]
fn an_unpublished_change_is_not_seen_by_the_next_reader() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let owner = registry(&path);
    let job = owner.start("a", "1", None).unwrap();
    // The place of the temporary file is taken: the store cannot be replaced.
    let blocked = path.with_extension("tmp");
    fs::create_dir(&blocked).unwrap();
    owner.update(&job.id, |job| job.progress = 7).unwrap_err();
    assert_eq!(owner.get(&job.id).unwrap().unwrap().progress, 0);
    fs::remove_dir(blocked).unwrap();
    owner.update(&job.id, |job| job.progress = 8).unwrap();
    assert_eq!(registry(&path).get(&job.id).unwrap().unwrap().progress, 8);
    fs::remove_file(&path).unwrap();
    assert!(owner.live().unwrap().is_empty());
}

#[test]
fn a_kept_job_reads_as_the_one_in_the_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let owner = registry(&path);
    let id = owner.start("a", "1", None).unwrap().id;
    let null = || Some(serde_json::Value::Null);
    let cases = [
        (null(), null()),
        (Some(serde_json::json!({"a": null})), null()),
        (null(), Some(serde_json::json!([1.5, "x"]))),
        (None, None),
    ];
    for (result, metadata) in cases {
        owner.update(&id, |job| (job.result, job.metadata) = (result, metadata)).unwrap();
        let stored = JobRegistry::read_store(&path).unwrap().jobs.remove(0);
        assert_eq!(owner.get(&id).unwrap(), Some(JobRecord::clone(&stored)));
    }
}
