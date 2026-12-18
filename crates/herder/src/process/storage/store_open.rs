use super::*;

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
    pub(crate) fn validate_request(&self, mut request: ExecutionRequest) -> io::Result<ExecutionRequest> {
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
                    super::super::native_io::validate(io)?;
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
    pub(crate) fn active_reservations(&self) -> io::Result<BTreeSet<String>> {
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

    pub(crate) fn save_active_reservations(&self, executions: &BTreeSet<String>) -> io::Result<()> {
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
    pub(crate) fn unadmitted_directory(&self, execution_ref: &str) -> io::Result<bool> {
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
}
