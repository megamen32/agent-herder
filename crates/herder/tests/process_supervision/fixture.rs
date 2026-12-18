use super::*;

#[cfg(target_os = "linux")]
pub(super) fn backend() -> WorkerBackend {
    WorkerBackend::Direct
}
#[cfg(target_os = "macos")]
pub(super) fn backend() -> WorkerBackend {
    WorkerBackend::LaunchdUser
}

pub(super) fn binary() -> &'static Path {
    Path::new(env!("CARGO_BIN_EXE_herder_process_worker"))
}

pub(super) struct Fixture {
    pub(super) root: PathBuf,
    pub(super) store: ExecutionStore,
}
impl Fixture {
    pub(super) fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "herder-process-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let store = ExecutionStore::open(&root, "test-node").unwrap();
        Self { root, store }
    }
    pub(super) fn request(&self, key: &str, script: &str) -> StartRequest {
        StartRequest {
            scratch: None,
            io: None,
            principal_ref: "alice".into(),
            session_ref: "session-on-test-node".into(),
            request_key: key.into(),
            argv: vec!["/bin/sh".into(), "-c".into(), script.into()],
            cwd: self.root.clone(),
            deadline_unix_ms: None,
            stop_grace_ms: 200,
        }
    }
    pub(super) fn start(&self, request: StartRequest) -> ExecutionSnapshot {
        let r = self.store.prepare_start(request).unwrap();
        self.store
            .launch_prepared_with_backend(&r.execution_ref, binary(), backend())
            .unwrap()
    }
    pub(super) fn until(
        &self,
        reference: &str,
        predicate: impl Fn(&ExecutionSnapshot) -> bool,
    ) -> ExecutionSnapshot {
        let deadline = Instant::now() + Duration::from_secs(8);
        loop {
            let s = self.store.reconcile(reference).unwrap();
            if predicate(&s) {
                return s;
            }
            if Instant::now() >= deadline {
                let logs = fs::read_to_string(
                    self.store
                        .execution_directory(reference)
                        .unwrap()
                        .join("supervisor.log"),
                )
                .unwrap_or_default();
                panic!("execution did not reach expected state: {s:?}\n{logs}");
            }
            thread::sleep(Duration::from_millis(25));
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(entries) = fs::read_dir(&self.root) {
            let refs: Vec<String> = entries
                .filter_map(Result::ok)
                .filter_map(|v| v.file_name().into_string().ok())
                .filter(|v| v.starts_with("exec-"))
                .collect();
            for r in &refs {
                let _ = self.store.cancel(r);
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let alive = refs
                    .iter()
                    .filter_map(|r| self.store.status(r).ok())
                    .any(|s| {
                        s.record
                            .worker
                            .as_ref()
                            .is_some_and(|p| observe_process(p) == ProcessObservation::Alive)
                    });
                if !alive || Instant::now() >= deadline {
                    break;
                }
                thread::sleep(Duration::from_millis(25));
            }
            #[cfg(target_os = "linux")]
            for r in refs {
                if let Ok(s) = self.store.status(&r) {
                    if matches!(s.record.request, ExecutionRequest::Start(_))
                        && let Some(p) = &s.record.process
                        && observe_process(p) == ProcessObservation::Alive
                        && unsafe { libc::getpgid(p.pid as i32) } == p.pid as i32
                    {
                        unsafe {
                            libc::kill(-(p.pid as i32), libc::SIGKILL);
                        }
                    }
                    if let Some(p) = &s.record.worker
                        && observe_process(p) == ProcessObservation::Alive
                    {
                        unsafe {
                            libc::kill(p.pid as i32, libc::SIGKILL);
                        }
                    }
                }
            }
        }
        #[cfg(target_os = "macos")]
        if let Ok(entries) = fs::read_dir(&self.root) {
            for entry in entries.filter_map(Result::ok) {
                if let Ok(bytes) = fs::read(entry.path().join("launchd.json")) {
                    if let Ok(intent) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                        if let (Some(domain), Some(label)) =
                            (intent["domain"].as_str(), intent["label"].as_str())
                        {
                            let _ = Command::new("/bin/launchctl")
                                .args(["bootout", &format!("{domain}/{label}")])
                                .stdout(std::process::Stdio::null())
                                .stderr(std::process::Stdio::null())
                                .status();
                        }
                    }
                }
            }
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}
