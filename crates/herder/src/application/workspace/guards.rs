//! Write authorization and principal extraction.

use super::*;

pub(super) fn require_write(
    identity: &ConnectionIdentity,
    grants: &[Grant],
    resource_ref: &ResourceRef,
) -> Result<String, WorkspaceError> {
    let principal = principal(identity)?;
    identity
        .authorize(
            grants,
            &PrivateResource::Resource(resource_ref.0.clone()),
            Action::Write,
        )
        .map_err(|_| WorkspaceError::Unauthorized)?;
    Ok(principal)
}

pub(super) fn principal(identity: &ConnectionIdentity) -> Result<String, WorkspaceError> {
    match identity.caller() {
        Caller::Principal(principal) => Ok(principal.id.0.clone()),
        Caller::Unknown | Caller::NodeCredential => Err(WorkspaceError::Unauthorized),
    }
}
