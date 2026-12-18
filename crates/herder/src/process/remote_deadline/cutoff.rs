//! Runtime cutoff arithmetic for spawn and runtime limits.

use super::*;

pub(crate) fn spawn_cutoff(
    store: &ExecutionStore,
    record: &ExecutionRecord,
) -> io::Result<Option<u64>> {
    let Some(origin) = origin(store, record)? else {
        return Ok(None);
    };
    let permit: StartPermit = read_json(
        &store
            .execution_directory(&record.execution_ref)?
            .join("remote-start-permit.json"),
    )?;
    Ok(Some(
        permit.expires_boot_ms.min(origin.handle.deadline_boot_ms),
    ))
}

/// Additional native backstop. The absolute BOOTTIME companion remains the
/// deadline proof, since RuntimeMaxSec starts when systemd activates the unit.
pub(crate) fn runtime_limit(
    store: &ExecutionStore,
    record: &ExecutionRecord,
) -> io::Result<Option<u64>> {
    let Some(origin) = origin(store, record)? else {
        return Ok(None);
    };
    let remaining = origin
        .handle
        .deadline_boot_ms
        .saturating_sub(boot_millis()?);
    if remaining == 0 {
        return Err(invalid("remote_deadline_elapsed_before_unit"));
    }
    Ok(Some(remaining))
}
