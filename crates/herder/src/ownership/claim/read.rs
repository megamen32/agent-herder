use super::*;

/// Read the current claim only if its nonce matches. A missing or superseded
/// nonce returns None and never creates or reacquires ownership.
pub fn read_by_claim_id(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
    claim_id: &str,
) -> io::Result<Option<ResourceClaim>> {
    if !is_uuid(claim_id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "claim ID must be a UUID",
        ));
    }
    Ok(read_current(authority, resource_ref, authorization)?
        .filter(|claim| claim.claim_id == claim_id))
}

/// Read the canonical owner as evidence, including an expired generation.
/// Call read_live_by_claim_id under the effect lock before authorizing work.
pub fn read_current(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
) -> io::Result<Option<ResourceClaim>> {
    let Some(bytes) = authority.read_owner_bytes(resource_ref, authorization)? else {
        return Ok(None);
    };
    let owner: OwnerRecord =
        serde_json::from_slice(&bytes).map_err(|_| invalid_data("owner record JSON is invalid"))?;
    validate_owner(authority, resource_ref, &owner)?;
    Ok(Some(owner.claim))
}

/// Read an effective lease. Expired and retired records remain available through
/// read_by_claim_id for reconciliation, but never authorize a new effect.
pub fn read_live_by_claim_id(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
    claim_id: &str,
) -> io::Result<Option<ResourceClaim>> {
    let claim = read_by_claim_id(authority, resource_ref, authorization, claim_id)?;
    if let Some(current) = &claim {
        ensure_live_at(current, now_seconds()?)?;
        let (dir, _) = authority.read_local_resource_marker(resource_ref, authorization)?;
        if retired_nonce(&dir, claim_id)? {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "claim nonce was retired",
            ));
        }
    }
    Ok(claim)
}
