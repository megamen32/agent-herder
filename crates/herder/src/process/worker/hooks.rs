use super::*;

/// Hooks are implemented by Herder's resource/automation controller. The process
/// supervisor cannot acquire claims or deliver messages on its own.
pub trait ExecutionHooks {
    fn before_spawn(&mut self, _record: &ExecutionRecord) -> io::Result<()> {
        Ok(())
    }
    fn scratch_directory(&self) -> Option<&std::path::Path> {
        None
    }
    fn tick(&mut self, _record: &ExecutionRecord) -> io::Result<()> {
        Ok(())
    }
    /// Remaining permission for one remote spawn, based on the exact canonical
    /// claims. Generic observer hooks never grant a protected remote effect.
    fn launch_valid_for_ms(&mut self, _record: &ExecutionRecord) -> io::Result<u64> {
        Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "remote_launch_grant_unavailable",
        ))
    }
    /// The immutable completion receipt is already durable when this is called.
    /// This hook must be idempotent; failed finalization is persisted and retried.
    fn terminal(
        &mut self,
        _record: &ExecutionRecord,
        _receipt: &CompletionReceipt,
    ) -> io::Result<()> {
        Ok(())
    }
}
pub struct NoopHooks;
impl ExecutionHooks for NoopHooks {}
