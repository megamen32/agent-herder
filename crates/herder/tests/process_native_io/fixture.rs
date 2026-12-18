use super::*;

pub(super) struct Fixture {
    pub(super) directory: tempfile::TempDir,
    pub(super) store: ExecutionStore,
}

impl Fixture {
    pub(super) fn new() -> Self {
        let directory =
            tempfile::tempdir_in(std::env::var_os("HOME").expect("protected test home")).unwrap();
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(directory.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let store =
            ExecutionStore::open(directory.path().join("executions"), "native-io-test").unwrap();
        Self { directory, store }
    }

    pub(super) fn request(
        &self,
        key: &str,
        argv: Vec<&str>,
        stdin: &str,
        cap: u64,
    ) -> StartRequest {
        // Deserializing here makes the initial RED an observable missing API,
        // rather than a test coupled to a new implementation's internals.
        serde_json::from_value(json!({
            "principal_ref": "native-io-owner", "session_ref": "workflow:isolated-run",
            "request_key": key, "argv": argv, "cwd": self.directory.path(),
            "deadline_unix_ms": unix_millis().unwrap() + 10_000, "stop_grace_ms": 100,
            "io": {
                "stdin": stdin, "env": {"VISIBLE": "значение"}, "max_output_bytes": cap,
                "expected_uid": unsafe { libc::geteuid() },
                "expected_gid": unsafe { libc::getegid() },
                "isolation": null, "spec_hash": "a".repeat(64)
            }
        }))
        .expect("native process request accepts explicit bounded IO")
    }

    pub(super) fn start(&self, request: StartRequest) -> String {
        let record = self.store.prepare_start(request).unwrap();
        self.store
            .launch_prepared_with_backend(
                &record.execution_ref,
                Path::new(env!("CARGO_BIN_EXE_herder_process_worker")),
                WorkerBackend::Direct,
            )
            .unwrap();
        record.execution_ref
    }

    pub(super) fn isolated_request(&self, key: &str, argv: Vec<&str>) -> StartRequest {
        let workspace = self.directory.path().join(key);
        fs::create_dir(&workspace).unwrap();
        fs::set_permissions(&workspace, fs::Permissions::from_mode(0o700)).unwrap();
        let bubblewrap = self.directory.path().join(format!("{key}-bwrap"));
        fs::copy("/usr/bin/bwrap", &bubblewrap).unwrap();
        let mut request = self.request(key, argv, "", 65536);
        request.cwd = workspace.clone();
        request.io.as_mut().unwrap().isolation =
            Some(herder::process::isolation::ProcessIsolation {
                bubblewrap,
                read_only: vec![],
                read_write: vec![workspace],
                deny_network: false,
            });
        request
    }

    pub(super) fn complete(&self, execution: &str) -> ExecutionSnapshot {
        let deadline = Instant::now() + Duration::from_secs(12);
        loop {
            let snapshot = self.store.reconcile(execution).unwrap();
            if snapshot.record.receipt.is_some() && !snapshot.worker_lock_held {
                return snapshot;
            }
            if Instant::now() >= deadline {
                let logs = fs::read_to_string(
                    self.store
                        .execution_directory(execution)
                        .unwrap()
                        .join("supervisor.log"),
                )
                .unwrap_or_default();
                panic!("native process did not finish: {snapshot:?}\nworker log: {logs}");
            }
            thread::sleep(Duration::from_millis(25));
        }
    }

    pub(super) fn logs(&self, execution: &str) -> (Vec<u8>, Vec<u8>) {
        let directory = self.store.execution_directory(execution).unwrap();
        (
            fs::read(directory.join("stdout.log")).unwrap(),
            fs::read(directory.join("stderr.log")).unwrap(),
        )
    }

    pub(super) fn kill_isolated_helper(&self, execution: &str) -> bool {
        let deadline = Instant::now() + Duration::from_secs(3);
        loop {
            assert!(
                Instant::now() < deadline,
                "owned sandbox helper never became observable"
            );
            let record = self.store.status(execution).unwrap().record;
            if let Some(receipt) = record.receipt {
                assert!(receipt.tree_complete && !receipt.process_may_be_running);
                return false;
            }
            let helper = record.observed_members.into_iter().find(|identity| {
                fs::read(format!("/proc/{}/cmdline", identity.pid)).is_ok_and(|bytes| {
                    bytes.split(|byte| *byte == 0).next() == Some(b"/herder-process-launch")
                })
            });
            if let Some(helper) = helper {
                // Pin the recorded birth identity before injecting loss. PID1
                // rejects a guest's kill($PPID), so signal from the owning test.
                let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, helper.pid, 0) as i32 };
                assert!(fd >= 0, "could not pin owned helper for fault injection");
                assert_eq!(
                    herder::process::capture_process(helper.pid, self.store.node_ref()).unwrap(),
                    helper
                );
                let result = unsafe {
                    libc::syscall(
                        libc::SYS_pidfd_send_signal,
                        fd,
                        libc::SIGKILL,
                        std::ptr::null::<libc::siginfo_t>(),
                        0,
                    )
                };
                unsafe { libc::close(fd) };
                assert_eq!(result, 0);
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
    }
}
