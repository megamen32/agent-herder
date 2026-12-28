use super::*;

impl ExecutionStore {
    pub fn prepare_attach(&self, request: AttachRequest) -> io::Result<ExecutionRecord> {
        self.prepare(ExecutionRequest::Attach(request))
    }
    pub fn prepare_remote_start(
        &self,
        request: super::super::remote::RemoteStartRequest,
    ) -> io::Result<ExecutionRecord> {
        self.prepare(ExecutionRequest::RemoteStart(request))
    }
    pub(crate) fn prepare(&self, request: ExecutionRequest) -> io::Result<ExecutionRecord> {
        let _admission = lock(&self.root.join("store.lock"), true)?.expect("blocking lock");
        let request = self.validate_request(request)?;
        self.prepare_locked(request)
    }
    pub(crate) fn prepare_locked(&self, mut request: ExecutionRequest) -> io::Result<ExecutionRecord> {
        let input = match &mut request {
            ExecutionRequest::Start(start) => start
                .io
                .as_mut()
                .map(super::super::native_io::separate_input)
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
    pub(crate) fn validate_record(&self, record: &ExecutionRecord, expected: &str) -> io::Result<()> {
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
}
