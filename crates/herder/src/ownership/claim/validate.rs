use super::*;

pub(super) fn validate_request(
    resource_ref: &ResourceRef,
    claim: &ResourceClaim,
) -> io::Result<()> {
    if claim.resource_ref != *resource_ref
        || !is_uuid(&claim.claim_id)
        || claim.principal_ref.is_empty()
        || claim.purpose.is_empty()
        || claim.acquired_at.is_empty()
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "claim identity, UUID nonce, principal, purpose, and acquired_at are required",
        ));
    }
    if let Some(expiry) = &claim.expires_at {
        parse_expiry_seconds(expiry)?;
    }
    Ok(())
}

pub(super) fn require_registered(
    marker: &crate::ownership::manifest::ResourceMarker,
) -> io::Result<()> {
    if marker.descriptor.is_none() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "resource descriptor is not registered",
        ));
    }
    Ok(())
}

pub(super) fn validate_owner(
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    owner: &OwnerRecord,
) -> io::Result<()> {
    validate_request(resource_ref, &owner.claim)
        .map_err(|_| invalid_data("owner record claim fields are invalid"))?;
    if owner.schema != authority.schema
        || owner.storage_id != authority.storage_id
        || owner.claim.resource_ref != *resource_ref
    {
        return Err(invalid_data(
            "owner record identity does not match resource",
        ));
    }
    Ok(())
}

pub(super) fn is_uuid(value: &str) -> bool {
    let bytes = value.as_bytes();
    bytes.len() == 36
        && [8, 13, 18, 23].iter().all(|&i| bytes[i] == b'-')
        && bytes
            .iter()
            .enumerate()
            .all(|(i, byte)| [8, 13, 18, 23].contains(&i) || byte.is_ascii_hexdigit())
}
