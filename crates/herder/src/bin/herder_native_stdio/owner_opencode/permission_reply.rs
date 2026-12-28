//! Bind internal permission actions to the exact current AHAP owner.
use super::*;
use herder::{
    adapters::ahap_contract::Target,
    application::scoped_stop::{
        BoundedFreshRootCreate, create_prompt::FreshSessionGrantPolicy, permission_reply::Reply,
    },
    auth::identity::Caller,
    domain::address::SessionRef,
};
use rmcp::model::CallToolResult;
use serde_json::json;

pub(super) fn call(
    app: &App,
    identity: &ConnectionIdentity,
    request: &catalog::Request,
) -> CallToolResult {
    let unavailable = || {
        CallToolResult::structured_error(
            json!({"state":"not_attempted","code":"permission_reply_unavailable"}),
        )
    };
    let catalog::Request::Session(catalog::Session::PermissionReplyForPanel {
        session_ref,
        instance_ref,
        host_id,
        harness,
        native_session_id,
        permission_id,
        decision,
        detail_hash,
    }) = request
    else {
        return unavailable();
    };
    let Caller::Principal(principal) = identity.caller() else {
        return unavailable();
    };
    if principal.id != app.policy.principal
        || app.instance != app.policy.instance
        || instance_ref != &app.instance.instance_id
        || host_id != &app.instance.node.0
        || harness != &app.harness
        || harness != &app.policy.harness
        || app.adapter.instance() != &app.instance
    {
        return unavailable();
    }
    let target = Target {
        host_id: host_id.clone(),
        harness: harness.clone(),
        session_id: native_session_id.clone(),
    };
    let session = SessionRef(session_ref.clone());
    let (Ok(Some(read)), Ok(Some(write))) = (
        app.policy
            .session_read_grant(&principal.id, &app.instance, &session),
        app.policy
            .session_write_grant(&principal.id, &app.instance, &session),
    ) else {
        return unavailable();
    };
    let caps = app.adapter.capabilities();
    if caps["permissionReplyReadbackV1"] != true
        || caps["permissionReplyDetailV1"] != true
        || !caps["methods"].as_array().is_some_and(|m| {
            ["getPermissionState", "respondPermission"]
                .iter()
                .all(|name| m.iter().any(|v| v == *name))
        })
    {
        return CallToolResult::structured(
            json!({"target":target,"permissionId":permission_id,"state":"unsupported"}),
        );
    }
    let result=app.authority.permission_reply(identity,&[read,write],Reply{session:&session,instance:&app.instance,target:&target,permission_id,decision:decision.as_deref(),detail_hash:detail_hash.as_deref()},
        ||app.policy.session_read_grant(&principal.id,&app.instance,&session).is_ok_and(|g|g.is_some())
            && app.policy.session_write_grant(&principal.id,&app.instance,&session).is_ok_and(|g|g.is_some()),
        ||app.adapter.owner_read("getPermissionState",json!({"id":native_session_id})).map_err(|_|()),
        |choice,detail|app.adapter.raw_call("respondPermission",json!({"id":native_session_id,"permissionId":permission_id,"response":choice,"remember":false,"expectedDetail":detail})).map_err(|_|()));
    match result {
        Ok(value) => CallToolResult::structured(value),
        Err(_) => CallToolResult::structured_error(
            json!({"target":target,"permissionId":permission_id,"state":"unknown"}),
        ),
    }
}
