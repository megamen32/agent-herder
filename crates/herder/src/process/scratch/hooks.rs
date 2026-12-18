use super::*;


/// Imperative adapter held by the original native worker, never by a prompt or
/// a helper command. A crash leaves unmarked scratch and a full reservation.
pub struct ScratchHooks {
    store: ExecutionStore,
    active: Option<(ScratchPolicy, ScratchAllocation, FileLock)>,
    last_observation: Option<Instant>,
}
impl ScratchHooks {
    pub fn new(store: &ExecutionStore) -> Self {
        Self {
            store: store.clone(),
            active: None,
            last_observation: None,
        }
    }
    pub fn directory(&self) -> Option<&Path> {
        self.active
            .as_ref()
            .map(|(_, a, _)| a.directory.path.as_path())
    }
    pub fn before_spawn(&mut self, record: &ExecutionRecord) -> io::Result<()> {
        if request(record).is_none() {
            return Ok(());
        }
        self.active = Some(
            self.store
                .reserve_scratch(record)
                .map_err(|e| failure(CompletionReason::StorageDenied, e))?,
        );
        Ok(())
    }
    pub fn tick(&mut self) -> io::Result<()> {
        let Some((policy, allocation, _)) = &self.active else {
            return Ok(());
        };
        if self
            .last_observation
            .is_some_and(|last| last.elapsed() < Duration::from_secs(1))
        {
            return Ok(());
        }
        self.last_observation = Some(Instant::now());
        let observed = (|| {
            policy.verify(&self.store)?;
            allocation.directory.verify()?;
            available_bytes(&policy.scratch_root.path)
        })()
        .map_err(|e| failure(CompletionReason::StoragePressure, e))?;
        if scratch_policy::under_pressure(observed, policy.minimum_available_bytes) {
            return Err(failure(
                CompletionReason::StoragePressure,
                "installed free-space floor reached; stopping this owned tree",
            ));
        }
        Ok(())
    }
    pub fn terminal(
        &mut self,
        record: &ExecutionRecord,
        receipt: &CompletionReceipt,
    ) -> io::Result<()> {
        if request(record).is_none() {
            return Ok(());
        }
        let execution_dir = self.store.execution_directory(&record.execution_ref)?;
        let durable: CompletionReceipt = read_json(&execution_dir.join("receipt.json"))?;
        if durable != *receipt
            || durable.execution_ref != record.execution_ref
            || durable.node_ref != record.executor_node_ref()
        {
            return Err(invalid(
                "scratch finalization requires the exact durable completion receipt",
            ));
        }
        if !scratch_policy::tree_stopped(durable.tree_complete, durable.process_may_be_running) {
            return Err(invalid(
                "scratch cleanup pending: original process tree is not proven stopped",
            ));
        }
        let Some(allocation) = self.store.scratch_allocation(&record.execution_ref)? else {
            // Rejected or cancelled before admission: there is no scratch to mark.
            return Ok(());
        };
        let policy = self.store.scratch_policy()?;
        self.store
            .validate_allocation(record, &allocation, &policy)?;
        // The marker CLI takes this same lock. Close ours only after exact tree
        // proof, before invoking it; a finalization retry cannot spawn a payload.
        self.active = None;
        let _finalizer =
            lock(&execution_dir.join("scratch-finalize.lock"), true)?.expect("blocking lock");
        finalize_scratch(&policy, &allocation, &durable, &execution_dir)
    }
}
