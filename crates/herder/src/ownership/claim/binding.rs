use super::*;

/// Preserve an unresolved external effect after its owner generation expired
/// and the target execution lock proved free. This is advisory recovery
/// evidence, never permission to replay the old effect.
pub fn quarantine_expired_execution_binding(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
    claim_id: &str,
    reason: &str,
) -> io::Result<bool> {
    let (_guard, dir, _marker, owner) = locked_owner(authority, resource_ref, authorization)?;
    if owner.claim.claim_id != claim_id || ensure_live_at(&owner.claim, now_seconds()?).is_ok() {
        return Ok(false);
    }
    let Some(binding) = read_binding(&dir)? else {
        return Ok(false);
    };
    if binding.claim_id != claim_id || binding.resolved_receipt.is_some() {
        return Ok(false);
    }
    let _execution_lock = match crate::ownership::release_runner::TargetExecutionLock::try_acquire(
        authority,
        resource_ref,
        authorization,
    ) {
        Ok(lock) => lock,
        Err(error) if error.kind() == io::ErrorKind::WouldBlock => return Ok(false),
        Err(error) => return Err(error),
    };
    let archive_dir = dir.join("unresolved-executions");
    fs::create_dir_all(&archive_dir)?;
    let archive_path = archive_dir.join(format!("{claim_id}.json"));
    let archived = serde_json::json!({
        "version": 1,
        "kind": "herder-unresolved-execution-quarantine-v1",
        "resource_ref": resource_ref,
        "claim_id": claim_id,
        "reason": reason,
        "archived_at_seconds": now_seconds()?,
        "binding": binding,
    });
    let bytes = serde_json::to_vec(&archived)
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidData, "quarantine cannot encode"))?;
    match fs::read(&archive_path) {
        Ok(existing) if existing != bytes => {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "quarantine receipt conflict",
            ));
        }
        Ok(_) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            write_metadata_atomic(&archive_dir, &format!("{claim_id}.json"), &bytes)?;
        }
        Err(error) => return Err(error),
    }
    fs::remove_file(dir.join("execution-binding.json"))?;
    File::open(&dir)?.sync_all()?;
    Ok(true)
}

/// Persist occupancy before starting an execution. An unresolved binding
/// prevents both release and expiry takeover even if the worker loses its lock.
pub fn bind_execution(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
    claim_id: &str,
    principal_ref: &str,
    expected_revision: u64,
    execution_ref: &str,
) -> io::Result<ExecutionBinding> {
    if execution_ref.is_empty() || execution_ref.len() > 4096 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "execution reference is required",
        ));
    }
    let (_guard, dir, marker, owner) = locked_owner(authority, resource_ref, authorization)?;
    check_owner(&owner.claim, claim_id, principal_ref)?;
    ensure_live_at(&owner.claim, now_seconds()?)?;
    if retired_nonce(&dir, claim_id)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "claim nonce was retired",
        ));
    }
    if marker.descriptor.as_ref().map(|d| d.revision) != Some(expected_revision) {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "resource revision changed",
        ));
    }
    crate::ownership::migration_hold::ensure_clear(authority, resource_ref, authorization)?;
    let binding = ExecutionBinding {
        resource_ref: resource_ref.clone(),
        claim_id: claim_id.into(),
        principal_ref: principal_ref.into(),
        resource_revision: expected_revision,
        execution_ref: execution_ref.into(),
        resolved_receipt: None,
    };
    if let Some(current) = read_binding(&dir)? {
        if current == binding {
            return Ok(current);
        }
        if current.execution_ref == execution_ref {
            return Err(io::Error::new(
                io::ErrorKind::AlreadyExists,
                "execution reference was already bound with different state",
            ));
        }
        if current.resolved_receipt.is_none() {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "resource has an unresolved execution binding",
            ));
        }
    }
    write_binding_atomic(&dir, &binding)?;
    Ok(binding)
}

/// Mark occupancy resolved after the caller verified a durable terminal receipt.
/// This does not release the claim or extend its expiry. A different execution
/// or principal cannot clear it; an expired owner may still reconcile its work.
pub fn clear_execution_binding(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
    claim_id: &str,
    principal_ref: &str,
    execution_ref: &str,
    receipt_ref: &str,
) -> io::Result<ExecutionBinding> {
    if receipt_ref.is_empty() || receipt_ref.len() > 4096 {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "verified terminal receipt reference is required",
        ));
    }
    let (_guard, dir, _, owner) = locked_owner(authority, resource_ref, authorization)?;
    check_owner(&owner.claim, claim_id, principal_ref)?;
    let mut binding = read_binding(&dir)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "execution binding not found"))?;
    if binding.resource_ref != *resource_ref
        || binding.claim_id != claim_id
        || binding.principal_ref != principal_ref
        || binding.execution_ref != execution_ref
    {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "execution binding identity does not match",
        ));
    }
    if let Some(existing) = &binding.resolved_receipt {
        if existing == receipt_ref {
            return Ok(binding);
        }
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "execution binding already resolved by another receipt",
        ));
    }
    binding.resolved_receipt = Some(receipt_ref.into());
    write_binding_atomic(&dir, &binding)?;
    Ok(binding)
}

pub fn read_execution_binding(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
) -> io::Result<Option<ExecutionBinding>> {
    let (dir, _) = authority.read_local_resource_marker(resource_ref, authorization)?;
    let binding = read_binding(&dir)?;
    if binding
        .as_ref()
        .is_some_and(|b| b.resource_ref != *resource_ref)
    {
        return Err(invalid_data("execution binding resource identity mismatch"));
    }
    Ok(binding)
}
