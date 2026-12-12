#![cfg(target_os = "linux")]
//! Small native-process cases. The installed marker CLI is exercised separately
//! by the private public-route acceptance gate; this fixture can fail its ACK.
use herder::{
    application::process_bindings::ProcessHooks,
    process::{
        CompletionReason, ExecutionHooks, ExecutionSnapshot, ExecutionState, ExecutionStore,
        ProcessObservation, StartRequest, WorkerBackend, WorkerOutcome, observe_process,
        run_worker_with_hooks,
        scratch::{
            DirectoryIdentity, ScratchCleanup, ScratchCleanupState, ScratchPolicy, ScratchRequest,
        },
    },
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    sync::{Arc, Barrier, Mutex},
    thread,
    time::{Duration, Instant},
};

const MARKER: &str = r#"import argparse,datetime,fcntl,json,os,pathlib,sys,tempfile
os.umask(0o077)
p=argparse.ArgumentParser();p.add_argument('mode');p.add_argument('directory');p.add_argument('--root');p.add_argument('--owner');p.add_argument('--hours',type=float);p.add_argument('--reproducible',action='store_true');a=p.parse_args()
if pathlib.Path(__file__).with_name('marker-fail').exists(): sys.exit(9)
root=pathlib.Path(a.root);d=pathlib.Path(a.directory);assert d.parent==root and d.resolve()==d
fd=os.open(d/'.cleanup.lock',os.O_RDWR|os.O_NOFOLLOW);fcntl.flock(fd,fcntl.LOCK_EX|fcntl.LOCK_NB)
record={'version':1,'owner':a.owner,'state':'finished','reproducible':True,'delete_after':(datetime.datetime.now(datetime.timezone.utc)+datetime.timedelta(hours=a.hours)).isoformat()}
with tempfile.NamedTemporaryFile(mode='w',dir=d,delete=False) as f:
 json.dump(record,f);f.flush();os.fsync(f.fileno());temp=f.name
os.replace(temp,d/'.cleanup.json');os.close(fd);print(json.dumps(record))
"#;

