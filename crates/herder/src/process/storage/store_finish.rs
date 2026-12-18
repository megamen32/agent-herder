use super::*;

impl ExecutionStore {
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
    pub(crate) fn finish_locked(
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
