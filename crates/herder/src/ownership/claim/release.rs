use super::*;

/// Release the current claim only when its claim ID still matches.
pub fn release(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
    claim_id: &str,
) -> io::Result<()> {
    if !is_uuid(claim_id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "claim ID must be a UUID",
        ));
    }
    let (resource_dir, _) = authority.read_local_resource_marker(resource_ref, authorization)?;
    if unresolved_binding(&resource_dir)? {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "execution binding requires terminal reconciliation before release",
        ));
    }
    // Serialize ownership release with a target's in-flight external effect.
    // New claims may proceed only after the old effect has released this lock.
    let _execution_lock = crate::ownership::release_runner::TargetExecutionLock::acquire(
        authority,
        resource_ref,
        authorization,
    )?;
    let (resource_dir, marker) =
        authority.read_local_resource_marker(resource_ref, authorization)?;
    require_registered(&marker)?;
    let guard = open_guard(&resource_dir)?;
    guard.lock()?;

    let (locked_dir, locked_marker) =
        authority.read_local_resource_marker(resource_ref, authorization)?;
    if locked_dir != resource_dir || locked_marker != marker {
        return Err(invalid_data("resource identity changed before release"));
    }
    let bytes = authority
        .read_owner_bytes(resource_ref, authorization)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "resource has no owner"))?;
    let owner: OwnerRecord =
        serde_json::from_slice(&bytes).map_err(|_| invalid_data("owner record JSON is invalid"))?;
    validate_owner(authority, resource_ref, &owner)?;
    if owner.claim.claim_id != claim_id {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "claim ID does not own this resource",
        ));
    }
    if unresolved_binding(&resource_dir)? {
        return Err(io::Error::new(
            io::ErrorKind::WouldBlock,
            "execution binding requires terminal reconciliation before release",
        ));
    }
    #[cfg(test)]
    inject_owner_write_failure(FAIL_BEFORE_OWNER_UNLINK)?;
    // Persist retirement before unlink. A crash may retain the old record, but
    // replay can never reacquire the same generation after a release took effect.
    retire_nonce(&resource_dir, claim_id)?;
    fs::remove_file(resource_dir.join("owner.json"))?;
    #[cfg(test)]
    inject_owner_write_failure(FAIL_AFTER_OWNER_UNLINK)?;
    File::open(resource_dir)?.sync_all()
}
