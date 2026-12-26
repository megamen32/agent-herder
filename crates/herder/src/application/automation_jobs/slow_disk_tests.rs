//! A saturated disk holds one `fsync` for minutes. Whoever saved the job waits
//! for it, everyone else must still read and change jobs.
use super::*;
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}, mpsc};

fn counted(registry: &JobRegistry) -> Arc<AtomicUsize> {
    let syncs = Arc::new(AtomicUsize::new(0));
    let seen = syncs.clone();
    *registry.on_sync.lock().unwrap() = Some(Box::new(move || { seen.fetch_add(1, Ordering::SeqCst); }));
    syncs
}

/// The store lock is looked at from inside the wait itself, so nothing here
/// depends on time.
#[test]
fn nobody_else_waits_for_the_disk_of_a_saved_job() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let registry = JobRegistry::open(&path).unwrap();
    let (tx, rx) = mpsc::channel();
    let lock = path.with_extension("lock");
    *registry.on_sync.lock().unwrap() = Some(Box::new(move || {
        let free = std::fs::File::open(&lock).unwrap().try_lock().is_ok();
        tx.send(free).unwrap();
    }));
    let job = registry.start("workflow", "slow", None).unwrap();
    assert!(registry.claim_workflow(&job.id, |_| true).unwrap());
    registry.update(&job.id, |job| job.result = Some(serde_json::json!({"journal": {}}))).unwrap();
    registry.cancel(&job.id).unwrap();
    let free: Vec<bool> = rx.try_iter().collect();
    assert_eq!(free, [true; 4], "a save waits for the disk, without the lock of the store");
    assert_eq!(registry.get(&job.id).unwrap().unwrap().state, JobState::Cancelling);
}

#[test]
fn a_progress_note_does_not_wait_for_the_disk() {
    let directory = tempfile::tempdir().unwrap();
    let registry = JobRegistry::open(directory.path().join("jobs.json")).unwrap();
    let job = registry.start("workflow", "progress", None).unwrap();
    let syncs = counted(&registry);
    registry.update(&job.id, |job| {
        job.progress = 40;
        job.status_message = Some("working".into());
        job.metadata = Some(serde_json::json!({"cpu_ms": 12, "cpu_limit_ms": 100}));
    }).unwrap();
    assert_eq!(syncs.load(Ordering::SeqCst), 0);
    assert_eq!(registry.get(&job.id).unwrap().unwrap().progress, 40);
    registry.update(&job.id, |job| job.state = JobState::Completed).unwrap();
    assert_eq!(syncs.load(Ordering::SeqCst), 1);
}

/// The store lock is free while a finished job reaches the disk, so somebody
/// may reopen it right then: the lease must belong to the reopened job.
#[test]
fn a_job_reopened_while_its_end_reaches_the_disk_keeps_its_owner() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let registry = Arc::new(JobRegistry::open(&path).unwrap());
    let job = registry.start("workflow", "again", None).unwrap();
    let (weak, id, once) = (Arc::downgrade(&registry), job.id.clone(), AtomicUsize::new(0));
    let (tx, rx) = mpsc::channel();
    *registry.on_sync.lock().unwrap() = Some(Box::new(move || {
        if once.fetch_add(1, Ordering::SeqCst) == 0 {
            let (registry, id) = (weak.upgrade().unwrap(), id.clone());
            tx.send(std::thread::spawn(move || registry.reopen(&id, |job| job.state = JobState::Waiting))).unwrap();
            // Its record is visible before it waits for the disk itself.
            let registry = weak.upgrade().unwrap();
            while registry.live().unwrap()[0].state != JobState::Waiting { std::thread::yield_now(); }
        }
    }));
    registry.update(&job.id, |job| job.state = JobState::Completed).unwrap();
    rx.recv().unwrap().join().unwrap().unwrap();
    let peer = JobRegistry::open(&path).unwrap();
    assert_eq!(peer.get(&job.id).unwrap().unwrap().state, JobState::Waiting, "a live owner is not taken over");
}

/// The owner answers its port from the same few threads that save jobs. With
/// one thread the other task runs only if the wait gives that thread away.
#[test]
fn a_wait_for_the_disk_does_not_take_a_thread_of_the_server() {
    let directory = tempfile::tempdir().unwrap();
    let registry = Arc::new(JobRegistry::open(directory.path().join("jobs.json")).unwrap());
    let (answer, answered) = mpsc::channel();
    let (served, seen) = mpsc::channel();
    *registry.on_sync.lock().unwrap() = Some(Box::new(move || {
        // The answer itself ends the wait; the limit only turns a hang into a failure.
        let _ = served.send(answered.recv_timeout(std::time::Duration::from_secs(60)).is_ok());
    }));
    let runtime = tokio::runtime::Builder::new_multi_thread().worker_threads(1).build().unwrap();
    runtime.block_on(async move {
        tokio::spawn(async move {
            tokio::spawn(async move { answer.send(()).unwrap() });
            registry.start("workflow", "slow", None).unwrap();
        }).await.unwrap();
    });
    assert!(seen.recv().unwrap(), "nothing else ran while the disk was slow");
}

/// A run stuck in `cancelling` recorded its 42 finished steps again on every
/// tick and rewrote the whole job file each time: 40 MB/s without an end.
#[test]
fn a_change_that_changes_nothing_is_not_written() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("jobs.json");
    let registry = JobRegistry::open(&path).unwrap();
    let job = registry.start("workflow", "stuck", None).unwrap();
    let saved = registry
        .update(&job.id, |job| job.result = Some(serde_json::json!({"dispatch": {"0:exec": {"status": "completed"}}})))
        .unwrap()
        .unwrap();
    let on_disk = || std::fs::File::open(&path).unwrap();
    // The open handle keeps the old file, so a rewrite cannot reuse its inode.
    let before = on_disk();
    let same = registry
        .update(&job.id, |job| job.result.as_mut().unwrap()["dispatch"]["0:exec"]["status"] = "completed".into())
        .unwrap()
        .unwrap();
    assert_eq!(same, saved);
    let inode = |file: &std::fs::File| std::os::unix::fs::MetadataExt::ino(&file.metadata().unwrap());
    assert_eq!(inode(&before), inode(&on_disk()), "the job file was rewritten");
    registry.update(&job.id, |job| job.progress = 1).unwrap();
    assert_ne!(inode(&before), inode(&on_disk()), "a real change must be written");
}
