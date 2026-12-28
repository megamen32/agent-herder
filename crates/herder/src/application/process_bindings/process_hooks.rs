//! Combined native worker hooks: binding lifecycle plus scratch.

use crate::process::{CompletionReceipt, ExecutionHooks, ExecutionRecord, ExecutionStore};

use std::{io, path::Path};

use super::binding_hooks::*;

/// Both native worker and controller recovery compose the same authenticated
/// binding lifecycle with scratch. Construction does not acquire scratch locks.
pub struct ProcessHooks {
    bindings: BindingHooks,
    scratch: crate::process::scratch::ScratchHooks,
}
impl ProcessHooks {
    pub fn new(
        store: &ExecutionStore,
        execution_ref: &str,
        principal_ref: &str,
    ) -> io::Result<Self> {
        Ok(Self {
            bindings: BindingHooks::new(store, execution_ref, principal_ref)?,
            scratch: crate::process::scratch::ScratchHooks::new(store),
        })
    }
}
impl ExecutionHooks for ProcessHooks {
    fn before_spawn(&mut self, record: &ExecutionRecord) -> io::Result<()> {
        self.bindings.before_spawn(record)?;
        self.scratch.before_spawn(record)
    }
    fn scratch_directory(&self) -> Option<&Path> {
        self.scratch.directory()
    }
    fn tick(&mut self, record: &ExecutionRecord) -> io::Result<()> {
        self.bindings.tick(record)?;
        self.scratch.tick()
    }
    fn launch_valid_for_ms(&mut self, record: &ExecutionRecord) -> io::Result<u64> {
        self.bindings.launch_valid_for_ms(record)
    }
    fn terminal(
        &mut self,
        record: &ExecutionRecord,
        receipt: &CompletionReceipt,
    ) -> io::Result<()> {
        self.bindings.terminal(record, receipt)?;
        self.scratch.terminal(record, receipt)
    }
}
