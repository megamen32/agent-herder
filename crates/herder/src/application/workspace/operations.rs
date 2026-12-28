//! Public workspace operations: register, update, renew, bind, claim, release and read.

use super::*;

pub fn register_resource(
    identity: &ConnectionIdentity,
    grants: &[Grant],
    authority: &StorageAuthority,
    descriptor: ResourceDescriptor,
) -> Result<ResourceDescriptor, WorkspaceError> {
    require_write(identity, grants, descriptor.resource_ref())?;
    registry::register_or_update(authority, descriptor, Authorization::Authorized, None)
        .map_err(WorkspaceError::Ownership)
}

pub fn update_resource(
    identity: &ConnectionIdentity,
    grants: &[Grant],
    authority: &StorageAuthority,
    descriptor: ResourceDescriptor,
    expected_revision: u64,
) -> Result<ResourceDescriptor, WorkspaceError> {
    require_write(identity, grants, descriptor.resource_ref())?;
    registry::register_or_update(
        authority,
        descriptor,
        Authorization::Authorized,
        Some(expected_revision),
    )
    .map_err(WorkspaceError::Ownership)
}

/// Renew only a claim belonging to the authenticated principal. Possessing its
/// identifier or a write grant for the resource does not impersonate its owner.
pub fn renew_resource(
    identity: &ConnectionIdentity,
    grants: &[Grant],
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    claim_id: &str,
    expires_at: String,
) -> Result<ResourceClaim, WorkspaceError> {
    let principal_ref = require_write(identity, grants, resource_ref)?;
    let current =
        claim::read_by_claim_id(authority, resource_ref, Authorization::Authorized, claim_id)
            .map_err(WorkspaceError::Ownership)?
            .ok_or_else(|| {
                WorkspaceError::Ownership(io::Error::new(
                    io::ErrorKind::NotFound,
                    "claim is not current",
                ))
            })?;
    if current.principal_ref != principal_ref {
        return Err(WorkspaceError::NotOwner);
    }
    let descriptor = registry::get(authority, resource_ref, Authorization::Authorized)
        .map_err(WorkspaceError::Ownership)?;
    claim::renew_owned(
        authority,
        resource_ref,
        Authorization::Authorized,
        claim_id,
        &principal_ref,
        descriptor.revision,
        expires_at,
    )
    .map_err(WorkspaceError::Ownership)
}

/// Establish a renewal delegation only from an authenticated, authorized owner.
pub fn bind_resource_execution(
    identity: &ConnectionIdentity,
    grants: &[Grant],
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    claim_id: &str,
    expected_revision: u64,
    execution_ref: &str,
) -> Result<claim::ExecutionBinding, WorkspaceError> {
    let principal_ref = require_write(identity, grants, resource_ref)?;
    claim::bind_execution(
        authority,
        resource_ref,
        Authorization::Authorized,
        claim_id,
        &principal_ref,
        expected_revision,
        execution_ref,
    )
    .map_err(WorkspaceError::Ownership)
}

/// Claim a registered resource in the canonical file ownership library.
/// Principal identity is always taken from the trusted connection, never from
/// request data. Retries use the library's intent recovery semantics.
pub fn claim_resource(
    identity: &ConnectionIdentity,
    grants: &[Grant],
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    request_key: &str,
    purpose: String,
    expires_at: Option<String>,
) -> Result<ClaimOutcome, WorkspaceError> {
    let principal_ref = require_write(identity, grants, resource_ref)?;
    let claim_id = claim_id_for(identity, authority, resource_ref, request_key)?;
    let acquired_at = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| WorkspaceError::Ownership(io::Error::other("system clock unavailable")))?
        .as_secs();
    let requested = ResourceClaim {
        resource_ref: resource_ref.clone(),
        principal_ref,
        session_ref: None,
        claim_id,
        purpose,
        acquired_at: format!("unix-seconds:{acquired_at}"),
        expires_at,
    };
    claim::claim_recovering_intent(
        authority,
        resource_ref,
        Authorization::Authorized,
        requested,
    )
    .map_err(WorkspaceError::Ownership)
}

/// Release only the current claim owned by the authenticated principal. The
/// shared library still checks the exact claim ID while holding its file lock.
pub fn release_resource(
    identity: &ConnectionIdentity,
    grants: &[Grant],
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    claim_id: &str,
) -> Result<(), WorkspaceError> {
    let principal_ref = require_write(identity, grants, resource_ref)?;
    let current =
        claim::read_by_claim_id(authority, resource_ref, Authorization::Authorized, claim_id)
            .map_err(WorkspaceError::Ownership)?
            .ok_or_else(|| {
                WorkspaceError::Ownership(io::Error::new(
                    io::ErrorKind::NotFound,
                    "claim is not current",
                ))
            })?;
    if current.principal_ref != principal_ref {
        return Err(WorkspaceError::NotOwner);
    }
    claim::release(authority, resource_ref, Authorization::Authorized, claim_id)
        .map_err(WorkspaceError::Ownership)
}

/// Read the current owner only with an exact resource read grant. This is the
/// same durable owner record observed by the offline ownership CLI.
pub fn read_claim(
    identity: &ConnectionIdentity,
    grants: &[Grant],
    authority: &StorageAuthority,
    resource_ref: &ResourceRef,
    claim_id: &str,
) -> Result<Option<ResourceClaim>, WorkspaceError> {
    identity
        .authorize(
            grants,
            &PrivateResource::Resource(resource_ref.0.clone()),
            Action::Read,
        )
        .map_err(|_| WorkspaceError::Unauthorized)?;
    claim::read_by_claim_id(authority, resource_ref, Authorization::Authorized, claim_id)
        .map_err(WorkspaceError::Ownership)
}