struct Fixture {
    _temp: tempfile::TempDir,
    root: PathBuf,
    store: ExecutionStore,
    policy: ScratchPolicy,
    executions: Mutex<Vec<String>>,
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
fn private_dir(path: &Path) {
    fs::create_dir_all(path).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o700)).unwrap();
}
impl Fixture {
    fn new() -> Self {
        let temp = tempfile::Builder::new()
            .prefix("herder-scratch-native-")
            .tempdir()
            .unwrap();
        let root = temp.path().canonicalize().unwrap();
        let store = ExecutionStore::open(root.join("executions"), "scratch-test-node").unwrap();
        let scratch = root.join(".tmp/expiring");
        private_dir(&scratch);
        let marker_program = root.join("marker.py");
        fs::write(&marker_program, MARKER).unwrap();
        fs::set_permissions(&marker_program, fs::Permissions::from_mode(0o600)).unwrap();
        let policy = ScratchPolicy {
            version: 1,
            policy_ref: "fixture-scratch".into(),
            execution_store: DirectoryIdentity::capture(store.root()).unwrap(),
            scratch_root: DirectoryIdentity::capture(&scratch).unwrap(),
            minimum_available_bytes: 0,
            max_task_bytes: 1024,
            max_reserved_bytes: 1024,
            retention_hours: 24,
            marker_program,
            marker_sha256: hex(&Sha256::digest(MARKER.as_bytes())),
        };
        store.install_scratch_policy(&policy).unwrap();
        Self {
            _temp: temp,
            root,
            store,
            policy,
            executions: Mutex::new(Vec::new()),
        }
    }
    fn prepare(&self, key: &str, script: &str) -> String {
        let record = self
            .store
            .prepare_start(StartRequest {
                io: None,
                principal_ref: "scratch-qa".into(),
                session_ref: self.root.display().to_string(),
                request_key: key.into(),
                argv: vec![
                    "/bin/sh".into(),
                    "-c".into(),
                    script.into(),
                    "fixture".into(),
                    self.root.display().to_string(),
                ],
                cwd: self.root.clone(),
                deadline_unix_ms: Some(herder::process::unix_millis().unwrap() + 15_000),
                stop_grace_ms: 100,
                scratch: Some(ScratchRequest {
                    policy_ref: self.policy.policy_ref.clone(),
                    peak_bytes: 1024,
                }),
            })
            .unwrap();
        self.executions
            .lock()
            .unwrap()
            .push(record.execution_ref.clone());
        record.execution_ref
    }
    fn launch(&self, execution: &str) {
        self.store
            .launch_prepared_with_backend(
                execution,
                Path::new(env!("CARGO_BIN_EXE_herder_process_worker")),
                WorkerBackend::Direct,
            )
            .unwrap();
    }
    fn until(
        &self,
        execution: &str,
        predicate: impl Fn(&ExecutionSnapshot) -> bool,
    ) -> ExecutionSnapshot {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let snapshot = self.store.reconcile(execution).unwrap();
            if predicate(&snapshot) {
                return snapshot;
            }
            assert!(
                Instant::now() < deadline,
                "native execution did not settle: {snapshot:?}; supervisor={}",
                fs::read_to_string(
                    self.store
                        .execution_directory(execution)
                        .unwrap()
                        .join("supervisor.log")
                )
                .unwrap_or_default()
            );
            thread::sleep(Duration::from_millis(25));
        }
    }
    fn finalized(&self, execution: &str) -> ExecutionSnapshot {
        self.until(execution, |s| {
            s.record.receipt.is_some() && !s.record.finalization_pending && !s.worker_lock_held
        })
    }
    fn scratch(&self, execution: &str) -> PathBuf {
        self.policy
            .scratch_root
            .path
            .join(herder::process::scratch_policy::allocation_basename(execution).unwrap())
    }
    fn cleanup(&self, execution: &str) -> ScratchCleanup {
        serde_json::from_slice(
            &fs::read(
                self.store
                    .execution_directory(execution)
                    .unwrap()
                    .join("scratch-cleanup.json"),
            )
            .unwrap(),
        )
        .unwrap()
    }
    fn finalize_without_command(&self, execution: &str) {
        let record = self.store.status(execution).unwrap().record;
        let mut hooks = ProcessHooks::new(&self.store, execution, &record.principal_ref).unwrap();
        hooks
            .terminal(&record, record.receipt.as_ref().unwrap())
            .unwrap();
        self.store
            .acknowledge_finalization(execution, record.receipt.as_ref().unwrap())
            .unwrap();
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let executions = self.executions.lock().unwrap().clone();
        for execution in &executions {
            let _ = self.store.cancel(execution);
        }
        let until = Instant::now() + Duration::from_secs(2);
        while Instant::now() < until
            && executions
                .iter()
                .any(|e| self.store.status(e).is_ok_and(|s| s.worker_lock_held))
        {
            thread::sleep(Duration::from_millis(25));
        }
        for execution in &executions {
            if let Ok(snapshot) = self.store.status(execution) {
                if let Some(process) = snapshot.record.process
                    && observe_process(&process) == ProcessObservation::Alive
                    && unsafe { libc::getpgid(process.pid as i32) } == process.pid as i32
                {
                    unsafe {
                        libc::kill(-(process.pid as i32), libc::SIGKILL);
                    }
                }
                if let Some(worker) = snapshot.record.worker
                    && observe_process(&worker) == ProcessObservation::Alive
                {
                    unsafe {
                        libc::kill(worker.pid as i32, libc::SIGKILL);
                    }
                }
            }
        }
    }
}

#[test]
fn competing_native_workers_admit_only_one_full_peak() {
    let f = Fixture::new();
    let script = "printf run >> \"$1/runs\"; while [ ! -e \"$1/release\" ]; do sleep 0.05; done";
    let first = f.prepare("competing-a", script);
    let second = f.prepare("competing-b", script);
    let barrier = Arc::new(Barrier::new(2));
    thread::scope(|scope| {
        for execution in [&first, &second] {
            let barrier = barrier.clone();
            let f = &f;
            scope.spawn(move || {
                barrier.wait();
                f.launch(execution);
            });
        }
    });
    let a = f.until(&first, |s| {
        s.record.state == ExecutionState::Running || s.record.receipt.is_some()
    });
    let b = f.until(&second, |s| {
        s.record.state == ExecutionState::Running || s.record.receipt.is_some()
    });
    let denied = [a, b]
        .into_iter()
        .filter(|s| {
            s.record
                .receipt
                .as_ref()
                .is_some_and(|r| r.reason == CompletionReason::StorageDenied)
        })
        .count();
    assert_eq!(denied, 1);
    assert_eq!(
        [&first, &second]
            .into_iter()
            .filter(|e| f.store.scratch_allocation(e).unwrap().is_some())
            .count(),
        1
    );
    fs::write(f.root.join("release"), "done").unwrap();
    f.finalized(&first);
    f.finalized(&second);
    assert_eq!(fs::read_to_string(f.root.join("runs")).unwrap(), "run");
}

