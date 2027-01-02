use super::*;

impl ExecutionStore {
    pub(crate) fn load_record(&self, execution_ref: &str) -> io::Result<ExecutionRecord> {
        self.load_record_with_cleanup(execution_ref, true)
    }

    pub(crate) fn load_record_read_only(&self, execution_ref: &str) -> io::Result<ExecutionRecord> {
        self.load_record_with_cleanup(execution_ref, false)
    }

    fn load_record_with_cleanup(
        &self, execution_ref: &str, cleanup: bool,
    ) -> io::Result<ExecutionRecord> {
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
        if cleanup && record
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
}
