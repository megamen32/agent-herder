use super::{platform, types::*, unix_millis};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::AsRawFd,
        unix::{
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

#[derive(Debug, Clone)]
pub struct ExecutionStore {
    root: PathBuf,
    node_ref: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LostSupervisorRequest {
    Start,
    Attach,
    RemoteStart,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum WorkerObservation {
    Missing,
    NotObserved,
    Observed(ProcessObservation),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LostSupervisorScope {
    rebooted: bool,
    empty: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct LostSupervisorFacts {
    request: LostSupervisorRequest,
    state: ExecutionState,
    has_receipt: bool,
    worker_lock_held: bool,
    worker: WorkerObservation,
    scope: Option<LostSupervisorScope>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LostSupervisorEvidence {
    BootChanged,
    EmptyOwnedScope,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LostSupervisorDecision {
    Keep,
    ObserveWorker,
    ObserveScope,
    MarkUnknown,
    FinishObservationLost(LostSupervisorEvidence),
}

fn lost_supervisor_decision(facts: LostSupervisorFacts) -> LostSupervisorDecision {
    if facts.request == LostSupervisorRequest::RemoteStart
        || !matches!(
            facts.state,
            ExecutionState::Starting | ExecutionState::Running | ExecutionState::Unknown
        )
        || facts.has_receipt
        || facts.worker_lock_held
    {
        return LostSupervisorDecision::Keep;
    }
    match facts.worker {
        WorkerObservation::Missing
        | WorkerObservation::Observed(ProcessObservation::Alive | ProcessObservation::Unknown) => {
            return LostSupervisorDecision::Keep;
        }
        WorkerObservation::NotObserved => return LostSupervisorDecision::ObserveWorker,
        WorkerObservation::Observed(ProcessObservation::Gone) => {}
    }
    let Some(scope) = facts.scope else {
        return LostSupervisorDecision::ObserveScope;
    };
    if facts.request == LostSupervisorRequest::Start {
        if scope.rebooted {
            return LostSupervisorDecision::FinishObservationLost(
                LostSupervisorEvidence::BootChanged,
            );
        }
        if scope.empty {
            return LostSupervisorDecision::FinishObservationLost(
                LostSupervisorEvidence::EmptyOwnedScope,
            );
        }
    }
    LostSupervisorDecision::MarkUnknown
}

#[derive(Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct StoreMetadata {
    schema_version: u32,
    node_ref: String,
}

/// Conservative capacity references in the existing store, under store.lock.
/// Records and completion receipts remain the authority for every outcome.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ActiveReservations {
    version: u32,
    executions: BTreeSet<String>,
}

pub(crate) struct FileLock {
    file: File,
}
pub(crate) const WORKER_ENVIRONMENT_NAMES: &[&str] = &[
    "PATH",
    "HOME",
    "USER",
    "LOGNAME",
    "LANG",
    "LC_ALL",
    "TMPDIR",
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "http_proxy",
    "https_proxy",
    "all_proxy",
    "no_proxy",
    "HERDER_PROCESS_CONFIG",
];
impl Drop for FileLock {
    fn drop(&mut self) {
        unsafe {
            libc::flock(self.file.as_raw_fd(), libc::LOCK_UN);
        }
    }
}

pub fn execution_ref_for(principal_ref: &str, session_ref: &str, request_key: &str) -> String {
    let mut h = Sha256::new();
    for part in [principal_ref, session_ref, request_key] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    format!("exec-{}", hex(&h.finalize()))
}
fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|v| format!("{v:02x}")).collect()
}
fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, message.into())
}
fn conflict(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, message.into())
}
fn check_string(value: &str, name: &str) -> io::Result<()> {
    if value.is_empty() || value.len() > 4096 || value.contains('\0') {
        Err(invalid(format!("invalid {name}")))
    } else {
        Ok(())
    }
}
fn verify_directory(path: &Path) -> io::Result<()> {
    let m = fs::symlink_metadata(path)?;
    if !m.is_dir() || m.uid() != unsafe { libc::geteuid() } || m.mode() & 0o022 != 0 {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "execution directory must be owned and not group/world writable",
        ));
    }
    Ok(())
}
fn create_directory(path: &Path) -> io::Result<()> {
    match DirBuilder::new().mode(0o700).create(path) {
        Ok(()) => (),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
        Err(e) => return Err(e),
    }
    verify_directory(path)
}
pub(crate) fn open_private(path: &Path, create: bool, append: bool) -> io::Result<File> {
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(create)
        .append(append)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    verify_private_file(&file, false)?;
    Ok(file)
}
fn verify_private_file(file: &File, allow_unlinked_snapshot: bool) -> io::Result<()> {
    let m = file.metadata()?;
    if !m.is_file()
        || m.nlink() > 1
        || (!allow_unlinked_snapshot && m.nlink() == 0)
        || m.uid() != unsafe { libc::geteuid() }
        || m.mode() & 0o077 != 0
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "execution file must be private, singly linked and owned",
        ));
    }
    Ok(())
}
pub(crate) fn lock(path: &Path, blocking: bool) -> io::Result<Option<FileLock>> {
    let f = open_private(path, true, false)?;
    let flags = libc::LOCK_EX | if blocking { 0 } else { libc::LOCK_NB };
    if unsafe { libc::flock(f.as_raw_fd(), flags) } != 0 {
        let e = io::Error::last_os_error();
        if !blocking && matches!(e.raw_os_error(), Some(libc::EWOULDBLOCK)) {
            return Ok(None);
        }
        return Err(e);
    }
    let actual = fs::symlink_metadata(path)?;
    let pinned = f.metadata()?;
    if actual.dev() != pinned.dev() || actual.ino() != pinned.ino() {
        return Err(io::Error::other("execution lock identity changed"));
    }
    Ok(Some(FileLock { file: f }))
}
pub(crate) fn lock_is_held(path: &Path) -> io::Result<bool> {
    let f = match open_private(path, false, false) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    if unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) } == 0 {
        unsafe {
            libc::flock(f.as_raw_fd(), libc::LOCK_UN);
        }
        Ok(false)
    } else {
        let e = io::Error::last_os_error();
        if matches!(e.raw_os_error(), Some(libc::EWOULDBLOCK)) {
            Ok(true)
        } else {
            Err(e)
        }
    }
}
pub(crate) fn read_json<T: DeserializeOwned>(path: &Path) -> io::Result<T> {
    let mut f = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)?;
    // Atomic rename can unlink this already-open immutable snapshot between
    // open and fstat. It remains valid to read; writable/lock files require one
    // link, and hard-linked files are always rejected.
    verify_private_file(&f, true)?;
    if f.metadata()?.len() > 2 * 1024 * 1024 {
        return Err(invalid("execution record too large"));
    }
    let mut bytes = Vec::new();
    f.read_to_end(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))
}
pub(crate) fn atomic_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("missing parent directory"))?;
    verify_directory(parent)?;
    let name = path
        .file_name()
        .and_then(|v| v.to_str())
        .ok_or_else(|| invalid("invalid filename"))?;
    let unique = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|_| io::Error::other("clock unavailable"))?
        .as_nanos();
    let tmp = parent.join(format!(".{name}.{}.{}.tmp", std::process::id(), unique));
    let mut f = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(&tmp)?;
    let result = (|| {
        serde_json::to_writer(&mut f, value).map_err(io::Error::other)?;
        f.write_all(b"\n")?;
        f.sync_all()?;
        fs::rename(&tmp, path)?;
        File::open(parent)?.sync_all()?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

impl ExecutionStore {
    pub fn open(root: impl AsRef<Path>, node_ref: impl Into<String>) -> io::Result<Self> {
        let root = root.as_ref();
        if !root.is_absolute() {
            return Err(invalid("execution store path must be absolute"));
        }
        let node_ref = node_ref.into();
        check_string(&node_ref, "node_ref")?;
        if !root.exists() {
            DirBuilder::new().recursive(true).mode(0o700).create(root)?;
        }
        verify_directory(root)?;
        let root = root.canonicalize()?;
        let _gate = lock(&root.join("store.lock"), true)?.expect("blocking lock");
        let metadata_path = root.join("store.json");
        match read_json::<StoreMetadata>(&metadata_path) {
            Ok(v) if v.schema_version == 1 && v.node_ref == node_ref => (),
            Ok(_) => return Err(conflict("execution store node or schema mismatch")),
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                atomic_json(
                    &metadata_path,
                    &StoreMetadata {
                        schema_version: 1,
                        node_ref: node_ref.clone(),
                    },
                )?;
            }
            Err(e) => return Err(e),
        }
        Ok(Self { root, node_ref })
    }
    pub fn from_existing_root(root: impl AsRef<Path>) -> io::Result<Self> {
        let root = root.as_ref();
        if !root.is_absolute() {
            return Err(invalid("execution store path must be absolute"));
        }
        verify_directory(root)?;
        let root = root.canonicalize()?;
        let metadata: StoreMetadata = read_json(&root.join("store.json"))?;
        if metadata.schema_version != 1 {
            return Err(invalid("unsupported execution store schema"));
        }
        check_string(&metadata.node_ref, "node_ref")?;
        Ok(Self {
            root,
            node_ref: metadata.node_ref,
        })
    }
    pub fn root(&self) -> &Path {
        &self.root
    }
    pub fn node_ref(&self) -> &str {
        &self.node_ref
    }
    pub fn execution_directory(&self, execution_ref: &str) -> io::Result<PathBuf> {
        let suffix = execution_ref
            .strip_prefix("exec-")
            .ok_or_else(|| invalid("invalid execution_ref"))?;
        if suffix.len() != 64
            || !suffix
                .bytes()
                .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
        {
            return Err(invalid("invalid execution_ref"));
        }
        Ok(self.root.join(execution_ref))
    }
    fn validate_request(&self, mut request: ExecutionRequest) -> io::Result<ExecutionRequest> {
        check_string(request.principal_ref(), "principal_ref")?;
        check_string(request.session_ref(), "session_ref")?;
        check_string(request.request_key(), "request_key")?;
        match &mut request {
            ExecutionRequest::Start(r) => {
                if r.argv.is_empty()
                    || r.argv.len() > 256
                    || r.argv[0].is_empty()
                    || r.argv.iter().any(|v| v.contains('\0'))
                    || r.argv.iter().map(String::len).sum::<usize>() > 128 * 1024
                {
                    return Err(invalid("invalid command argv"));
                }
                if !r.cwd.is_absolute() {
                    return Err(invalid("command cwd must be absolute"));
                }
                r.cwd = r.cwd.canonicalize()?;
                if !r.cwd.is_dir() {
                    return Err(invalid("command cwd is not a directory"));
                }
                if let Some(scratch) = &r.scratch {
                    scratch.validate()?;
                }
                if r.stop_grace_ms > 300_000 {
                    return Err(invalid("stop grace exceeds five minutes"));
                }
                if let Some(io) = &r.io {
                    super::native_io::validate(io)?;
                }
            }
            ExecutionRequest::Attach(r) => {
                if r.process.node_ref != self.node_ref
                    || r.process.pid == 0
                    || r.process.start_ticks == 0
                {
                    return Err(invalid(
                        "attach process identity does not belong to this node",
                    ));
                }
                check_string(&r.process.boot_id, "boot_id")?;
            }
            ExecutionRequest::RemoteStart(r) => {
                r.validate(&self.node_ref)?;
                r.executor.verify_local_transport()?;
            }
        }
        Ok(request)
    }
    pub fn prepare_start(&self, request: StartRequest) -> io::Result<ExecutionRecord> {
        self.prepare(ExecutionRequest::Start(request))
    }
    /// Reserve capacity durably before launch. A repeated request consumes no
    /// additional slot. Uncertain executions count until their tree is proven
    /// empty; a control-plane restart therefore cannot over-admit work.
    pub fn prepare_start_limited(
        &self,
        request: StartRequest,
        limits: ExecutionLimits,
    ) -> io::Result<ExecutionRecord> {
        if limits.per_scope == 0 || limits.per_principal == 0 || limits.total == 0 {
            return Err(invalid("execution limits must be positive"));
        }
        let _admission = lock(&self.root.join("store.lock"), true)?.expect("blocking lock");
        let request = self.validate_request(ExecutionRequest::Start(request))?;
        let reference = execution_ref_for(
            request.principal_ref(),
            request.session_ref(),
            request.request_key(),
        );
        match self.load_record(&reference) {
            Ok(_) => return self.prepare_locked(request),
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        let mut total = 0;
        let mut principal = 0;
        let mut scope = 0;
        let mut active = self.active_reservations()?;
        for name in active.clone() {
            let record = match self.load_record(&name) {
                Ok(record) => record,
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        && self.unadmitted_directory(&name)? =>
                {
                    active.remove(&name);
                    continue;
                }
                Err(error) => return Err(error),
            };
            if record
                .receipt
                .as_ref()
                .is_some_and(|receipt| receipt.tree_complete && !receipt.process_may_be_running)
            {
                active.remove(&name);
                continue;
            }
            total += 1;
            if record.principal_ref == request.principal_ref() {
                principal += 1;
                if record.session_ref == request.session_ref() {
                    scope += 1;
                }
            }
        }
        self.save_active_reservations(&active)?;
        if total >= limits.total || principal >= limits.per_principal || scope >= limits.per_scope {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "exec_resource_exhausted",
            ));
        }
        self.prepare_locked(request)
    }

    // Called only while the pre-existing admission lock is held. An old store
    // is indexed once; afterwards admission reads only potentially live work.
    fn active_reservations(&self) -> io::Result<BTreeSet<String>> {
        let path = self.root.join("active-reservations.json");
        match read_json::<ActiveReservations>(&path) {
            Ok(mut index) => {
                if index.version != 1 {
                    return Err(invalid("unsupported capacity index"));
                }
                let before = index.executions.len();
                for reference in index.executions.clone() {
                    let record = match self.load_record(&reference) {
                        Ok(record) => record,
                        Err(error)
                            if error.kind() == io::ErrorKind::NotFound
                                && self.unadmitted_directory(&reference)? =>
                        {
                            index.executions.remove(&reference);
                            continue;
                        }
                        Err(error) => return Err(error),
                    };
                    if record.receipt.as_ref().is_some_and(|receipt| {
                        receipt.tree_complete && !receipt.process_may_be_running
                    }) {
                        index.executions.remove(&reference);
                    }
                }
                if index.executions.len() != before {
                    self.save_active_reservations(&index.executions)?;
                }
                return Ok(index.executions);
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => (),
            Err(error) => return Err(error),
        }
        let mut active = BTreeSet::new();
        for entry in fs::read_dir(&self.root)? {
            let entry = entry?;
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            if !name.starts_with("exec-") {
                continue;
            }
            let record = match self.load_record(&name) {
                Ok(record) => record,
                Err(error)
                    if error.kind() == io::ErrorKind::NotFound
                        && self.unadmitted_directory(&name)? =>
                {
                    continue;
                }
                Err(error) => return Err(error),
            };
            if !record
                .receipt
                .as_ref()
                .is_some_and(|receipt| receipt.tree_complete && !receipt.process_may_be_running)
            {
                active.insert(name);
            }
        }
        self.save_active_reservations(&active)?;
        Ok(active)
    }

    fn save_active_reservations(&self, executions: &BTreeSet<String>) -> io::Result<()> {
        atomic_json(
            &self.root.join("active-reservations.json"),
            &ActiveReservations {
                version: 1,
                executions: executions.clone(),
            },
        )
    }
    /// Preparation can crash after making its directory/input but before the
    /// first record commit. These artifacts cannot admit a worker. Anything
    /// suggesting launch or completion remains an explicit reconciliation error.
    fn unadmitted_directory(&self, execution_ref: &str) -> io::Result<bool> {
        let directory = self.execution_directory(execution_ref)?;
        verify_directory(&directory)?;
        for entry in fs::read_dir(directory)? {
            let entry = entry?;
            let name = entry.file_name();
            let Some(name) = name.to_str() else {
                return Ok(false);
            };
            let preparation_file = name == "record.lock"
                || name == "input.json"
                || ((name.starts_with(".record.json.") || name.starts_with(".input.json."))
                    && name.ends_with(".tmp"));
            if !preparation_file || !entry.file_type()?.is_file() {
                return Ok(false);
            }
        }
        Ok(true)
    }
    pub fn prepare_attach(&self, request: AttachRequest) -> io::Result<ExecutionRecord> {
        self.prepare(ExecutionRequest::Attach(request))
    }
    pub fn prepare_remote_start(
        &self,
        request: super::remote::RemoteStartRequest,
    ) -> io::Result<ExecutionRecord> {
        self.prepare(ExecutionRequest::RemoteStart(request))
    }
    fn prepare(&self, request: ExecutionRequest) -> io::Result<ExecutionRecord> {
        let _admission = lock(&self.root.join("store.lock"), true)?.expect("blocking lock");
        let request = self.validate_request(request)?;
        self.prepare_locked(request)
    }
    fn prepare_locked(&self, mut request: ExecutionRequest) -> io::Result<ExecutionRecord> {
        let input = match &mut request {
            ExecutionRequest::Start(start) => start
                .io
                .as_mut()
                .map(super::native_io::separate_input)
                .transpose()?
                .flatten(),
            _ => None,
        };
        let execution_ref = execution_ref_for(
            request.principal_ref(),
            request.session_ref(),
            request.request_key(),
        );
        let payload_hash = hex(&Sha256::digest(
            serde_json::to_vec(&request).map_err(io::Error::other)?,
        ));
        let dir = self.execution_directory(&execution_ref)?;
        create_directory(&dir)?;
        File::open(&self.root)?.sync_all()?;
        let _gate = lock(&dir.join("record.lock"), true)?.expect("blocking lock");
        let path = dir.join("record.json");
        match read_json::<ExecutionRecord>(&path) {
            Ok(record) => {
                self.validate_record(&record, &execution_ref)?;
                if record.payload_hash != payload_hash {
                    return Err(conflict(
                        "request_key reused with different execution parameters",
                    ));
                }
                return Ok(record);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e),
        }
        let io_progress = match &request {
            ExecutionRequest::Start(start) if start.io.is_some() => Some(ProcessIoStats::default()),
            _ => None,
        };
        if io_progress.is_some() && input.is_none() {
            return Err(invalid(
                "new native execution requires its private input artifact",
            ));
        }
        if let Some(input) = input {
            atomic_json(&dir.join("input.json"), &input)?;
        }
        let record = ExecutionRecord {
            schema_version: 1,
            execution_ref,
            node_ref: self.node_ref.clone(),
            principal_ref: request.principal_ref().into(),
            session_ref: request.session_ref().into(),
            request_key: request.request_key().into(),
            payload_hash,
            request,
            state: ExecutionState::Prepared,
            created_at_unix_ms: unix_millis()?,
            started_at_unix_ms: None,
            heartbeat_at_unix_ms: None,
            worker: None,
            tree_scope: None,
            process: None,
            observed_members: Vec::new(),
            root_exit: None,
            receipt: None,
            finalization_pending: false,
            finalization_error: None,
            observation_detail: None,
            io_progress,
        };
        // Index before record publication: a crash can over-count a harmless
        // preparation, but can never publish launchable work outside capacity.
        let mut active = self.active_reservations()?;
        active.insert(record.execution_ref.clone());
        self.save_active_reservations(&active)?;
        atomic_json(&path, &record)?;
        Ok(record)
    }
    fn validate_record(&self, record: &ExecutionRecord, expected: &str) -> io::Result<()> {
        if record.schema_version != 1
            || record.node_ref != self.node_ref
            || record.execution_ref != expected
            || execution_ref_for(
                &record.principal_ref,
                &record.session_ref,
                &record.request_key,
            ) != expected
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "execution record identity mismatch",
            ));
        }
        let digest = hex(&Sha256::digest(
            serde_json::to_vec(&record.request).map_err(io::Error::other)?,
        ));
        if digest != record.payload_hash
            || record.request.principal_ref() != record.principal_ref
            || record.request.session_ref() != record.session_ref
            || record.request.request_key() != record.request_key
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "execution request integrity mismatch",
            ));
        }
        Ok(())
    }
    pub(crate) fn load_record(&self, execution_ref: &str) -> io::Result<ExecutionRecord> {
        let dir = self.execution_directory(execution_ref)?;
        verify_directory(&dir)?;
        let mut record: ExecutionRecord = read_json(&dir.join("record.json"))?;
        self.validate_record(&record, execution_ref)?;
        // Receipt is persisted before the record update. Recover that crash window.
        if record.receipt.is_none() {
            match read_json::<CompletionReceipt>(&dir.join("receipt.json")) {
                Ok(receipt) => {
                    if receipt.execution_ref != execution_ref
                        || receipt.node_ref != record.executor_node_ref()
                    {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "completion receipt identity mismatch",
                        ));
                    }
                    record.state = if receipt.tree_complete {
                        ExecutionState::Finished
                    } else {
                        ExecutionState::Unknown
                    };
                    record.receipt = Some(receipt);
                    record.finalization_pending = true;
                }
                Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                Err(e) => return Err(e),
            }
        }
        if record
            .receipt
            .as_ref()
            .is_some_and(|receipt| receipt.tree_complete)
            && matches!(&record.request, ExecutionRequest::Start(request) if request.io.is_some())
        {
            remove_private_input(&dir)?;
        }
        Ok(record)
    }
    pub(crate) fn save_record(&self, record: &ExecutionRecord) -> io::Result<()> {
        self.validate_record(record, &record.execution_ref)?;
        let dir = self.execution_directory(&record.execution_ref)?;
        let _gate = lock(&dir.join("record.lock"), true)?.expect("blocking lock");
        atomic_json(&dir.join("record.json"), record)
    }
    pub fn start(
        &self,
        request: StartRequest,
        worker_binary: &Path,
    ) -> io::Result<ExecutionSnapshot> {
        let record = self.prepare_start(request)?;
        self.launch_prepared(&record.execution_ref, worker_binary)
    }
    pub fn attach(
        &self,
        request: AttachRequest,
        worker_binary: &Path,
    ) -> io::Result<ExecutionSnapshot> {
        let record = self.prepare_attach(request)?;
        self.launch_prepared(&record.execution_ref, worker_binary)
    }
    pub fn launch_prepared(
        &self,
        execution_ref: &str,
        worker_binary: &Path,
    ) -> io::Result<ExecutionSnapshot> {
        self.launch_prepared_with_backend(execution_ref, worker_binary, WorkerBackend::Auto)
    }
    pub fn launch_prepared_with_backend(
        &self,
        execution_ref: &str,
        worker_binary: &Path,
        backend: WorkerBackend,
    ) -> io::Result<ExecutionSnapshot> {
        self.launch_worker(execution_ref, Some(worker_binary), backend)
    }

    /// The implicit owner worker is always this Linux process image, never a
    /// configured pathname or a worker launched by a service manager.
    pub(crate) fn launch_prepared_with_service_image(
        &self,
        execution_ref: &str,
    ) -> io::Result<ExecutionSnapshot> {
        self.launch_worker(execution_ref, None, WorkerBackend::Direct)
    }

    fn launch_worker(
        &self,
        execution_ref: &str,
        worker_binary: Option<&Path>,
        backend: WorkerBackend,
    ) -> io::Result<ExecutionSnapshot> {
        let dir = self.execution_directory(execution_ref)?;
        // Shares its admission boundary with try_cancel_unlaunched. A worker
        // additionally owns worker.lock before reading or changing Prepared.
        let _launch_guard = lock(&dir.join("launch.lock"), true)?.expect("blocking lock");
        let record = self.load_record(execution_ref)?;
        let remote = matches!(record.request, ExecutionRequest::RemoteStart(_));
        if record.state != ExecutionState::Prepared
            && !(record.receipt.is_some() && record.finalization_pending)
            && !remote
        {
            return self.reconcile(execution_ref);
        }
        if remote && lock_is_held(&dir.join("worker.lock"))? {
            return self.status(execution_ref);
        }
        let worker_binary = match worker_binary {
            Some(path) => {
                if !path.is_absolute() {
                    return Err(invalid(
                        "worker executable must be an absolute configured path",
                    ));
                }
                let path = path.canonicalize()?;
                if !path.is_file() {
                    return Err(invalid("worker executable is not a file"));
                }
                path
            }
            None if cfg!(target_os = "linux") && !remote && backend == WorkerBackend::Direct => {
                // In the forked child this kernel link still denotes the image
                // already running. Do not resolve it through the release catalog:
                // that path can be replaced or removed after service startup.
                PathBuf::from("/proc/self/exe")
            }
            None => return Err(invalid("service image worker requires direct local Linux execution")),
        };
        #[cfg(target_os = "linux")]
        if backend == WorkerBackend::LaunchdUser {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "launchd backend requires macOS",
            ));
        }
        #[cfg(target_os = "macos")]
        {
            if backend == WorkerBackend::SystemdUser {
                return Err(io::Error::new(
                    io::ErrorKind::Unsupported,
                    "systemd backend requires Linux",
                ));
            }
            // A finalization-only helper never spawns the command and needs no new
            // launchd job. The original LaunchOnlyOnce job must never be restarted.
            if record.receipt.is_none() && !remote {
                if backend != WorkerBackend::Direct {
                    platform::launch_worker(self, execution_ref, &worker_binary, &_launch_guard)?;
                    return self.status(execution_ref);
                }
                if matches!(record.request, ExecutionRequest::Start(_)) {
                    return Err(io::Error::new(
                        io::ErrorKind::Unsupported,
                        "macOS supervised commands require a private launchd coalition",
                    ));
                }
            }
        }
        let log = open_private(&dir.join("supervisor.log"), true, true)?;
        let user_runtime = PathBuf::from(format!("/run/user/{}", unsafe { libc::geteuid() }));
        let systemd_available = Path::new("/usr/bin/systemd-run").is_file()
            && fs::metadata(&user_runtime).is_ok_and(|m| m.uid() == unsafe { libc::geteuid() })
            && user_runtime.join("bus").exists();
        if backend == WorkerBackend::SystemdUser && !systemd_available {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "owned systemd user manager unavailable",
            ));
        }
        // The central remote controller is an observer, not the protected
        // process tree. Restarting it must not restart a one-shot command unit.
        let use_systemd = !remote && backend != WorkerBackend::Direct && systemd_available;
        let environment_names = WORKER_ENVIRONMENT_NAMES;
        let mut command = if use_systemd {
            let mut c = Command::new("/usr/bin/systemd-run");
            c.args(["--user", "--quiet", "--collect", "--no-block"])
                .arg(format!("--unit=herder-process-{execution_ref}.service"))
                .args([
                    "--property=Type=exec",
                    "--property=KillMode=control-group",
                    "--property=Restart=no",
                ])
                .arg(format!(
                    "--property=StandardOutput=append:{}",
                    dir.join("supervisor.log").display()
                ))
                .arg(format!(
                    "--property=StandardError=append:{}",
                    dir.join("supervisor.log").display()
                ));
            if let Some(remaining) = super::remote_deadline::runtime_limit(self, &record)? {
                c.arg(format!("--property=RuntimeMaxSec={remaining}ms"))
                    .arg("--property=SendSIGKILL=yes")
                    .arg("--property=TimeoutStopSec=1s");
            }
            for name in environment_names {
                if let Some(value) = std::env::var_os(name) {
                    let mut assignment = std::ffi::OsString::from(format!("--setenv={name}="));
                    assignment.push(value);
                    c.arg(assignment);
                }
            }
            c.arg("--").arg(&worker_binary);
            c.env("XDG_RUNTIME_DIR", &user_runtime).env(
                "DBUS_SESSION_BUS_ADDRESS",
                format!("unix:path={}/bus", user_runtime.display()),
            );
            c
        } else {
            let mut c = Command::new(&worker_binary);
            c.env_clear();
            for name in environment_names {
                if let Some(value) = std::env::var_os(name) {
                    c.env(name, value);
                }
            }
            c
        };
        command
            .arg("--store")
            .arg(&self.root)
            .arg("--execution")
            .arg(execution_ref)
            .current_dir(&self.root)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log.try_clone()?))
            .stderr(Stdio::from(log));
        unsafe {
            command.pre_exec(|| {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                Ok(())
            });
        }
        if record.receipt.is_none() {
            let marker = serde_json::json!({"version":1,"execution_ref":execution_ref});
            match read_json::<serde_json::Value>(&dir.join("launch.json")) {
                Ok(saved) if saved == marker => (),
                Ok(_) => return Err(conflict("launch admission identity mismatch")),
                Err(e) if e.kind() == io::ErrorKind::NotFound => {
                    atomic_json(&dir.join("launch.json"), &marker)?;
                }
                Err(e) => return Err(e),
            }
        }
        let mut worker = match command.spawn() {
            Ok(worker) => worker,
            Err(error) => {
                // Direct spawn's exec barrier proves the supervisor never ran.
                // Preserve launch admission and a terminal receipt under the
                // same lock; do not make an ambiguous attempt replayable.
                if !use_systemd && !remote && record.receipt.is_none() {
                    // A previous supervisor may have spawned successfully and
                    // acquired worker.lock after our original Prepared snapshot.
                    // Never publish a tree-complete LaunchFailed over that worker.
                    let Some(_worker_gate) = lock(&dir.join("worker.lock"), false)? else {
                        return Err(error);
                    };
                    let mut record = self.load_record(execution_ref)?;
                    if record.state != ExecutionState::Prepared || record.receipt.is_some() {
                        return Err(error);
                    }
                    let receipt = CompletionReceipt {
                        execution_ref: execution_ref.into(),
                        node_ref: self.node_ref.clone(),
                        reason: CompletionReason::LaunchFailed,
                        started_at_unix_ms: None,
                        finished_at_unix_ms: unix_millis()?,
                        exit_code: None,
                        signal: None,
                        descendant_failure: false,
                        tree_complete: true,
                        process_may_be_running: false,
                        evidence_source: "direct_supervisor_spawn_refused".into(),
                        stdout_path: dir.join("stdout.log"),
                        stderr_path: dir.join("stderr.log"),
                        detail: Some(format!("supervisor spawn failed: {error}")),
                        io_result: record.io_progress.clone(),
                    };
                    self.finish(&mut record, receipt)?;
                }
                return Err(error);
            }
        };
        // Do not retain the MCP request or leave a zombie if this control plane lives.
        let _ = std::thread::Builder::new()
            .name("herder-execution-reaper".into())
            .spawn(move || {
                let _ = worker.wait();
            });
        self.status(execution_ref)
    }

    /// Publish a no-effect cancellation only while command admission is still
    /// provably unused. This does not write cancel.json or signal a process.
    /// Launch markers, an active worker, uncertain states, and Attach are refused.
    pub fn try_cancel_unlaunched(&self, execution_ref: &str) -> io::Result<UnlaunchedCancellation> {
        let dir = self.execution_directory(execution_ref)?;
        enum Proof {
            NotProven,
            Cancelled,
            AlreadyTerminal,
        }
        let outcome = (|| -> io::Result<Proof> {
            let Some(_launch) = lock(&dir.join("launch.lock"), false)? else {
                return Ok(Proof::NotProven);
            };
            let Some(_worker) = lock(&dir.join("worker.lock"), false)? else {
                return Ok(Proof::NotProven);
            };
            let gate = lock(&dir.join("record.lock"), true)?.expect("blocking lock");
            let mut record = self.load_record(execution_ref)?;
            if !matches!(record.request, ExecutionRequest::Start(_)) {
                return Ok(Proof::NotProven);
            }
            if record.receipt.is_some() {
                return Ok(Proof::AlreadyTerminal);
            }
            if record.state != ExecutionState::Prepared
                || record.worker.is_some()
                || record.tree_scope.is_some()
                || record.process.is_some()
                || record.started_at_unix_ms.is_some()
                || record.heartbeat_at_unix_ms.is_some()
                || record.root_exit.is_some()
                || !record.observed_members.is_empty()
            {
                return Ok(Proof::NotProven);
            }
            for name in [
                "launch.json",
                "launchd.json",
                "launchd.plist",
                "stdout.log",
                "stderr.log",
            ] {
                match fs::symlink_metadata(dir.join(name)) {
                    Ok(_) => return Ok(Proof::NotProven),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => (),
                    Err(e) => return Err(e),
                }
            }
            let receipt = CompletionReceipt {
                io_result: record.io_progress.clone(),
                execution_ref: execution_ref.into(),
                node_ref: self.node_ref.clone(),
                reason: CompletionReason::Cancelled,
                started_at_unix_ms: None,
                finished_at_unix_ms: unix_millis()?,
                exit_code: None,
                signal: None,
                descendant_failure: false,
                tree_complete: true,
                process_may_be_running: false,
                evidence_source: "herder_prepared_execution_fenced_before_launch".into(),
                stdout_path: dir.join("stdout.log"),
                stderr_path: dir.join("stderr.log"),
                detail: Some(
                    "cancelled before any supervisor launch admission; no command effect".into(),
                ),
            };
            let expected = receipt.clone();
            self.finish_locked(&mut record, receipt, &gate)?;
            Ok(if record.receipt.as_ref() == Some(&expected) {
                Proof::Cancelled
            } else {
                Proof::AlreadyTerminal
            })
        })()?;
        // Release all operation locks before reporting a fresh snapshot or
        // letting the caller perform ordinary resource finalization hooks.
        let snapshot = self.status(execution_ref)?;
        Ok(match outcome {
            Proof::Cancelled => UnlaunchedCancellation::Cancelled(snapshot),
            Proof::AlreadyTerminal => UnlaunchedCancellation::AlreadyTerminal(snapshot),
            // A terminal receipt is immutable proof even while a finalization-only
            // worker still holds worker.lock. Attach never gains no-effect proof.
            Proof::NotProven
                if matches!(snapshot.record.request, ExecutionRequest::Start(_))
                    && snapshot.record.receipt.is_some() =>
            {
                UnlaunchedCancellation::AlreadyTerminal(snapshot)
            }
            Proof::NotProven => UnlaunchedCancellation::NotProven(snapshot),
        })
    }
    pub fn status(&self, execution_ref: &str) -> io::Result<ExecutionSnapshot> {
        let record = self.load_record(execution_ref)?;
        let dir = self.execution_directory(execution_ref)?;
        let worker_lock_held = lock_is_held(&dir.join("worker.lock"))?;
        let fresh = record
            .heartbeat_at_unix_ms
            .is_some_and(|v| unix_millis().is_ok_and(|now| now >= v && now - v <= 5_000));
        let worker_alive = record
            .worker
            .as_ref()
            .is_some_and(|v| platform::observe_process(v) == ProcessObservation::Alive);
        let members_alive = if matches!(record.request, ExecutionRequest::RemoteStart(_)) {
            super::remote_controller::confirmed_live(self, &record)?
        } else {
            record
                .process
                .as_ref()
                .is_some_and(|v| platform::observe_process(v) == ProcessObservation::Alive)
                || record
                    .observed_members
                    .iter()
                    .any(|v| platform::observe_process(v) == ProcessObservation::Alive)
        };
        let confirmed_live = record.state == ExecutionState::Running
            && record.receipt.is_none()
            && worker_lock_held
            && worker_alive
            && fresh
            && members_alive;
        let observation = if record.receipt.is_some() {
            ExecutionObservation::Terminal
        } else if confirmed_live {
            ExecutionObservation::ConfirmedLive
        } else if record.state == ExecutionState::Prepared
            || (record.state == ExecutionState::Starting && worker_lock_held && worker_alive)
        {
            ExecutionObservation::Pending
        } else {
            ExecutionObservation::Unknown
        };
        let scratch = self.scratch_status(&record);
        Ok(ExecutionSnapshot {
            record,
            observation,
            confirmed_live,
            worker_lock_held,
            scratch,
        })
    }
    /// Read only the bounded retained output, never the private command inputs.
    pub fn read_output(&self, execution_ref: &str) -> io::Result<ProcessOutput> {
        let record = self.load_record(execution_ref)?;
        let ExecutionRequest::Start(request) = &record.request else {
            return Err(invalid("bounded output requires a native start request"));
        };
        if record
            .receipt
            .as_ref()
            .and_then(|receipt| receipt.io_result.as_ref())
            .is_some_and(|stats| stats.capture_error.is_some())
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "native output capture is incomplete",
            ));
        }
        let options = request
            .io
            .as_ref()
            .ok_or_else(|| invalid("bounded output was not configured"))?;
        let directory = self.execution_directory(execution_ref)?;
        let completed_lengths = record
            .receipt
            .as_ref()
            .and_then(|receipt| receipt.io_result.as_ref())
            .map(|stats| (stats.stored_stdout_bytes, stats.stored_stderr_bytes));
        let mut stats = record
            .receipt
            .as_ref()
            .and_then(|v| v.io_result.clone())
            .or(record.io_progress)
            .unwrap_or_default();
        let mut remaining = options.max_output_bytes as usize;
        let mut read_stream = |name: &str, expected_length: Option<u64>| -> io::Result<String> {
            let mut file = match OpenOptions::new()
                .read(true)
                .custom_flags(libc::O_NOFOLLOW | libc::O_CLOEXEC)
                .open(directory.join(name))
            {
                Ok(file) => file,
                Err(error) if error.kind() == io::ErrorKind::NotFound => {
                    return if expected_length.is_some_and(|length| length != 0) {
                        Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "completed execution output is missing; reconciliation required",
                        ))
                    } else {
                        Ok(String::new())
                    };
                }
                Err(error) => return Err(error),
            };
            verify_private_file(&file, true)?;
            let actual_length = file.metadata()?.len();
            if expected_length.is_some_and(|length| actual_length != length) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "completed execution output length changed; reconciliation required",
                ));
            }
            let mut bytes = Vec::new();
            (&mut file)
                .take(options.max_output_bytes + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 > options.max_output_bytes {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "bounded execution log exceeds policy",
                ));
            }
            if expected_length.is_some_and(|length| length != bytes.len() as u64) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidData,
                    "completed execution output length changed; reconciliation required",
                ));
            }
            let mut value = String::from_utf8_lossy(&bytes).into_owned();
            if value.len() > remaining {
                let mut end = remaining;
                while !value.is_char_boundary(end) {
                    end -= 1;
                }
                value.truncate(end);
                stats.truncated = true;
            }
            remaining -= value.len();
            Ok(value)
        };
        let stdout = read_stream("stdout.log", completed_lengths.map(|lengths| lengths.0))?;
        let stderr = read_stream("stderr.log", completed_lengths.map(|lengths| lengths.1))?;
        Ok(ProcessOutput {
            stdout,
            stderr,
            stats,
        })
    }
    /// Reconciliation never launches work. A lost supervisor preserves uncertainty.
    pub fn reconcile(&self, execution_ref: &str) -> io::Result<ExecutionSnapshot> {
        let mut snapshot = self.status(execution_ref)?;
        let mut facts = LostSupervisorFacts {
            request: match &snapshot.record.request {
                ExecutionRequest::Start(_) => LostSupervisorRequest::Start,
                ExecutionRequest::Attach(_) => LostSupervisorRequest::Attach,
                ExecutionRequest::RemoteStart(_) => LostSupervisorRequest::RemoteStart,
            },
            state: snapshot.record.state,
            has_receipt: snapshot.record.receipt.is_some(),
            worker_lock_held: snapshot.worker_lock_held,
            worker: if snapshot.record.worker.is_some() {
                WorkerObservation::NotObserved
            } else {
                WorkerObservation::Missing
            },
            scope: None,
        };
        // At most two observation stages precede one durable action. Keep
        // probes lazy: a remote execution or live worker needs no scope probe.
        loop {
            match lost_supervisor_decision(facts) {
                LostSupervisorDecision::Keep => return Ok(snapshot),
                LostSupervisorDecision::ObserveWorker => {
                    let worker = snapshot
                        .record
                        .worker
                        .as_ref()
                        .expect("an unobserved worker identity is present");
                    facts.worker = WorkerObservation::Observed(platform::observe_process(worker));
                }
                LostSupervisorDecision::ObserveScope => {
                    let rebooted = snapshot
                        .record
                        .worker
                        .as_ref()
                        .is_some_and(|worker| platform::boot_changed(&worker.boot_id));
                    // Preserve both observations and their order, even after a
                    // changed boot and for an attached process.
                    let empty = snapshot
                        .record
                        .tree_scope
                        .as_ref()
                        .is_some_and(platform::scope_proven_empty);
                    facts.scope = Some(LostSupervisorScope { rebooted, empty });
                }
                LostSupervisorDecision::MarkUnknown => {
                    snapshot.record.state = ExecutionState::Unknown;
                    snapshot.record.observation_detail = Some("supervisor lost; checked boot/process identities and owned kernel scope evidence; execution is never replayed and its tree may still exist".into());
                    self.save_record(&snapshot.record)?;
                    snapshot.observation = ExecutionObservation::Unknown;
                    snapshot.confirmed_live = false;
                    return Ok(snapshot);
                }
                LostSupervisorDecision::FinishObservationLost(evidence) => {
                    let dir = self.execution_directory(execution_ref)?;
                    let receipt = CompletionReceipt {
                        // Heartbeat counters remain useful observations, but
                        // they are not final capture lengths after worker loss.
                        io_result: None,
                        execution_ref: execution_ref.into(), node_ref: self.node_ref.clone(),
                        reason: CompletionReason::ObservationLost,
                        started_at_unix_ms: snapshot.record.started_at_unix_ms,
                        finished_at_unix_ms: unix_millis()?, exit_code: None, signal: None,
                        descendant_failure: false, tree_complete: true, process_may_be_running: false,
                        evidence_source: match evidence { LostSupervisorEvidence::BootChanged => "node_boot_changed", LostSupervisorEvidence::EmptyOwnedScope => platform::empty_scope_evidence() }.into(),
                        stdout_path: dir.join("stdout.log"), stderr_path: dir.join("stderr.log"),
                        detail: Some("supervisor result was lost; local execution scope is proven empty, exit status remains unknown".into()),
                    };
                    self.finish(&mut snapshot.record, receipt)?;
                    snapshot.observation = ExecutionObservation::Terminal;
                    snapshot.confirmed_live = false;
                    return Ok(snapshot);
                }
            }
        }
    }
    /// Cancel only a tree this worker launched. PID-only attachment cannot prove tree ownership.
    /// A controller may recover idempotent terminal hooks without launching a
    /// worker. Acknowledge only the exact immutable receipt under the record gate.
    pub fn acknowledge_finalization(
        &self,
        execution_ref: &str,
        receipt: &CompletionReceipt,
    ) -> io::Result<()> {
        let dir = self.execution_directory(execution_ref)?;
        let _gate = lock(&dir.join("record.lock"), true)?.expect("blocking lock");
        let durable: CompletionReceipt = read_json(&dir.join("receipt.json"))?;
        let mut record = self.load_record(execution_ref)?;
        if durable != *receipt
            || durable.execution_ref != execution_ref
            || durable.node_ref != record.executor_node_ref()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "finalization receipt does not match durable evidence",
            ));
        }
        if record.receipt.as_ref() != Some(&durable) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "record receipt does not match durable evidence",
            ));
        }
        record.finalization_pending = false;
        record.finalization_error = None;
        atomic_json(&dir.join("record.json"), &record)
    }

    pub fn cancel(&self, execution_ref: &str) -> io::Result<ExecutionSnapshot> {
        let record = self.load_record(execution_ref)?;
        if matches!(record.request, ExecutionRequest::Attach(_)) {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "PID-only attachment cannot cancel an unowned process tree",
            ));
        }
        if record.receipt.is_none() {
            let dir = self.execution_directory(execution_ref)?;
            let _gate = lock(&dir.join("cancel.lock"), true)?.expect("blocking lock");
            let path = dir.join("cancel.json");
            if !path.exists() {
                atomic_json(
                    &path,
                    &serde_json::json!({"requested_at_unix_ms":unix_millis()?}),
                )?;
            }
        }
        self.status(execution_ref)
    }
    pub(crate) fn cancellation_requested(&self, execution_ref: &str) -> io::Result<bool> {
        let path = self.execution_directory(execution_ref)?.join("cancel.json");
        match read_json::<serde_json::Value>(&path) {
            Ok(v) if v["requested_at_unix_ms"].is_u64() => Ok(true),
            Ok(_) => Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "invalid cancellation record",
            )),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
    pub(crate) fn finish(
        &self,
        record: &mut ExecutionRecord,
        receipt: CompletionReceipt,
    ) -> io::Result<()> {
        let dir = self.execution_directory(&record.execution_ref)?;
        let gate = lock(&dir.join("record.lock"), true)?.expect("blocking lock");
        self.finish_locked(record, receipt, &gate)
    }
    fn finish_locked(
        &self,
        record: &mut ExecutionRecord,
        receipt: CompletionReceipt,
        _gate: &FileLock,
    ) -> io::Result<()> {
        if receipt.execution_ref != record.execution_ref
            || receipt.node_ref != record.executor_node_ref()
            || receipt.tree_complete == receipt.process_may_be_running
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "completion receipt identity mismatch",
            ));
        }
        let dir = self.execution_directory(&record.execution_ref)?;
        let receipt_path = dir.join("receipt.json");
        let durable = match read_json::<CompletionReceipt>(&receipt_path) {
            Ok(existing) => existing,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                atomic_json(&receipt_path, &receipt)?;
                receipt
            }
            Err(e) => return Err(e),
        };
        if durable.execution_ref != record.execution_ref
            || durable.node_ref != record.executor_node_ref()
        {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "completion receipt identity mismatch",
            ));
        }
        record.state = if durable.tree_complete {
            ExecutionState::Finished
        } else {
            ExecutionState::Unknown
        };
        record.receipt = Some(durable);
        record.finalization_pending = true;
        atomic_json(&dir.join("record.json"), record)?;
        if matches!(&record.request, ExecutionRequest::Start(request) if request.io.is_some()) {
            remove_private_input(&dir)?;
        }
        Ok(())
    }
}