#[test]
fn root_exit_does_not_mark_a_still_running_child() {
    let f = Fixture::new();
    let execution = f.prepare("child", "printf retained; (while [ ! -e \"$1/release\" ]; do sleep 0.05; done; printf child > \"$1/child\") & exit 0");
    f.launch(&execution);
    let live_child = f.until(&execution, |s| {
        s.record.root_exit.is_some() && s.record.receipt.is_none()
    });
    assert!(live_child.worker_lock_held);
    assert!(!f.scratch(&execution).join(".cleanup.json").exists());
    fs::write(f.root.join("release"), "done").unwrap();
    let result = f.finalized(&execution);
    let receipt = result.record.receipt.unwrap();
    assert!(receipt.succeeded());
    assert_eq!(fs::read_to_string(receipt.stdout_path).unwrap(), "retained");
    assert_eq!(fs::read_to_string(f.root.join("child")).unwrap(), "child");
    assert!(f.scratch(&execution).join(".cleanup.json").exists());
    assert_eq!(f.cleanup(&execution).state, ScratchCleanupState::Marked);
}

#[test]
fn interrupted_unknown_keeps_reservation_and_never_replays() {
    let f = Fixture::new();
    let execution = f.prepare(
        "unknown",
        "printf once >> \"$1/runs\"; while [ ! -e \"$1/release\" ]; do sleep 0.05; done",
    );
    f.launch(&execution);
    let running = f.until(&execution, |s| {
        s.record.state == ExecutionState::Running && f.root.join("runs").exists()
    });
    let worker = running.record.worker.unwrap();
    assert_eq!(observe_process(&worker), ProcessObservation::Alive);
    assert_eq!(unsafe { libc::kill(worker.pid as i32, libc::SIGKILL) }, 0);
    let unknown = f.until(&execution, |s| {
        !s.worker_lock_held && s.record.state == ExecutionState::Unknown
    });
    assert!(unknown.record.receipt.is_none());
    let mut hooks = ProcessHooks::new(&f.store, &execution, "scratch-qa").unwrap();
    assert_eq!(
        run_worker_with_hooks(&f.store, &execution, &mut hooks).unwrap(),
        WorkerOutcome::NoReplayUnknown
    );
    let another = f.prepare("blocked-by-unknown", "printf forbidden >> \"$1/runs\"");
    f.launch(&another);
    assert_eq!(
        f.finalized(&another).record.receipt.unwrap().reason,
        CompletionReason::StorageDenied
    );
    assert_eq!(fs::read_to_string(f.root.join("runs")).unwrap(), "once");
    assert!(!f.scratch(&execution).join(".cleanup.json").exists());
    fs::write(f.root.join("release"), "done").unwrap();
}

#[test]
fn finalizer_failure_and_lost_ack_retry_never_replay_or_extend_marker() {
    let f = Fixture::new();
    fs::write(f.root.join("marker-fail"), "fail once").unwrap();
    let execution = f.prepare("retry", "printf once >> \"$1/runs\"; printf retained");
    f.launch(&execution);
    let pending = f.until(&execution, |s| {
        s.record.receipt.is_some() && s.record.finalization_pending && !s.worker_lock_held
    });
    let dir = f.store.execution_directory(&execution).unwrap();
    let receipt_bytes = fs::read(dir.join("receipt.json")).unwrap();
    assert!(pending.record.receipt.unwrap().succeeded());
    assert_eq!(f.cleanup(&execution).state, ScratchCleanupState::Pending);
    fs::remove_file(f.root.join("marker-fail")).unwrap();
    f.finalize_without_command(&execution);
    let marker_bytes = fs::read(f.scratch(&execution).join(".cleanup.json")).unwrap();
    // Reconstruct the genuine crash boundary: marker durable, Pending attempt
    // durable, acknowledgement lost. The immutable execution receipt is intact.
    let mut cleanup = f.cleanup(&execution);
    cleanup.state = ScratchCleanupState::Pending;
    cleanup.marker_sha256 = None;
    fs::write(
        dir.join("scratch-cleanup.json"),
        serde_json::to_vec(&cleanup).unwrap(),
    )
    .unwrap();
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(dir.join("record.json")).unwrap()).unwrap();
    record["finalization_pending"] = serde_json::Value::Bool(true);
    fs::write(
        dir.join("record.json"),
        serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let mut hooks = ProcessHooks::new(&f.store, &execution, "scratch-qa").unwrap();
    assert_eq!(
        run_worker_with_hooks(&f.store, &execution, &mut hooks).unwrap(),
        WorkerOutcome::Completed
    );
    assert_eq!(fs::read(dir.join("receipt.json")).unwrap(), receipt_bytes);
    assert_eq!(
        fs::read(f.scratch(&execution).join(".cleanup.json")).unwrap(),
        marker_bytes
    );
    assert_eq!(fs::read_to_string(f.root.join("runs")).unwrap(), "once");
    assert!(
        !f.store
            .status(&execution)
            .unwrap()
            .record
            .finalization_pending
    );
}

