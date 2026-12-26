//! Hidden panel read; the same exact read grant and bound owner as transcript reads.
use super::*;
use herder::adapters::ahap_contract::{Target, readonly_permission::project_native};

pub(super) fn read(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    instance: &InstanceRef,
    request: &catalog::Request,
    supported: bool,
    native: &impl Fn(&SessionAddress) -> Result<Value, &'static str>,
) -> CallToolResult {
    let result = (|| -> ReadResult<Value> {
        let catalog::Request::Session(catalog::Session::PermissionStateForPanel {
            session_ref, instance_ref, host_id, harness, native_session_id,
        }) = request else { return Err("unauthorized"); };
        let Caller::Principal(principal) = identity.caller() else { return Err("unauthorized"); };
        if principal.id != policy.principal || instance != &policy.instance
            || instance_ref != &instance.instance_id || host_id != &instance.node.0
            || harness != &policy.harness {
            return Err("unauthorized");
        }
        // The panel supplies the canonical reference from session_resolve. Do not
        // resolve a native alias or discover/adopt a session on this route.
        let address = authorize(identity, policy, instance, &SessionRef(session_ref.clone()))?;
        if &address.instance != instance || &address.native_session_id != native_session_id {
            return Err("unauthorized");
        }
        if !supported { return Err("source_unavailable"); }
        let target = Target { host_id:host_id.clone(), harness:harness.clone(),
            session_id:native_session_id.clone() };
        let summary = project_native(native(&address)?, &target).ok_or("invalid_source_response")?;
        serde_json::to_value(summary).map_err(|_| "invalid_source_response")
    })();
    match result {
        Ok(summary) => CallToolResult::structured(summary),
        Err(code) => error(code),
    }
}
