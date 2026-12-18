use super::*;

/// Atomically claim one registered resource using the caller's stable UUID nonce.
/// Every writer opens and locks the same guard inode; this function never removes it.
pub fn claim(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
    requested: ResourceClaim,
) -> io::Result<ClaimOutcome> {
    claim_inner(authority, resource_ref, authorization, requested, false)
}

/// Claim a resource while allowing a retry to recover the original acquisition
/// timestamp from the owner record. All caller supplied intent fields must
/// still match exactly; only acquired_at is recovered for the same claim ID.
pub fn claim_recovering_intent(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
    requested: ResourceClaim,
) -> io::Result<ClaimOutcome> {
    claim_inner(authority, resource_ref, authorization, requested, true)
}

pub(super) fn claim_inner(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    authorization: Authorization,
    requested: ResourceClaim,
    recover_acquired_at: bool,
) -> io::Result<ClaimOutcome> {
    validate_request(resource_ref, &requested)?;
    let (resource_dir, marker) =
        authority.read_local_resource_marker(resource_ref, authorization)?;
    require_registered(&marker)?;
    let guard = open_guard(&resource_dir)?;
    guard.lock()?;
    cleanup_owner_temps(&resource_dir)?;

    let (locked_dir, locked_marker) =
        authority.read_local_resource_marker(resource_ref, authorization)?;
    if locked_dir != resource_dir || locked_marker != marker {
        return Err(invalid_data("resource identity changed before claim"));
    }

    if crate::ownership::migration_hold::read(authority, resource_ref, authorization)?.is_some() {
        return Ok(ClaimOutcome::Busy);
    }
    if retired_nonce(&resource_dir, &requested.claim_id)? {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "claim nonce was retired; use a new acquisition request",
        ));
    }

    match authority.read_owner_bytes(resource_ref, authorization)? {
        Some(bytes) => {
            let current: OwnerRecord = serde_json::from_slice(&bytes)
                .map_err(|_| invalid_data("owner record JSON is invalid"))?;
            validate_owner(authority, resource_ref, &current)?;
            if !claim_live_at(&current.claim, now_seconds()?)? {
                if current.claim.claim_id == requested.claim_id {
                    return Err(io::Error::new(io::ErrorKind::TimedOut, "claim expired"));
                }
                ensure_live_at(&requested, now_seconds()?)?;
                if unresolved_binding(&resource_dir)? {
                    return Ok(ClaimOutcome::Busy);
                }
                // Never wait for an old effect while holding the owner guard.
                // A surviving effect or an unresolved binding prevents reuse.
                let _execution_lock =
                    match crate::ownership::release_runner::TargetExecutionLock::try_acquire(
                        authority,
                        resource_ref,
                        authorization,
                    ) {
                        Ok(lock) => lock,
                        Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                            return Ok(ClaimOutcome::Busy);
                        }
                        Err(error) => return Err(error),
                    };
                retire_nonce(&resource_dir, &current.claim.claim_id)?;
                let replacement = OwnerRecord {
                    schema: authority.schema.clone(),
                    storage_id: authority.storage_id.clone(),
                    scope: marker.scope,
                    claim: requested,
                };
                write_owner_atomic(&resource_dir, &replacement)?;
                return Ok(ClaimOutcome::Acquired);
            }
            if current.claim.claim_id == requested.claim_id {
                // Renewal changes the effective deadline, not the acquisition
                // request. Recover its immutable payload for a lost-ACK retry.
                let intent =
                    read_acquisition_intent(authority, resource_ref, &resource_dir, &current)?
                        .unwrap_or_else(|| current.claim.clone());
                if intent == requested
                    || (recover_acquired_at && same_intent_except_acquired_at(&intent, &requested))
                {
                    return Ok(ClaimOutcome::AlreadyOwned);
                }
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "claim nonce was reused with different owner data",
                ));
            }
            Ok(ClaimOutcome::Busy)
        }
        None => {
            ensure_live_at(&requested, now_seconds()?)?;
            if unresolved_binding(&resource_dir)? {
                return Ok(ClaimOutcome::Busy);
            }
            let (current_dir, current_marker) =
                authority.read_local_resource_marker(resource_ref, authorization)?;
            if current_dir != resource_dir || current_marker != marker {
                return Err(invalid_data(
                    "resource identity changed before owner creation",
                ));
            }
            let owner = OwnerRecord {
                schema: authority.schema.clone(),
                storage_id: authority.storage_id.clone(),
                scope: marker.scope,
                claim: requested,
            };
            write_owner_atomic(&resource_dir, &owner)?;
            Ok(ClaimOutcome::Acquired)
        }
    }
}

pub(super) fn same_intent_except_acquired_at(
    current: &ResourceClaim,
    requested: &ResourceClaim,
) -> bool {
    current.resource_ref == requested.resource_ref
        && current.principal_ref == requested.principal_ref
        && current.session_ref == requested.session_ref
        && current.claim_id == requested.claim_id
        && current.purpose == requested.purpose
        && current.expires_at == requested.expires_at
}