#[test]
fn a_marker_created_before_the_finalizer_intent_is_not_adopted() {
    let f = Fixture::new();
    let execution = f.prepare("stale-marker", "printf stale > \"$HERDER_SCRATCH_DIR/.cleanup.json\"; chmod 600 \"$HERDER_SCRATCH_DIR/.cleanup.json\"");
    f.launch(&execution);
    f.until(&execution, |s| {
        s.record.receipt.is_some() && s.record.finalization_pending && !s.worker_lock_held
    });
    let dir = f.store.execution_directory(&execution).unwrap();
    let receipt_bytes = fs::read(dir.join("receipt.json")).unwrap();
    let receipt: herder::process::CompletionReceipt =
        serde_json::from_slice(&receipt_bytes).unwrap();
    // Even an otherwise valid marker with this exact completion hash cannot be
    // adopted when no durable marker-attempt intent preceded it.
    let marker = serde_json::json!({"version":1,"owner":format!("{}:{}", execution, hex(&Sha256::digest(serde_json::to_vec(&receipt).unwrap()))),"state":"finished","reproducible":true,"delete_after":"2026-01-01T00:00:00Z"});
    fs::write(
        f.scratch(&execution).join(".cleanup.json"),
        serde_json::to_vec(&marker).unwrap(),
    )
    .unwrap();
    let record = f.store.status(&execution).unwrap().record;
    let mut hooks = ProcessHooks::new(&f.store, &execution, "scratch-qa").unwrap();
    assert!(
        hooks
            .terminal(&record, record.receipt.as_ref().unwrap())
            .is_err()
    );
    assert_eq!(f.cleanup(&execution).state, ScratchCleanupState::Pending);
    assert!(f.cleanup(&execution).marker_attempt.is_none());
    assert_eq!(fs::read(dir.join("receipt.json")).unwrap(), receipt_bytes);
}

#[test]
fn policy_enrollment_rejects_another_store_and_replaced_root() {
    let f = Fixture::new();
    let other = ExecutionStore::open(f.root.join("other-store"), "scratch-test-node").unwrap();
    assert!(other.install_scratch_policy(&f.policy).is_err());
    fs::rename(&f.policy.scratch_root.path, f.root.join("old-root")).unwrap();
    private_dir(&f.policy.scratch_root.path);
    let execution = f.prepare("replaced-root", "printf forbidden > \"$1/runs\"");
    f.launch(&execution);
    assert_eq!(
        f.finalized(&execution).record.receipt.unwrap().reason,
        CompletionReason::StorageDenied
    );
    assert!(!f.root.join("runs").exists());
}

#[test]
fn compact_directory_collision_never_adopts_or_empties_an_existing_path() {
    let f = Fixture::new();
    let execution = f.prepare("directory-collision", "printf forbidden > \"$1/runs\"");
    let path = f.scratch(&execution);
    private_dir(&path);
    fs::write(path.join("foreign"), "keep exactly").unwrap();
    f.launch(&execution);
    let stopped = f.finalized(&execution);
    assert_eq!(
        stopped.record.receipt.unwrap().reason,
        CompletionReason::StorageDenied
    );
    assert!(f.store.scratch_allocation(&execution).unwrap().is_none());
    assert!(!f.root.join("runs").exists());
    assert!(!path.join(".cleanup.json").exists());
    assert_eq!(
        fs::read_to_string(path.join("foreign")).unwrap(),
        "keep exactly"
    );
}
