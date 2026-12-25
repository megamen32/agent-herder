//! Compose owner-private state with freshly authorized local or peer observations.
use std::sync::Arc;
use super::{owner_opencode::BoundOwner, owner_reads::authorize_reference};
use herder::{
    application::scoped_stop::{
        ScopedAuthority,
        attribution::{OwnedAttribution, Scope},
        watchlist::{implicit_targets, list_name, report},
    },
    mcp::catalog::{self, DeliveryPeer, Watch},
};
use rmcp::{
    RoleServer, ServerHandler,
    model::{CallToolRequestParams, CallToolResponse, CallToolResult},
    service::RequestContext,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    time::{SystemTime, UNIX_EPOCH},
};

fn local_target<'a>(
    bindings: &'a [Arc<BoundOwner>],
    id: &str,
    scope: Option<&DeliveryPeer>,
) -> Result<Option<(&'a BoundOwner, String, DeliveryPeer)>, &'static str> {
    let mut found = None;
    for b in bindings {
        if scope.is_some_and(|t| {
            super::owner_multi::canonical_host_id(&t.host_id)
                != super::owner_multi::canonical_host_id(&b.instance.node.0)
                || t.harness != b.harness
        }) {
            continue;
        }
        match authorize_reference(&b.identity, &b.policy, &b.instance, id) {
            Ok((canonical, address, _)) => {
                if found.is_some() {
                    return Err("ambiguous_native_identity");
                }
                let target = DeliveryPeer {
                    host_id: b.instance.node.0.clone(),
                    harness: b.harness.clone(),
                    native_session_id: address.native_session_id,
                };
                if scope.is_some_and(|t| {
                    super::owner_multi::canonical_host_id(&t.host_id)
                        != super::owner_multi::canonical_host_id(&target.host_id)
                        || t.harness != target.harness
                        || t.native_session_id != target.native_session_id
                }) {
                    continue;
                }
                found = Some((b.as_ref(), canonical.0, target));
            }
            Err("unauthorized") => {}
            Err(code) => return Err(code),
        }
    }
    Ok(found)
}

/// Peer routes are configured by the trusted compatibility launcher, not by an
/// MCP caller. A configured owner route is sufficient ownership evidence to
/// persist a pin; it is not evidence that an observation is currently available.
fn trusted_peer_hosts() -> BTreeSet<String> {
    std::env::var("HERDER_EXPORT_PEERS")
        .ok()
        .and_then(|raw| serde_json::from_str::<serde_json::Map<String, Value>>(&raw).ok())
        .map(|routes| {
            routes
                .keys()
                .map(|host| super::owner_multi::canonical_host_id(host).to_owned())
                .collect()
        })
        .unwrap_or_default()
}
async fn observe(
    bindings: &[Arc<BoundOwner>],
    target: &DeliveryPeer,
    ctx: RequestContext<RoleServer>,
) -> Result<Value, String> {
    if !bindings.iter().any(|b| b.instance.node.0 == target.host_id) {
        return Err("owner_unreachable".into());
    }
    let (owner, canonical, _) = local_target(bindings, &target.native_session_id, Some(target))?
        .ok_or("session_unavailable")?;
    if !owner.adapter_available {
        return Err("owner_unreachable".into());
    }
    let args = json!({"session_ref":canonical});
    let request = CallToolRequestParams::new("session_watch_snapshot")
        .with_arguments(args.as_object().unwrap().clone());
    let CallToolResponse::Complete(result) = owner
        .server
        .call_tool(request, ctx)
        .await
        .map_err(|_| "owner_read_unavailable")?
    else {
        return Err("invalid_owner_response".into());
    };
    let data = result.structured_content.ok_or("invalid_owner_response")?;
    if result.is_error == Some(true) {
        return Err(data["code"]
            .as_str()
            .unwrap_or("owner_read_unavailable")
            .into());
    }
    Ok(data)
}
pub(super) async fn call(
    bindings: &[Arc<BoundOwner>],
    request: CallToolRequestParams,
    ctx: RequestContext<RoleServer>,
) -> CallToolResponse {
    let tool_name = request.name.to_string();
    let requested_list = request
        .arguments
        .as_ref()
        .and_then(|args| args.get("list"))
        .and_then(Value::as_str)
        .unwrap_or("default")
        .to_owned();
    let result = async {
        let tool = request.name.to_string();
        let args = Value::Object(request.arguments.unwrap_or_default());
        let catalog::Request::Watch(action) = catalog::dispatch(&tool, args)
            .map_err(|_| "invalid_watch_request")?
            .request
        else {
            return Err("invalid_watch_request");
        };
        let list = list_name(&action)?;
        let target = match &action {
            Watch::Pin {
                target: Some(t),
                session_id: None,
                ..
            } => Some(t.clone()),
            Watch::Pin {
                session_id: Some(id),
                target: None,
                ..
            } => Some(
                local_target(bindings, id, None)?
                    .ok_or("session_unavailable")?
                    .2,
            ),
            Watch::Pin { .. } => return Err("specify_one_session"),
            _ => None,
        };
        let home = &bindings[0];
        // A pin is an owner-private reference. An explicit target therefore needs the same
        // owner-scope authorization as an observation before it is persisted;
        // unpin and mark_reported remain no-ops for unknown stored pins.
        if let (Watch::Pin { .. }, Some(target)) = (&action, &target) {
            let peer_configured = trusted_peer_hosts()
                .contains(super::owner_multi::canonical_host_id(&target.host_id));
            let locally_verified =
                local_target(bindings, &target.native_session_id, Some(target))?.is_some();
            if !(peer_configured || locally_verified) {
                return Err("invalid_target");
            }
        }
        let authority = ScopedAuthority::new(
            home.policy.db.clone(),
            home.policy.gate.clone(),
            home.policy.generation.clone(),
        )
        .map_err(|_| "watch_store_unavailable")?;
        let authority = authority.with_caller_session(home.caller_session.clone());
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "clock_unavailable")?
            .as_millis() as i64;
        let selection = match &action {
            Watch::List { scope, .. }
            | Watch::Status { scope, .. }
            | Watch::MarkReported { scope, .. }
                if scope.is_some() || home.caller_session.is_some() =>
            {
                let scope = match scope.as_deref().unwrap_or("mine") {
                    "mine" => Scope::Mine,
                    "tree" => Scope::Tree,
                    "all" => Scope::All,
                    _ => return Err("unsupported_scope"),
                };
                implicit_targets(
                    scope,
                    home.caller_session.as_ref(),
                    &owned_attribution_rows(&authority, bindings)?,
                )
            }
            _ => Vec::new(),
        };
        let pins = authority.watch_pins(&home.identity, &action, target, now, &selection)?;
        if let Watch::Status {
            stalled_minutes, ..
        } = &action
        {
            let minutes = stalled_minutes.unwrap_or(30);
            if minutes == 0 || minutes > 525600 {
                return Err("invalid_stalled_minutes");
            }
            let total = pins.len();
            let observations = pins
                .into_iter()
                .take(herder::application::scoped_stop::watchlist::PIN_LIMIT)
                .map(|pin| {
                    let ctx = ctx.clone();
                    async move {
                        let mut snapshot = observe(bindings, &pin.target, ctx.clone()).await;
                        for delay in [20, 50, 100] {
                            if snapshot.as_ref().err().map(String::as_str) != Some("scope_busy") {
                                break;
                            }
                            tokio::time::sleep(std::time::Duration::from_millis(delay)).await;
                            snapshot = observe(bindings, &pin.target, ctx.clone()).await;
                        }
                        let data = herder::application::scoped_stop::watchlist::observation_result(
                            snapshot,
                        );
                        (pin, data)
                    }
                });
            let (mut observations, plans) = tokio::join!(
                futures_util::future::join_all(observations),
                herder::application::model_quotas::read()
            );
            let policy = super::registry_cleanup::Policy::load();
            for (_, snapshot) in &mut observations {
                policy.mark(snapshot, now);
            }
            let mut status = herder::application::scoped_stop::watchlist::with_plan_summary(
                report(list, observations, minutes, now),
                &plans,
            );
            if total > herder::application::scoped_stop::watchlist::PIN_LIMIT {
                status["scope"] =
                    json!({"complete":false,"count":total,"limitations":["status row limit"]});
            }
            let warnings = source_warnings(
                bindings
                    .iter()
                    .filter(|b| !b.adapter_available)
                    .map(|b| b.instance.instance_id.as_str()),
            );
            if !warnings.is_empty() {
                status["warnings"] = json!(warnings);
                status["scope"]["complete"] = json!(false);
            }
            Ok(status)
        } else {
            Ok(json!({"list":list,"pins":pins}))
        }
    }
    .await;
    match result {
        Ok(v) => CallToolResult::structured(v),
        Err(code) => match unavailable_status(&tool_name, &requested_list, code) {
            Some(value) => CallToolResult::structured(value),
            None => CallToolResult::structured_error(json!({"code":code,"effect":"none"})),
        },
    }
    .into()
}