fn remove_private_input(directory: &Path) -> io::Result<()> {
    match fs::remove_file(directory.join("input.json")) {
        Ok(()) => File::open(directory)?.sync_all(),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lost_supervisor_decision_table() {
        let facts = LostSupervisorFacts {
            request: LostSupervisorRequest::Start,
            state: ExecutionState::Running,
            has_receipt: false,
            worker_lock_held: false,
            worker: WorkerObservation::Observed(ProcessObservation::Gone),
            scope: Some(LostSupervisorScope {
                rebooted: false,
                empty: false,
            }),
        };
        let positive_scope = Some(LostSupervisorScope {
            rebooted: true,
            empty: true,
        });
        let mut cases = vec![
            (
                "missing worker stays unchanged",
                LostSupervisorFacts {
                    worker: WorkerObservation::Missing,
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::Keep,
            ),
            (
                "worker must be observed before scope",
                LostSupervisorFacts {
                    worker: WorkerObservation::NotObserved,
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::ObserveWorker,
            ),
            (
                "live worker stays unchanged",
                LostSupervisorFacts {
                    worker: WorkerObservation::Observed(ProcessObservation::Alive),
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::Keep,
            ),
            (
                "unproven worker identity stays unchanged",
                LostSupervisorFacts {
                    worker: WorkerObservation::Observed(ProcessObservation::Unknown),
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::Keep,
            ),
            (
                "gone worker requires scope observations",
                LostSupervisorFacts {
                    scope: None,
                    ..facts
                },
                LostSupervisorDecision::ObserveScope,
            ),
            (
                "gone without kernel evidence is unknown",
                facts,
                LostSupervisorDecision::MarkUnknown,
            ),
            (
                "changed boot proves local scope ended",
                LostSupervisorFacts {
                    scope: Some(LostSupervisorScope {
                        rebooted: true,
                        empty: false,
                    }),
                    ..facts
                },
                LostSupervisorDecision::FinishObservationLost(LostSupervisorEvidence::BootChanged),
            ),
            (
                "empty owned scope proves local scope ended",
                LostSupervisorFacts {
                    scope: Some(LostSupervisorScope {
                        rebooted: false,
                        empty: true,
                    }),
                    ..facts
                },
                LostSupervisorDecision::FinishObservationLost(
                    LostSupervisorEvidence::EmptyOwnedScope,
                ),
            ),
            (
                "boot evidence keeps precedence when both are proven",
                LostSupervisorFacts {
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::FinishObservationLost(LostSupervisorEvidence::BootChanged),
            ),
            (
                "attach still observes scope after worker loss",
                LostSupervisorFacts {
                    request: LostSupervisorRequest::Attach,
                    scope: None,
                    ..facts
                },
                LostSupervisorDecision::ObserveScope,
            ),
        ];
        for (rebooted, empty) in [(false, false), (true, false), (false, true), (true, true)] {
            cases.push((
                "an attachment cannot prove its whole tree ended",
                LostSupervisorFacts {
                    request: LostSupervisorRequest::Attach,
                    scope: Some(LostSupervisorScope { rebooted, empty }),
                    ..facts
                },
                LostSupervisorDecision::MarkUnknown,
            ));
        }
        for state in [
            ExecutionState::Starting,
            ExecutionState::Running,
            ExecutionState::Unknown,
        ] {
            cases.push((
                "every active state remains uncertain without evidence",
                LostSupervisorFacts { state, ..facts },
                LostSupervisorDecision::MarkUnknown,
            ));
            cases.push((
                "every active state may finish with exact local evidence",
                LostSupervisorFacts {
                    state,
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::FinishObservationLost(LostSupervisorEvidence::BootChanged),
            ));
            for request in [LostSupervisorRequest::Start, LostSupervisorRequest::Attach] {
                cases.push((
                    "held worker lock forbids transition or probing",
                    LostSupervisorFacts {
                        state,
                        request,
                        worker_lock_held: true,
                        scope: positive_scope,
                        ..facts
                    },
                    LostSupervisorDecision::Keep,
                ));
                cases.push((
                    "a receipt forbids transition or probing",
                    LostSupervisorFacts {
                        state,
                        request,
                        has_receipt: true,
                        scope: positive_scope,
                        ..facts
                    },
                    LostSupervisorDecision::Keep,
                ));
            }
        }
        for state in [
            ExecutionState::Prepared,
            ExecutionState::Starting,
            ExecutionState::Running,
            ExecutionState::Finished,
            ExecutionState::Unknown,
        ] {
            cases.push((
                "local evidence cannot finish a remote execution",
                LostSupervisorFacts {
                    state,
                    request: LostSupervisorRequest::RemoteStart,
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::Keep,
            ));
        }
        for state in [ExecutionState::Prepared, ExecutionState::Finished] {
            cases.push((
                "inactive state forbids transition or probing",
                LostSupervisorFacts {
                    state,
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::Keep,
            ));
        }
        for (name, facts, expected) in cases {
            assert_eq!(
                lost_supervisor_decision(facts),
                expected,
                "{name}: {facts:?}"
            );
        }
    }

    #[test]
    fn replacing_a_record_keeps_an_open_private_snapshot_valid() {
        let dir = std::env::temp_dir().join(format!(
            "herder-snapshot-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        create_directory(&dir).unwrap();
        let path = dir.join("record.json");
        atomic_json(&path, &serde_json::json!({"generation": 1})).unwrap();
        let mut snapshot = OpenOptions::new().read(true).open(&path).unwrap();
        atomic_json(&path, &serde_json::json!({"generation": 2})).unwrap();
        assert_eq!(snapshot.metadata().unwrap().nlink(), 0);
        verify_private_file(&snapshot, true).unwrap();
        assert!(verify_private_file(&snapshot, false).is_err());
        let mut old = String::new();
        snapshot.read_to_string(&mut old).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&old).unwrap()["generation"],
            1
        );
        assert_eq!(
            read_json::<serde_json::Value>(&path).unwrap()["generation"],
            2
        );
        fs::remove_dir_all(dir).unwrap();
    }
}
