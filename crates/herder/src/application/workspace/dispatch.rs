//! Application dispatch for workspace resource requests.

use super::*;

/// Authenticated mutations over the one canonical descriptor and owner store.
/// Read operations remain with the resource application's filtered registry.
pub struct WorkspaceApplication {
    authority: StorageAuthority,
    grants: Vec<Grant>,
}

impl WorkspaceApplication {
    pub fn new(authority: StorageAuthority, grants: Vec<Grant>) -> Self {
        Self { authority, grants }
    }

    pub(super) fn handle_resource(
        &self,
        identity: &ConnectionIdentity,
        request: catalog::Resource,
    ) -> Option<CallToolResult> {
        match request {
            catalog::Resource::Register {
                resource_ref,
                scope,
                kind,
                external_ref,
                authority_ref,
                attachment,
            } => {
                let descriptor = ResourceDescriptor::new(
                    resource_ref,
                    scope,
                    kind,
                    external_ref,
                    authority_ref,
                    attachment,
                    0,
                );
                Some(
                    match register_resource(identity, &self.grants, &self.authority, descriptor) {
                        Ok(descriptor) => CallToolResult::structured(
                            json!({"status":"registered", "resource":descriptor}),
                        ),
                        Err(error) => workspace_error(error),
                    },
                )
            }
            catalog::Resource::Update {
                resource_ref,
                revision,
                scope,
                kind,
                external_ref,
                attachment,
            } => {
                let descriptor = ResourceDescriptor::new(
                    resource_ref,
                    scope,
                    kind,
                    external_ref,
                    self.authority.storage_id.0.clone(),
                    attachment,
                    revision,
                );
                Some(
                    match update_resource(
                        identity,
                        &self.grants,
                        &self.authority,
                        descriptor,
                        revision,
                    ) {
                        Ok(descriptor) => CallToolResult::structured(
                            json!({"status":"updated", "resource":descriptor}),
                        ),
                        Err(error) => workspace_error(error),
                    },
                )
            }
            catalog::Resource::Renew {
                resource_ref,
                claim_id,
                expires_at,
            } => Some(
                match renew_resource(
                    identity,
                    &self.grants,
                    &self.authority,
                    &resource_ref,
                    &claim_id,
                    expires_at,
                ) {
                    Ok(claim) => CallToolResult::structured(
                        json!({"status":"renewed", "resource_ref":resource_ref, "claim":claim}),
                    ),
                    Err(error) => workspace_error(error),
                },
            ),
            catalog::Resource::Claim {
                resource_ref,
                purpose,
                request_key,
                expires_at,
            } => {
                let claim_id = claim_id_for(identity, &self.authority, &resource_ref, &request_key);
                Some(match claim_id {
                    Ok(claim_id) => match claim_resource(
                        identity,
                        &self.grants,
                        &self.authority,
                        &resource_ref,
                        &request_key,
                        purpose,
                        expires_at,
                    ) {
                        Ok(outcome) => CallToolResult::structured(json!({
                            "resource_ref": resource_ref,
                            "claim_id": claim_id,
                            "status": claim_status(outcome)
                        })),
                        Err(error) => workspace_error(error),
                    },
                    Err(error) => workspace_error(error),
                })
            }
            catalog::Resource::Release {
                resource_ref,
                claim_id,
            } => Some(
                match release_resource(
                    identity,
                    &self.grants,
                    &self.authority,
                    &resource_ref,
                    &claim_id,
                ) {
                    Ok(()) => CallToolResult::structured(json!({
                        "resource_ref": resource_ref,
                        "claim_id": claim_id,
                        "status": "released"
                    })),
                    Err(error) => workspace_error(error),
                },
            ),
            _ => None,
        }
    }
}

impl ApplicationPort for WorkspaceApplication {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            match request {
                catalog::Request::Resource(resource) => self.handle_resource(identity, resource),
                _ => None,
            }
        })
    }
}