fn unavailable_status(tool: &str, list: &str, code: &str) -> Option<Value> {
    (tool == "watch_status" && code == "watch_store_unavailable").then(|| {
        json!({
            "list": list, "pins": [], "attention": [], "counts": {}, "interfaces": [],
            "summary": "Watch store unavailable; results may be incomplete.",
            "scope": {"count": 0, "complete": false, "limitations": ["watch store unavailable"]},
            "warnings": ["watch store unavailable"]
        })
    })
}

fn source_warnings<'a>(sources: impl IntoIterator<Item = &'a str>) -> Vec<String> {
    sources
        .into_iter()
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|id| format!("{id} unavailable"))
        .collect()
}

fn owned_attribution_rows(
    authority: &ScopedAuthority,
    bindings: &[Arc<BoundOwner>],
) -> Result<Vec<OwnedAttribution>, &'static str> {
    let mut seen = std::collections::HashSet::new();
    let mut rows = Vec::new();
    for binding in bindings.iter().take(256) {
        let registry = super::owner_reads::registered_corpus(
            &binding.identity,
            &binding.policy,
            &binding.instance,
        )?;
        for (session, address) in registry.sessions {
            let target = DeliveryPeer {
                host_id: binding.instance.node.0.clone(),
                harness: binding.harness.clone(),
                native_session_id: address.native_session_id.clone(),
            };
            if !seen.insert(target.clone()) {
                continue;
            }
            let record = authority
                .read_attribution(&binding.identity, &binding.policy.principal, &session.0)?
                .unwrap_or_default();
            {
                rows.push(OwnedAttribution {
                    target,
                    session_ref: session.0,
                    record,
                });
            }
        }
    }
    Ok(rows)
}

#[cfg(test)]
mod fail_open_tests {
    use super::*;

    #[test]
    fn unavailable_sources_warn_once() {
        assert_eq!(
            source_warnings(["b", "a", "b"]),
            ["a unavailable", "b unavailable"]
        );
        assert!(source_warnings([]).is_empty());
    }

    #[test]
    fn only_status_store_failures_return_an_incomplete_report() {
        let fallback =
            unavailable_status("watch_status", "default", "watch_store_unavailable").unwrap();
        assert_eq!(fallback["pins"], json!([]));
        assert_eq!(fallback["scope"]["complete"], false);
        assert!(unavailable_status("watch_pin", "default", "watch_store_unavailable").is_none());
        assert!(unavailable_status("watch_status", "default", "unauthorized").is_none());
    }
}
