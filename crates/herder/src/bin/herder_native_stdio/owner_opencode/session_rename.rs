//! Owner-only entry to the guarded native rename method.
use super::*;
use herder::{
    adapters::ahap_contract::Target,
    application::scoped_stop::{
        BoundedFreshRootCreate,
        create_prompt::FreshSessionGrantPolicy,
        session_rename::{Change, Rename},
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
            json!({"state":"not_attempted","code":"rename_unavailable"}),
        )
    };
    let catalog::Request::Session(catalog::Session::RenameForPanel {
        session_ref,
        instance_ref,
        host_id,
        harness,
        native_session_id,
        operation_id,
        expected_prior_title,
        title,
        prior_unknown_acknowledged,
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
    let change = match (
        operation_id.as_deref(),
        expected_prior_title.as_deref(),
        title.as_deref(),
    ) {
        (None, None, None) => None,
        (Some(operation), Some(previous), Some(title)) => Some(Change {
            operation,
            previous,
            title,
            prior_unknown_acknowledged: *prior_unknown_acknowledged,
        }),
        _ => return unavailable(),
    };
    let caps = app.adapter.capabilities();
    if caps["renameSessionExpectedTitleV1"] != true
        || !caps["methods"].as_array().is_some_and(|m| {
            ["getSession", "renameSession"]
                .iter()
                .all(|name| m.iter().any(|v| v == *name))
        })
    {
        return CallToolResult::structured(json!({"target":target,"state":"unsupported"}));
    }
    let result=app.authority.session_rename(identity,&[read,write],Rename{session:&session,instance:&app.instance,target:&target,change},
        ||app.policy.session_read_grant(&principal.id,&app.instance,&session).is_ok_and(|g|g.is_some()) &&
           app.policy.session_write_grant(&principal.id,&app.instance,&session).is_ok_and(|g|g.is_some()),
        ||app.adapter.owner_read("getSession",json!({"id":native_session_id})).map_err(|_|()),
        |c|app.adapter.raw_call("renameSession",json!({"id":native_session_id,"options":{"title":c.title,"expectedPriorTitle":c.previous}})).map_err(|_|()));
    match result {
        Ok(v) => CallToolResult::structured(v),
        Err(_) => CallToolResult::structured_error(json!({"target":target,"state":"unknown"})),
    }
}
