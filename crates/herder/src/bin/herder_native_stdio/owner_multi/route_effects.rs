//! Effects of the routed branches. Each function reads only what its branch
//! needs (owner lookups, ACL reads, owner calls), asks the pure `route_decide`
//! and `route_assemble` functions for the answer, and then performs the call.
//! Branch order is decided in `route_decide::branch`, not here.
use super::route_assemble::{
    classify_wait_status, invalid_request, model_quotas_arguments, owner_unavailable,
    wait_status_answer, wait_status_arguments, wait_status_target,
};
use super::route_decide::{
    BindingView, DeliverPlan, claim_unique, pick_resolved, session_candidates,
};
use super::*;

impl MultiOwner {
    pub(super) async fn switch_all(
        &self,
        targets: Vec<usize>,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let calls = targets.into_iter().map(|index| {
            let binding = &self.bindings[index];
            let instance_ref = binding.instance.instance_id.clone();
            let harness = binding.harness.clone();
            let call = binding.server.call_tool(request.clone(), ctx.clone());
            async move { (instance_ref, harness, call.await) }
        });
        let instances = futures_util::future::join_all(calls)
            .await
            .into_iter()
            .map(|(instance_ref, harness, result)| match result {
                Ok(CallToolResponse::Complete(answer)) => answer.structured_content.unwrap_or_else(|| json!({"instance_ref":instance_ref,"harness":harness,"error":"invalid_answer"})),
                Ok(_) | Err(_) => json!({"instance_ref":instance_ref,"harness":harness,"error":"source_unavailable"}),
            })
            .collect::<Vec<_>>();
        Ok(CallToolResult::structured(json!({"instances":instances})).into())
    }

    /// One pure view of every bound owner, built once per routed call.
    pub(super) fn views(&self) -> Vec<BindingView> {
        self.bindings
            .iter()
            .map(|binding| {
                let caps = super::super::owner_enroll::profiles::profile(&binding.harness);
                BindingView {
                    instance_id: binding.instance.instance_id.clone(),
                    node: binding.instance.node.0.clone(),
                    harness: binding.harness.clone(),
                    adapter_available: binding.adapter_available,
                    workflow_engine: binding.workflow_engine,
                    native_queue: caps.native_queue,
                    indexed_search: caps.indexed_search,
                }
            })
            .collect()
    }

    pub(super) async fn model_quotas(&self, args: Map<String, Value>) -> Result<CallToolResponse, ErrorData> {
        let Some((account, since)) = model_quotas_arguments(args) else {
            return Ok(invalid_request());
        };
        if let Some(account) = account {
            let answer = tokio::task::spawn_blocking(move || {
                herder::application::account_use::answer(&account, since.as_deref())
            })
            .await
            .unwrap_or_else(|_| json!({"error":"records_unavailable"}));
            return Ok(CallToolResult::structured(answer).into());
        }
        let (mut quotas, used) = tokio::join!(
            herder::application::model_quotas::read(),
            tokio::task::spawn_blocking(herder::application::account_use::week),
        );
        // ChatGPT keeps a tool list for days and drops arguments it does not know.
        if let (Some(quotas), Ok(used @ Value::Object(_))) = (quotas.as_object_mut(), used) {
            quotas.insert("accountUse".into(), used);
        }
        Ok(CallToolResult::structured(quotas).into())
    }

    /// Owner of a session by its exact grant. Missing or ambiguous is denied.
    pub(super) async fn call_session(
        &self,
        session: &str,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        match self.by_session(session) {
            Ok(binding) => binding.server.call_tool(request, ctx).await,
            Err(_) => Ok(denied("instance_or_session_required")),
        }
    }

