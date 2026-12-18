use super::*;

/// Extend the expiry of the current live claim only when its nonce still matches.
pub fn renew(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
    claim_id: &str,
    expires_at: Option<String>,
) -> io::Result<ResourceClaim> {
    renew_inner(
        authority,
        resource_ref,
        authorization,
        claim_id,
        expires_at,
        None,
    )
}

/// A delegated renewal cannot change principal, nonce or resource revision and
/// cannot resurrect an expired lease. The caller must prove execution liveness.
/// A bounded handback uses this same operation with its finite handback deadline.
pub fn renew_owned(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
    claim_id: &str,
    principal_ref: &str,
    expected_revision: u64,
    expires_at: String,
) -> io::Result<ResourceClaim> {
    renew_inner(
        authority,
        resource_ref,
        authorization,
        claim_id,
        Some(expires_at),
        Some((principal_ref, expected_revision)),
    )
}

pub(super) fn renew_inner(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
    claim_id: &str,
    expires_at: Option<String>,
    expected_owner: Option<(&str, u64)>,
) -> io::Result<ResourceClaim> {
    if !is_uuid(claim_id) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "claim ID must be a UUID",
        ));
    }
    let (resource_dir, marker) =
        authority.read_local_resource_marker(resource_ref, authorization)?;
    require_registered(&marker)?;
    let guard = open_guard(&resource_dir)?;
    guard.lock()?;

    let (locked_dir, locked_marker) =
        authority.read_local_resource_marker(resource_ref, authorization)?;
    if locked_dir != resource_dir || locked_marker != marker {
        return Err(invalid_data("resource identity changed before renew"));
    }
    let bytes = authority
        .read_owner_bytes(resource_ref, authorization)?
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "resource has no owner"))?;
    let mut owner: OwnerRecord =
        serde_json::from_slice(&bytes).map_err(|_| invalid_data("owner record JSON is invalid"))?;
    validate_owner(authority, resource_ref, &owner)?;
    if owner.claim.claim_id != claim_id {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "claim ID does not own this resource",
        ));
    }
    if let Some((principal_ref, revision)) = expected_owner {
        if owner.claim.principal_ref != principal_ref {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "claim belongs to another principal",
            ));
        }
        if marker.descriptor.as_ref().map(|d| d.revision) != Some(revision) {
            return Err(io::Error::new(
                io::ErrorKind::WouldBlock,
                "resource revision changed",
            ));
        }
    }
    ensure_live_at(&owner.claim, now_seconds()?)?;
    if retired_nonce(&resource_dir, claim_id)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "claim nonce was retired",
        ));
    }
    if let Some(expiry) = &expires_at
        && parse_expiry_seconds(expiry)? <= now_seconds()?
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "new expiry must be in the future",
        ));
    }
    // Lazily preserve the original request, including its expiry, before the
    // first renewal. Existing owner.json records need no migration or rewrite.
    if read_acquisition_intent(authority, resource_ref, &resource_dir, &owner)?.is_none() {
        write_metadata_atomic(
            &resource_dir,
            "claim-intent.json",
            &serde_json::to_vec(&owner).map_err(|_| invalid_data("claim intent cannot encode"))?,
        )?;
    }
    owner.claim.expires_at = expires_at;
    write_owner_atomic(&resource_dir, &owner)?;
    Ok(owner.claim)
}
