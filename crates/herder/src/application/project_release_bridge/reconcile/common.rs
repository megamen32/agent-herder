//! Shared receipt, clock and failure helpers for reconciliation.
use super::*;

pub(super) fn receipt_present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(unavailable(error)),
    }
}
pub(super) fn verify_live_decision(
    bridge: &Bridge,
    guard: &GuardEvidence,
    lock: &TargetExecutionLock,
) -> Result<()> {
    lock.verify_owned_claim(
        &bridge.authority,
        AUTH,
        &guard.claim_id,
        &guard.principal_ref,
        guard.revision,
    )
    .map_err(claim_error)?;
    Ok(())
}

pub(super) fn fail(code: &'static str) -> BridgeError {
    BridgeError(code)
}
pub(super) fn now_ms() -> Result<u64> {
    u64::try_from(
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| fail("clock_unavailable"))?
            .as_millis(),
    )
    .map_err(|_| fail("clock_unavailable"))
}