    /// `wait action=await` on a workflow run: find its owner under a deadline,
    /// then call it with the remaining time.
    pub(super) async fn await_workflow(
        &self,
        run_id: String,
        request: CallToolRequestParams,
        args: Map<String, Value>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        use herder::mcp::await_turn;
        use std::time::Duration;
        let begun = tokio::time::Instant::now();
        let timeout = args
            .get("timeout_ms")
            .and_then(|value| herder::mcp::lax_int::lax_int(value.clone()).ok().flatten());
        let limit = Duration::from_millis(await_turn::timeout_ms(timeout));
        let deadline = begun + limit;
        let bindings = self.bindings.clone();
        let lookup_id = run_id.clone();
        let lookup = tokio::task::spawn_blocking(move || workflow_owner(&bindings, &lookup_id));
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
            }))
            .into());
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
        owner.server.call_tool(request, ctx).await
    }

    /// Queue and export: the one owner whose ACL authorizes the session answers.
    pub(super) async fn select_session(
        &self,
        queue: bool,
        session: &str,
        host: Option<&str>,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let views = self.views();
        let mut selected = None;
        for index in session_candidates(&views, queue, host) {
            let binding = &self.bindings[index];
            match super::super::owner_reads::authorize_reference(
                &binding.identity,
                &binding.policy,
                &binding.instance,
                session,
            ) {
                Ok(_) => match claim_unique(selected, index, "ambiguous_native_identity") {
                    Ok(index) => selected = Some(index),
                    Err(code) => return Ok(denied(code)),
                },
                Err("unauthorized") => {}
                Err(code) => return Ok(denied(code)),
            }
        }
        let Some(index) = selected else {
            return Ok(denied("session_unavailable"));
        };
        let binding = &self.bindings[index];
        if !binding.adapter_available {
            return Ok(owner_unavailable(
                &binding.instance.node.0,
                binding.startup_reason.as_deref(),
            ));
        }
        binding.server.call_tool(request, ctx).await
    }

    /// `deliver` with a structured target. Several owners on one host and
    /// harness are resolved once through the shared registry.
    pub(super) async fn deliver(
        &self,
        plan: DeliverPlan,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        match plan {
            DeliverPlan::Denied(code) => Ok(denied(code)),
            DeliverPlan::Call(index) => self.bindings[index].server.call_tool(request, ctx).await,
            DeliverPlan::Resolve {
                candidates,
                harness,
                native_session_id,
                host,
            } => {
                // All bindings share one ACL-checked registry. Resolve once and
                // select its exact instance from the matching host and harness.
                let mut resolve_args = serde_json::Map::new();
                resolve_args.insert("harness".into(), json!(harness));
                resolve_args.insert("native_session_id".into(), json!(native_session_id));
                resolve_args.insert("node_ref".into(), json!(host));
                let resolve =
                    CallToolRequestParams::new("session_resolve").with_arguments(resolve_args);
                let resolved = self.bindings[candidates[0]]
                    .server
                    .call_tool(resolve, ctx.clone())
                    .await?;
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
                match pick_resolved(&self.views(), &candidates, instance) {
                    Some(index) => self.bindings[index].server.call_tool(request, ctx).await,
                    None => Ok(denied("native_session_not_registered")),
                }
            }
        }
    }

    /// A session_ref: resolve a native id to its canonical ref when exactly
    /// one registered session has it, then call that session's owner.
    pub(super) async fn route_session_ref(
        &self,
        session: String,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let canonical = match self.by_session(&session) {
            Ok(_) => None,
            Err(_) if !session.starts_with("session:") => self.resolve_native(&session, &ctx).await,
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
        binding.server.call_tool(request, ctx).await
    }

    /// `automation wait_status`: ask every owner of the harness and merge the
    /// verdicts into one answer.
    pub(super) async fn wait_status(
        &self,
        args: &Map<String, Value>,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some((harness, node_ref)) = wait_status_target(wait_status_arguments(args)) else {
            return Ok(invalid_request());
        };
        let mut mapped = Vec::new();
        let mut count = 0usize;
        let mut observed = None;
        let mut blocking_unmapped = None;
        let mut migrations = Vec::new();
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
            let item = match classify_wait_status(&value) {
                Ok(item) => item,
                Err(code) => return Ok(denied(code)),
            };
            observed = Some(item.observed);
            if let Some(proof) = item.migration {
                migrations.push(proof);
            }
            if item.mapped {
                mapped.push(value);
            } else if item.blocked {
                blocking_unmapped = Some(value);
            }
        }
        match wait_status_answer(count, mapped, blocking_unmapped, migrations, observed) {
            Ok(value) => Ok(CallToolResult::structured(value).into()),
            Err(code) => Ok(denied(code)),
        }
    }

    /// A process, wait or autopilot rule ref: the one owner whose authority
    /// locates the rule answers.
    pub(super) async fn route_rule(
        &self,
        rule_ref: &str,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let mut selected = None;
        for (index, binding) in self.bindings.iter().enumerate() {
            if let Some(pilot) = &binding.autopilot
                && pilot.owns_rule(rule_ref).map_err(|_| unavailable())?
            {
                selected = Some(
                    match claim_unique(selected, index, "ambiguous_automation_rule") {
                        Ok(index) => index,
                        Err(code) => return Ok(denied(code)),
                    },
                );
            }
            if rule_ref.starts_with("wait-rule:")
                && binding
                    .waits
                    .owns_rule(&binding.policy.principal.0, rule_ref)
                    .map_err(|_| unavailable())?
            {
                selected = Some(
                    match claim_unique(selected, index, "ambiguous_automation_rule") {
                        Ok(index) => index,
                        Err(code) => return Ok(denied(code)),
                    },
                );
            }
            if let Some(process) = &binding.process
                && process
                    .owns_rule(&binding.policy.principal.0, rule_ref)
                    .map_err(|_| unavailable())?
            {
                selected = Some(
                    match claim_unique(selected, index, "ambiguous_process_rule") {
                        Ok(index) => index,
                        Err(code) => return Ok(denied(code)),
                    },
                );
            }
        }
        let Some(index) = selected else {
            return Ok(denied("rule_not_found"));
        };
        self.bindings[index].server.call_tool(request, ctx).await
    }

    /// `resource bind`: the owner that runs the execution answers.
    pub(super) async fn resource_bind(
        &self,
        execution: Option<String>,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(execution) = execution else {
            return Ok(denied("execution_ref_required"));
        };
        let Some(process) = &self.primary().process else {
            return Ok(denied("process_runtime_not_configured"));
        };
        let Some(session) = process
            .execution_session(&self.primary().policy.principal.0, &execution)
            .map_err(|_| unavailable())?
        else {
            return Ok(denied("execution_unavailable"));
        };
        let Ok(binding) = self.by_session(&session) else {
            return Ok(denied("session_unavailable"));
        };
        binding.server.call_tool(request, ctx).await
    }

    /// `automation reconcile`: the exact registered child answers.
    pub(super) async fn reconcile(
        &self,
        child: Option<String>,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let Some(child) = child else {
            return Ok(denied("child_binding_required"));
        };
        let Ok(binding) = self.by_session(&child) else {
            return Ok(denied("session_unavailable"));
        };
        binding.server.call_tool(request, ctx).await
    }
}
