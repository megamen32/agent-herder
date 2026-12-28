use super::*;

#[derive(Debug)]
pub(super) struct StorageFailure {
    reason: CompletionReason,
    detail: String,
}
impl std::fmt::Display for StorageFailure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.detail.fmt(f)
    }
}
impl std::error::Error for StorageFailure {}
pub(super) fn failure(reason: CompletionReason, error: impl ToString) -> io::Error {
    io::Error::other(StorageFailure {
        reason,
        detail: error.to_string(),
    })
}
/// Existing lease hook errors retain their old classification; only our typed
/// storage errors select a storage outcome. This function performs no effects.
pub(crate) fn hook_failure_reason(error: &io::Error) -> CompletionReason {
    error
        .get_ref()
        .and_then(|v| v.downcast_ref::<StorageFailure>())
        .map_or(CompletionReason::LeaseLost, |v| v.reason)
}
pub(super) fn invalid(message: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message.into())
}
pub(super) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}
pub(super) fn digest<T: Serialize>(value: &T) -> io::Result<String> {
    Ok(hex(&Sha256::digest(
        serde_json::to_vec(value).map_err(|e| invalid(e.to_string()))?,
    )))
}
pub(super) fn request(record: &ExecutionRecord) -> Option<&ScratchRequest> {
    match &record.request {
        ExecutionRequest::Start(r) => r.scratch.as_ref(),
        _ => None,
    }
}
/// A terminal receipt can appear after the record snapshot was read. Retain the
/// full peak for that observation instead of calling an ordinary finish race a
/// corrupt execution. Only a matching immutable pair releases the reservation.
pub(super) fn reservation_stopped(
    recorded: Option<&CompletionReceipt>,
    durable: Option<&CompletionReceipt>,
    execution_ref: &str,
    node_ref: &str,
) -> io::Result<bool> {
    match (recorded, durable) {
        (None, None) => Ok(false),
        (None, Some(receipt))
            if receipt.execution_ref == execution_ref && receipt.node_ref == node_ref =>
        {
            Ok(false)
        }
        (Some(recorded), Some(receipt))
            if recorded == receipt
                && receipt.execution_ref == execution_ref
                && receipt.node_ref == node_ref =>
        {
            Ok(scratch_policy::tree_stopped(
                receipt.tree_complete,
                receipt.process_may_be_running,
            ))
        }
        _ => Err(invalid("scratch reservation completion identity mismatch")),
    }
}
pub(super) fn cleanup_is_pending(
    allocation_exists: Option<bool>,
    has_receipt: bool,
    state: Option<&ScratchCleanupState>,
) -> bool {
    has_receipt
        && match allocation_exists {
            Some(false) => false,
            None => true,
            Some(true) => !matches!(
                state,
                Some(ScratchCleanupState::Marked | ScratchCleanupState::AlreadyAbsent)
            ),
        }
}
pub(super) fn available_bytes(path: &Path) -> io::Result<u64> {
    let cpath = CString::new(path.as_os_str().as_bytes()).map_err(|e| invalid(e.to_string()))?;
    let mut value = std::mem::MaybeUninit::<libc::statvfs>::uninit();
    if unsafe { libc::statvfs(cpath.as_ptr(), value.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let value = unsafe { value.assume_init() };
    u64::try_from(u128::from(value.f_bavail) * u128::from(value.f_frsize))
        .map_err(|_| invalid("free-space observation overflow"))
}
