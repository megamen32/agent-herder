//! Several existing AHAP instances behind one native MCP process.
//! Each binding retains its own trusted authority, account state and grants.
use super::{
    owner_launch, owner_native_opencode,
    owner_opencode::{self, BoundOwner},
    scoped_profile::OpenedOwner,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use herder::{
    application::scoped_stop::{
        create_prompt::FreshSessionGrantPolicy, mcp_task_server::ScopedTaskServer,
    },
    domain::address::SessionRef,
    workflows::WorkflowApplication,
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, GetTaskParams, GetTaskResult,
        ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerConfig,
    },
    service::RequestContext,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, collections::HashSet, sync::Arc};

#[path = "owner_fleet.rs"]
mod owner_fleet;

struct MultiOwner {
    bindings: Arc<Vec<BoundOwner>>,
}
#[path = "owner_multi/host_identity.rs"]
mod host_identity;
pub(super) use host_identity::canonical_host_id;

#[path = "wait_routes.rs"]
mod wait_routes;

impl MultiOwner {
    async fn route_call(
        &self,
        request: CallToolRequestParams,
        mut ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.clone().unwrap_or_default();
        let route_name = herder::mcp::catalog::routed_tool(request.name.as_ref());
        let route_action = routed_action_for(request.name.as_ref(), Some(&args));
        if route_name == "discover" && route_action.as_deref() == Some("model_quotas") {
            if herder::mcp::catalog::dispatch("discover_model_quotas", json!({})).is_err() {
                return Ok(denied("invalid_request"));
            }
            return Ok(
                CallToolResult::structured(herder::application::model_quotas::read().await).into(),
            );
        }
        if route_name == "watch" {
            return Ok(super::owner_watch::call(&self.bindings, request, ctx).await);
        }
        // `wait action=await` names its owner inside `target`, not at top level.
        if let Some(route) = await_route(request.name.as_ref(), Some(&args)) {
            let binding = match route {
                AwaitRoute::Instance(instance) => self.by_instance(&instance).ok(),
                AwaitRoute::Session(session) => self.by_session(&session).ok(),
                AwaitRoute::Workflow(run_id) => {
                    use herder::mcp::await_turn;
                    use std::time::Duration;
                    let begun = tokio::time::Instant::now();
                    let timeout = args.get("timeout_ms").and_then(|value| {
                        herder::mcp::lax_int::lax_int(value.clone()).ok().flatten()
                    });
                    let limit = Duration::from_millis(await_turn::timeout_ms(timeout));
                    let deadline = begun + limit;
                    let bindings = self.bindings.clone();
                    let lookup_id = run_id.clone();
                    let lookup =
                        tokio::task::spawn_blocking(move || workflow_owner(&bindings, &lookup_id));
                    let results = tokio::select! {
                        _ = ctx.ct.cancelled() => return Ok(denied("cancelled")),
                        results = tokio::time::timeout_at(deadline, lookup) => results,
                    };
                    let Ok(results) = results else {
                        return Ok(CallToolResult::structured(await_turn::timed_out(
                            &herder::mcp::catalog::AwaitKind::WorkflowRun {
                                run_id,
                                instance_ref: None,
                            },
                            begun.elapsed().as_millis() as u64,
                            &Value::Null,
                        ))
                        .into());
                    };
                    let Some(owner) = results
                        .ok()
                        .flatten()
                        .and_then(|id| self.by_instance(&id).ok())
                        .filter(|binding| binding.workflow_engine)
                    else {
                        return Ok(CallToolResult::structured_error(json!({
                            "code":"instance_or_session_required", "effect":"none",
                            "message":"Cannot identify one workflow owner; pass target.instance_ref."
                        })).into());
                    };
                    let mut request = request;
                    if timeout.is_some() || args.get("timeout_ms").is_none_or(Value::is_null) {
                        let mut args = args;
                        args.insert(
                            "timeout_ms".into(),
                            json!(limit.saturating_sub(begun.elapsed()).as_millis().max(1) as u64),
                        );
                        request.arguments = Some(args);
                    }
                    return owner.server.call_tool(request, ctx).await;
                }
            };
            return match binding {
                Some(binding) => binding.server.call_tool(request, ctx).await,
                None => Ok(denied("instance_or_session_required")),
            };
        }
        if let Some(session) = register_route(request.name.as_ref(), Some(&args)) {
            return match self.by_session(&session) {
                Ok(binding) => binding.server.call_tool(request, ctx).await,
                Err(_) => Ok(denied("instance_or_session_required")),
            };
        }
        let cloud_create = route_name == "create" && route_action.as_deref() == Some("cloud");
        if self.bindings.len() == 1 || route_name == "accounts" || cloud_create {
            return self.primary().server.call_tool(request, ctx).await;
        }
        let queue = route_name == "session"
            && matches!(route_action.as_deref(), Some("queue_get" | "queue_resume"));
        if queue || route_name == "export" {
            let Some(id) = args
                .get("sessionId")
                .or_else(|| args.get("session_ref"))
                .and_then(Value::as_str)
            else {
                return Ok(denied("invalid_request"));
            };
            let host = args.get("hostId").and_then(Value::as_str);
            let mut selected = None;
            for binding in self.bindings.iter() {
                if queue && !super::owner_enroll::profiles::profile(&binding.harness).native_queue {
                    continue;
                }
                if host.is_some_and(|h| {
                    canonical_host_id(h) != canonical_host_id(&binding.instance.node.0)
                }) {
                    continue;
                }
                match super::owner_reads::authorize_reference(
                    &binding.identity,
                    &binding.policy,
                    &binding.instance,
                    id,
                ) {
                    Ok(_) => {
                        if selected.is_some() {
                            return Ok(denied("ambiguous_native_identity"));
                        }
                        selected = Some(binding);
                    }
                    Err("unauthorized") => {}
                    Err(code) => return Ok(denied(code)),
                }
            }
            let Some(binding) = selected else {
                return Ok(denied("session_unavailable"));
            };
            if !binding.adapter_available {
                let mut value = json!({
                    "code":"owner_adapter_unavailable",
                    "host":binding.instance.node.0,
                    "effect":"none"
                });
                if let Some(reason) = binding.startup_reason.as_deref() {
                    value["reason"] = json!(reason);
                }
                return Ok(CallToolResult::structured_error(value).into());
            }
            return binding.server.call_tool(request, ctx).await;
        }
        if route_name == "deliver"
            && route_action.is_none()
            && let Some(target) = args.get("target")
        {
            let Some(host) = target.get("hostId").and_then(Value::as_str) else {
                return Ok(denied("invalid_target"));
            };
            let Some(harness) = target.get("harness").and_then(Value::as_str) else {
                return Ok(denied("invalid_target"));
            };
            let Some(native_session_id) = target.get("nativeSessionId").and_then(Value::as_str)
            else {
                return Ok(denied("invalid_target"));
            };
            let host = canonical_host_id(host);
            let candidates: Vec<_> = self
                .bindings
                .iter()
                .filter(|binding| {
                    canonical_host_id(&binding.instance.node.0) == host
                        && binding.harness == harness
                })
                .collect();
            if candidates.is_empty() {
                return Ok(denied("owner_profile_mismatch"));
            }
            if candidates.len() == 1 {
                return candidates[0].server.call_tool(request, ctx).await;
            }

            // All bindings share one ACL-checked registry. Resolve once and
            // select its exact instance from the matching host and harness.
            let mut resolve_args = serde_json::Map::new();
            resolve_args.insert("harness".into(), json!(harness));
            resolve_args.insert("native_session_id".into(), json!(native_session_id));
            resolve_args.insert("node_ref".into(), json!(host));
            let resolve =
                CallToolRequestParams::new("session_resolve").with_arguments(resolve_args);
            let resolved = candidates[0].server.call_tool(resolve, ctx.clone()).await?;
            let CallToolResponse::Complete(result) = &resolved else {
                return Ok(denied("native_session_not_registered"));
            };
            if result.is_error == Some(true) {
                return Ok(resolved);
            }
            let instance = result
                .structured_content
                .as_ref()
                .and_then(|value| value["owner"]["instance_ref"].as_str());
            return match candidates
                .into_iter()
                .find(|binding| Some(binding.instance.instance_id.as_str()) == instance)
            {
                Some(binding) => binding.server.call_tool(request, ctx).await,
                None => Ok(denied("native_session_not_registered")),
            };
        }
        if route_name == "session" && route_action.as_deref() == Some("resolve") {
            // The shared registry resolves exact canonical metadata with fresh ACLs.
            return self.primary().server.call_tool(request, ctx).await;
        }
        if let Some(instance) = args.get("instance_ref").and_then(Value::as_str) {
            let Ok(binding) = self.by_instance(instance) else {
                return Ok(denied("invalid_instance"));
            };
            return binding.server.call_tool(request, ctx).await;
        }
        if let Some(session) = args.get("session_ref").and_then(Value::as_str) {
            if route_name == "session" && route_action.as_deref() == Some("status") {
                return self.route_native_reference(request, ctx).await;
            }
            if route_name == "session"
                && matches!(
                    route_action.as_deref(),
                    Some("recent") | Some("context") | Some("messages")
                )
            {
                return self.route_native_reference(request, ctx).await;
            }
            if matches!(route_name, "automation" | "wait")
                && herder::application::claude_web_parent::cloud_wait_session(session).is_some()
            {
                return self.bindings[0].server.call_tool(request, ctx).await;
            }
            // Callers often hold the native id (`ses_…`, a thread uuid) from a
            // harness or a list row. Resolve it to the canonical session_ref
            // when exactly one registered session has that native id.
            let session = session.to_owned();
            let canonical = match self.by_session(&session) {
                Ok(_) => None,
                Err(_) if !session.starts_with("session:") => {
                    self.resolve_native(&session, &ctx).await
                }
                Err(_) => None,
            };
            let mut request = request;
            if let Some(canonical) = &canonical
                && let Some(arguments) = request.arguments.as_mut()
            {
                arguments.insert("session_ref".into(), json!(canonical));
            }
            let session = canonical.unwrap_or(session);
            let Ok(binding) = self.by_session(&session) else {
                return Ok(denied("session_unavailable"));
            };
            return binding.server.call_tool(request, ctx).await;
        }
        if route_name == "automation" && route_action.as_deref() == Some("wait_status") {
            let mut routed = Value::Object(args.clone());
            routed
                .as_object_mut()
                .expect("object arguments")
                .remove("action");
            let dispatched = herder::mcp::catalog::dispatch("automation_wait_status", routed);
            let Ok(herder::mcp::catalog::Dispatched {
                request:
                    herder::mcp::catalog::Request::Automation(
                        herder::mcp::catalog::Automation::WaitStatus {
                            harness, node_ref, ..
                        },
                    ),
                ..
            }) = dispatched
            else {
                return Ok(denied("invalid_request"));
            };
            let mut mapped = Vec::new();
            let mut count = 0usize;
            let mut observed = None;
            let mut blocking_unmapped = None;
            let mut migration_authorities = Vec::new();
            for binding in self.bindings.iter() {
                if binding.harness != harness
                    || node_ref
                        .as_ref()
                        .is_some_and(|n| n != &binding.instance.node.0)
                {
                    continue;
                }
                count += 1;
                let result = binding
                    .server
                    .call_tool(request.clone(), ctx.clone())
                    .await?;
                let CallToolResponse::Complete(result) = result else {
                    return Ok(denied("process_wait_unavailable"));
                };
                if result.is_error == Some(true) {
                    return Ok(result.into());
                }
                let Some(value) = result.structured_content else {
                    return Ok(denied("process_wait_unavailable"));
                };
                if value.get("version") != Some(&json!(1))
                    || value.get("configured") != Some(&Value::Bool(true))
                    || value.get("complete") != Some(&Value::Bool(true))
                    || value.get("blocked").and_then(Value::as_bool).is_none()
                    || value.get("mapped").and_then(Value::as_bool).is_none()
                    || value.get("observedAt").and_then(Value::as_str).is_none()
                {
                    return Ok(denied("process_wait_unavailable"));
                }
                observed = value.get("observedAt").cloned();
                let Some(proof) = value.get("migration") else {
                    return Ok(denied("legacy_migration_unavailable"));
                };
                if proof.get("configured") == Some(&Value::Bool(true)) {
                    migration_authorities.push(proof.clone());
                } else if proof.get("configured") != Some(&Value::Bool(false))
                    || proof.get("required_epoch") != Some(&Value::Null)
                {
                    return Ok(denied("legacy_migration_unavailable"));
                }
                if value.get("mapped") == Some(&Value::Bool(true)) {
                    mapped.push(value)
                } else if value.get("blocked") == Some(&Value::Bool(true)) {
                    blocking_unmapped = Some(value)
                }
            }
            if count == 0 {
                return Ok(denied("harness_authority_not_configured"));
            }
            let mut value = if mapped.len() > 1 {
                json!({"version":1,"configured":true,"complete":true,"blocked":true,"reason":"ambiguous_native_session",
                    "mapped":true,"sessionRefs":[],"ruleRefs":[],"observedAt":observed})
            } else if let Some(value) = blocking_unmapped {
                value
            } else if let Some(value) = mapped.pop() {
                value
            } else {
                json!({"version":1,"configured":true,"complete":true,"blocked":false,"reason":"native_session_not_registered",
                    "mapped":false,"sessionRefs":[],"ruleRefs":[],"observedAt":observed})
            };
            value["migration_authorities"] = json!(migration_authorities);
            return Ok(CallToolResult::structured(value).into());
        }
        // Process rule refs are located in the exact owner authority. No
        // adapter request or native session probe is used for this routing.
        if route_name == "automation"
            && let Some(rule_ref) = args.get("rule_ref").and_then(Value::as_str)
            && (rule_ref.starts_with("process-rule:")
                || rule_ref.starts_with("wait-rule:")
                || rule_ref.starts_with("autopilot-rule:"))
        {
            let mut selected = None;
            for binding in self.bindings.iter() {
                if let Some(pilot) = &binding.autopilot
                    && pilot.owns_rule(rule_ref).map_err(|_| unavailable())?
                {
                    if selected.is_some() {
                        return Ok(denied("ambiguous_automation_rule"));
                    }
                    selected = Some(binding);
                }
                if rule_ref.starts_with("wait-rule:")
                    && binding
                        .waits
                        .owns_rule(&binding.policy.principal.0, rule_ref)
                        .map_err(|_| unavailable())?
                {
                    if selected.is_some() {
                        return Ok(denied("ambiguous_automation_rule"));
                    }
                    selected = Some(binding);
                }
                if let Some(process) = &binding.process
                    && process
                        .owns_rule(&binding.policy.principal.0, rule_ref)
                        .map_err(|_| unavailable())?
                {
                    if selected.is_some() {
                        return Ok(denied("ambiguous_process_rule"));
                    }
                    selected = Some(binding);
                }
            }
            let Some(binding) = selected else {
                return Ok(denied("rule_not_found"));
            };
            return binding.server.call_tool(request, ctx).await;
        }
        if route_name == "resource" {
            if route_action.as_deref() == Some("bind") {
                let Some(execution) = args.get("execution_ref").and_then(Value::as_str) else {
                    return Ok(denied("execution_ref_required"));
                };
                let Some(process) = &self.primary().process else {
                    return Ok(denied("process_runtime_not_configured"));
                };
                let Some(session) = process
                    .execution_session(&self.primary().policy.principal.0, execution)
                    .map_err(|_| unavailable())?
                else {
                    return Ok(denied("execution_unavailable"));
                };
                let Ok(binding) = self.by_session(&session) else {
                    return Ok(denied("session_unavailable"));
                };
                return binding.server.call_tool(request, ctx).await;
            }
            // All configured owners share one launcher-pinned resource authority
            // and one authenticated principal (validated by serve).
            return self.primary().server.call_tool(request, ctx).await;
        }
        // A completion callback routes only through its exact registered child.
        // The selected authority verifies the rule's parent/child binding.
        if route_name == "automation" && route_action.as_deref() == Some("reconcile") {
            let Some(child) = args.get("child_ref").and_then(Value::as_str) else {
                return Ok(denied("child_binding_required"));
            };
            let Ok(binding) = self.by_session(child) else {
                return Ok(denied("session_unavailable"));
            };
            return binding.server.call_tool(request, ctx).await;
        }
        if herder::mcp::catalog::COORDINATION_TOOLS.contains(&route_name) {
            return self.primary().server.call_tool(request, ctx).await;
        }
        let action = route_action.as_deref().unwrap_or("");
        if route_name == "session" && action == "context" {
            // A shared account can invoke this core from several conversations.
            // Neither the first configured profile nor a previous registration
            // is proof of the current caller's conversation.
            return Ok(CallToolResult::structured_error(json!({
                "code":"self_binding_required","effect":"none",
                "message":"The caller conversation is not bound to this connection.",
                "correction":"Register the exact native session and pass its session_ref to session.context."
            })).into());
        }
        let indexed = route_name == "search"
            && (action == "indexed"
                || args.contains_key("mode")
                || args.get("scope") == Some(&json!("indexed")));
        if (route_name == "search" && action == "search" && !indexed)
            || (route_name == "sessions" && action == "list")
        {
            let node = args.get("node_ref").and_then(Value::as_str);
            let mut owners = self
                .bindings
                .iter()
                .filter(|binding| node.is_none_or(|node| node == binding.instance.node.0));
            if let Some(owner) = owners.next()
                && owners.next().is_none()
            {
                return owner.server.call_tool(request, ctx).await;
            }
        }
        // Instance-scoped listings without instance_ref go to the bindings that
        // serve the tool. One candidate answers; several stay an explicit error.
        if is_instance_scoped_listing(route_name) {
            let candidates: Vec<_> = self
                .bindings
                .iter()
                .filter(|binding| {
                    binding.adapter_available
                        && serves_listing(route_name, binding.workflow_engine, &binding.harness)
                })
                .collect();
            return match candidates.as_slice() {
                [one] => one.server.call_tool(request, ctx).await,
                [] => Ok(denied("instance_or_session_required")),
                _ => Ok(CallToolResult::structured_error(json!({
                    "code":"instance_or_session_required","effect":"none",
                    "message":"Several instances serve this listing; pass instance_ref.",
                    "candidates":candidates.iter().map(|binding| json!({
                        "instance_ref":binding.instance.instance_id,"harness":binding.harness
                    })).collect::<Vec<_>>()
                }))
                .into()),
            };
        }
        let field = match (route_name, action) {
            _ if indexed => "results",
            ("discover", "nodes") => "nodes",
            ("discover", "instances") => "instances",
            ("discover", "projects") => "projects",
            ("sessions", "list") => "sessions",
            ("search", "search") => "hits",
            ("automation", "list") => "rules",
            _ => return Ok(denied("instance_or_session_required")),
        };
        let node = args.get("node_ref").and_then(Value::as_str);
        let paged_search = (field == "hits" && !indexed) || field == "sessions";
        if field == "sessions" {
            ctx.extensions.insert(herder::mcp::transport::FleetSnapshot);
        }
        let mut source_request = request.clone();
        if paged_search && let Some(arguments) = source_request.arguments.as_mut() {
            arguments.remove("cursor");
        }
        let mut rows = Vec::new();
        let mut sources = Vec::new();
        let mut complete = true;
        let mut total_hits = 0u64;
        let mut has_more = false;
        let reads = self
            .bindings
            .iter()
            .filter(|binding| {
                let caps = super::owner_enroll::profiles::profile(&binding.harness);
                node.is_none_or(|node| node == binding.instance.node.0)
                    && (!indexed || caps.indexed_search)
            })
            .map(|binding| {
                let call = binding.server.call_tool(source_request.clone(), ctx.clone());
                async move { (binding, call.await) }
            });
        let mut failed_sources = Vec::new();
        'owners: for (binding, result) in futures_util::future::join_all(reads).await {
            let result = match result {
                Ok(CallToolResponse::Complete(result)) => result,
                _ if field == "sessions" => {
                    complete = false;
                    if let Some(source) = owner_fleet::unavailable_source(binding, Some(&json!({"code":"source_unavailable"}))) {
                        failed_sources.push(source);
                    }
                    continue;
                }
                Err(error) => return Err(error),
                _ => return Err(unavailable()),
            };
            if result.is_error == Some(true) {
                if let Some(source) = owner_fleet::unavailable_source(binding, result.structured_content.as_ref()) {
                    complete = false;
                    failed_sources.push(source);
                    continue;
                }
                return Ok(result.into());
            }
            let Some(mut data) = result.structured_content else {
                return Err(unavailable());
            };
            if paged_search {
                let mut count = 0;
                while let Some(cursor) = data["next_cursor"].as_str().map(str::to_owned) {
                    count += 1;
                    if count > 41 {
                        return Ok(denied("invalid_cursor"));
                    }
                    let mut next = source_request.clone();
                    next.arguments
                        .get_or_insert_default()
                        .insert("cursor".into(), json!(cursor));
                    let CallToolResponse::Complete(result) =
                        binding.server.call_tool(next, ctx.clone()).await?
                    else {
                        return Err(unavailable());
                    };
                    if result.is_error == Some(true) {
                        if let Some(source) = owner_fleet::unavailable_source(binding, result.structured_content.as_ref()) {
                            complete = false;
                            failed_sources.push(source);
                            continue 'owners;
                        }
                        return Ok(result.into());
                    }
                    let Some(next) = result.structured_content else {
                        return Err(unavailable());
                    };
                    let Some(items) = next[field].as_array() else {
                        return Err(unavailable());
                    };
                    let Some(all) = data[field].as_array_mut() else {
                        return Err(unavailable());
                    };
                    all.extend(items.iter().cloned());
                    data["next_cursor"] = next["next_cursor"].clone();
                    data["complete"] = next["complete"].clone();
                }
            }
            super::registry_cleanup::maintain(binding, &mut data, &ctx, field, &args).await;
            let Some(items) = data.get(field).and_then(Value::as_array) else {
                return Err(unavailable());
            };
            let item_count = items.len();
            for item in items {
                if !rows.contains(item) {
                    rows.push(item.clone());
                }
            }
            complete &= binding.adapter_available
                && if paged_search && field == "hits" {
                    data.get("coverage") == Some(&json!("complete"))
                } else {
                    data.get("complete") == Some(&Value::Bool(true))
                };
            total_hits += data.get("total_hits").and_then(Value::as_u64).unwrap_or(0);
            has_more |= data.get("has_more") == Some(&Value::Bool(true));
            if let Some(object) = data.as_object_mut() {
                object.remove(field);
                object.insert(format!("{field}_count"), json!(item_count));
            }
            sources.push(json!({"instance_ref":binding.instance.instance_id,"result":data}));
        }
        if field != "sessions" && sources.is_empty() && !failed_sources.is_empty() {
            return Ok(CallToolResult::structured_error(json!({
                "code":"fleet_read_unavailable","effect":"none","sources":failed_sources,
                "message":"No configured instance returned a verified read result.",
            }))
            .into());
        }
        sources.extend(failed_sources);
        super::chat_registry::project(&self.bindings, field, &args, &mut rows, &mut sources);
        if paged_search {
            let mut scope = args.clone();
            let cursor = scope.remove("cursor");
            let snapshot = URL_SAFE_NO_PAD.encode(Sha256::digest(json!([&self.primary().policy.principal.0, scope, &rows, owner_fleet::snapshot_sources(&sources)]).to_string().as_bytes()));
            let offset = if let Some(cursor) = cursor.filter(|v| !v.is_null()) {
                let Some(offset) = owner_fleet::offset(&cursor, &snapshot, rows.len()) else {
                    return Ok(denied("invalid_cursor"));
                };
                offset
            } else {
                0
            };
            let (total, end) = (rows.len(), offset.saturating_add(50).min(rows.len()));
            let next = (end < total).then(|| URL_SAFE_NO_PAD.encode(json!([snapshot, end]).to_string()));
            let mut result = json!({"total_hits":total,
                "coverage":if complete {"complete"} else {"partial"},"complete":complete && next.is_none(),
                "has_more":next.is_some(),"next_cursor":next,"scope":"configured_owner_instances","sources":sources});
            result[field] = json!(&rows[offset..end]);
            return Ok(CallToolResult::structured(result).into());
        }
        let mut value = json!({"complete":complete,"next_cursor":null,"scope":"configured_owner_instances", "sources":sources});
        if field == "rules" {
            let process_rows: Vec<_> = rows
                .iter()
                .filter(|row| row.get("kind").and_then(Value::as_str) == Some("process_completion"))
                .cloned()
                .collect();
            value["process_gauges"] = json!(herder::application::process_diagnostics::list_gauges(
                &process_rows,
                complete
            ));
        }
        value[field] = json!(rows);
        if indexed {
            let limit = args.get("limit").and_then(Value::as_u64).unwrap_or(12) as usize;
            let all = value["results"].as_array().unwrap();
            let mut results = Vec::new();
            for source in ["exact", "semantic"] {
                let mut stage: Vec<_> = all
                    .iter()
                    .filter(|r| r["source"] == source)
                    .cloned()
                    .collect();
                stage.sort_by(|a, b| {
                    b["score"]
                        .as_f64()
                        .partial_cmp(&a["score"].as_f64())
                        .unwrap_or(std::cmp::Ordering::Equal)
                });
                if stage.len() > limit {
                    has_more = true;
                    complete = false;
                }
                results.extend(stage.into_iter().take(limit));
            }
            value["mode"] = args.get("mode").cloned().unwrap_or(json!("hybrid"));
            if value["mode"] != "exact" {
                value["semantic"] = json!(if sources
                    .iter()
                    .any(|r| r.get("error").is_some() || r["result"]["semantic"] == "unavailable")
                {
                    "unavailable"
                } else {
                    "available"
                });
            }
            value["hits"] = json!(
                results
                    .iter()
                    .map(|r| json!({"session_ref":r["session_ref"],"excerpt":r["excerpt"]}))
                    .collect::<Vec<_>>()
            );
            value["results"] = json!(results);
            value["complete"] = json!(complete);
        }
        if field == "hits" || indexed {
            value["total_hits"] = json!(total_hits);
            value["has_more"] = json!(has_more);
            value["coverage"] = json!(if complete { "complete" } else { "partial" });
        }
        Ok(CallToolResult::structured(value).into())
    }
}

#[cfg(test)]
#[path = "owner_multi/disclosure_tests.rs"]
mod disclosure_tests;
#[path = "owner_multi/list_shape.rs"]
mod list_shape;
#[cfg(test)]
#[path = "owner_multi/list_shape_tests.rs"]
mod list_shape_tests;
#[path = "owner_multi/listing.rs"]
mod listing;
#[path = "owner_multi/owner_methods.rs"]
mod owner_methods;
#[path = "owner_multi/port.rs"]
mod port;
#[path = "owner_multi/routes.rs"]
mod routes;
#[path = "owner_multi/serve.rs"]
mod serve;
#[path = "owner_multi/server_handler.rs"]
mod server_handler;
#[cfg(test)]
#[path = "owner_multi/tests.rs"]
mod tests;
use port::*;
use routes::*;
pub use serve::{build_http, serve};
pub(super) use serve::serve_bindings;
use listing::*;
use list_shape::*;
