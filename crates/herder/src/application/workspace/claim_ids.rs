//! Deterministic claim identifiers and status mapping.

use super::*;

pub(super) fn claim_id_for(
    identity: &ConnectionIdentity,
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    request_key: &str,
) -> Result<String, WorkspaceError> {
    let principal = principal(identity)?;
    if request_key.is_empty() || request_key.len() > 4096 {
        return Err(WorkspaceError::Ownership(io::Error::new(
            io::ErrorKind::InvalidInput,
            "acquisition request key is required",
        )));
    }
    let mut hash = Sha256::new();
    for part in [
        authority.storage_id.0.as_str(),
        resource_ref.0.as_str(),
        principal.as_str(),
        request_key,
    ] {
        hash.update((part.len() as u64).to_be_bytes());
        hash.update(part.as_bytes());
    }
    let mut digest = hash.finalize()[..16].to_vec();
    digest[6] = (digest[6] & 0x0f) | 0x50;
    digest[8] = (digest[8] & 0x3f) | 0x80;
    let encoded: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &encoded[0..8],
        &encoded[8..12],
        &encoded[12..16],
        &encoded[16..20],
        &encoded[20..32]
    ))
}

pub(super) fn claim_status(outcome: ClaimOutcome) -> &'static str {
    match outcome {
        ClaimOutcome::Acquired => "acquired",
        ClaimOutcome::AlreadyOwned => "already_owned",
        ClaimOutcome::Busy => "busy",
    }
}
