use super::owner_policy::OwnerPolicy;
use herder::{
    adapters::{ahap_opencode::AhapOpenCode, claude::inventory::page},
    auth::identity::{Caller, ConnectionIdentity},
    mcp::catalog::{Request, Sessions},
};
use rmcp::model::CallToolResult;
use serde_json::json;

pub(super) fn inventory(
    identity: &ConnectionIdentity,
    policy: &OwnerPolicy,
    adapter: &AhapOpenCode,
    request: &Request,
) -> Option<CallToolResult> {
    let Request::Sessions(Sessions::Inventory {
        node_ref,
        instance_ref,
        cwd,
        cursor,
        limit,
        updated_since_ms,
        archived,
    }) = request
    else {
        return None;
    };
    let error = |code| {
        Some(CallToolResult::structured_error(
            json!({"code":code,"effect":"none"}),
        ))
    };
    if !matches!(identity.caller(), Caller::Principal(p) if p.id == policy.principal) {
        return error("unauthorized");
    }
    if node_ref != &policy.instance.node.0 || instance_ref != &policy.instance.instance_id {
        return error("owner_profile_mismatch");
    }
    let limit = limit.unwrap_or(100);
    if !(1..=200).contains(&limit) {
        return error("invalid_limit");
    }
    if cursor.is_some() || archived.is_some() || updated_since_ms.is_some() {
        return error("unsupported_inventory_filter");
    }
    let mut options = json!({"limit":limit});
    if let Some(cwd) = cwd {
        options["cwd"] = json!(cwd);
    }
    let rows = adapter.list_sessions(options).ok();
    let mut result = page(rows.as_ref(), cwd.as_deref(), limit as usize);
    result["instance_ref"] = json!(instance_ref);
    result["node_ref"] = json!(node_ref);
    Some(CallToolResult::structured(result))
}
