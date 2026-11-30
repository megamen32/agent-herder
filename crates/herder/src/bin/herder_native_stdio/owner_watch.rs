//! Compose owner-private state with freshly authorized local or peer observations.
use super::{owner_opencode::BoundOwner, owner_reads::authorize_reference};
use herder::{
    application::scoped_stop::{
        ScopedAuthority,
        watchlist::{list_name, report},
    },
    mcp::catalog::{self, DeliveryPeer, Watch},
};
use rmcp::{
    RoleServer, ServerHandler,
    model::{CallToolRequestParams, CallToolResponse, CallToolResult},
    service::RequestContext,
};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

fn local_target<'a>(
    bindings: &'a [BoundOwner],
    id: &str,
    scope: Option<&DeliveryPeer>,
) -> Result<Option<(&'a BoundOwner, String, DeliveryPeer)>, &'static str> {
    let mut found = None;
    for b in bindings {
        if scope.is_some_and(|t| t.host_id != b.instance.node.0 || t.harness != b.harness) {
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
                if scope.is_some_and(|t| t != &target) {
                    continue;
                }
                found = Some((b, canonical.0, target));
            }
            Err("unauthorized") => {}
            Err(code) => return Err(code),
        }
    }
    Ok(found)
}
async fn observe(
    bindings: &[BoundOwner],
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
    let args = json!({"action":"watch_snapshot","session_ref":canonical});
    let request =
        CallToolRequestParams::new("session").with_arguments(args.as_object().unwrap().clone());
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
    bindings: &[BoundOwner],
    request: CallToolRequestParams,
    ctx: RequestContext<RoleServer>,
) -> CallToolResponse {
    let result = async {
        let args = Value::Object(request.arguments.unwrap_or_default());
        let catalog::Request::Watch(action) = catalog::dispatch("watch", args)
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
        let authority = ScopedAuthority::new(
            home.policy.db.clone(),
            home.policy.gate.clone(),
            home.policy.generation.clone(),
        )
        .map_err(|_| "watch_store_unavailable")?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| "clock_unavailable")?
            .as_millis() as i64;
        let pins = authority.watch_pins(&home.identity, &action, target, now)?;
        if let Watch::Status {
            stalled_minutes, ..
        } = &action
        {
            let minutes = stalled_minutes.unwrap_or(30);
            if minutes == 0 || minutes > 525600 {
                return Err("invalid_stalled_minutes");
            }
            let observations = pins.into_iter().map(|pin| {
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
                    let data =
                        herder::application::scoped_stop::watchlist::observation_result(snapshot);
                    (pin, data)
                }
            });
            let (observations, plans) = tokio::join!(
                futures_util::future::join_all(observations),
                herder::application::model_quotas::read()
            );
            Ok(
                herder::application::scoped_stop::watchlist::with_plan_summary(
                    report(list, observations, minutes, now),
                    &plans,
                ),
            )
        } else {
            Ok(json!({"list":list,"pins":pins}))
        }
    }
    .await;
    match result {
        Ok(v) => CallToolResult::structured(v),
        Err(code) => CallToolResult::structured_error(json!({"code":code,"effect":"none"})),
    }
    .into()
}
