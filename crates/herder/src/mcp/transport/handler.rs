use super::*;
use crate::adapters::caller_meta;

fn check_metadata(ctx: &RequestContext<RoleServer>) -> Result<(), ErrorData> {
    match ctx.meta.protocol_version() {
        // The inline contract exists for 2026-07-28 only.
        Some(version) if version == ProtocolVersion::V_2026_07_28 => {
            if !ctx
                .meta
                .missing_required_keys(&ProtocolVersion::V_2026_07_28)
                .is_empty()
            {
                return Err(ErrorData::invalid_params(
                    "request metadata requires protocolVersion and clientCapabilities",
                    None,
                ));
            }
        }
        Some(_) => {
            return Err(ErrorData::invalid_params(
                "unsupported protocol version",
                None,
            ));
        }
        // An older revision is negotiated by initialize or named by
        // MCP-Protocol-Version; it carries no inline metadata.
        None if ctx
            .protocol_version()
            .is_some_and(|version| version.has_initialize()) => {}
        None => {
            return Err(ErrorData::invalid_params(
                "request metadata requires protocolVersion and clientCapabilities",
                None,
            ));
        }
    }
    Ok(())
}

/// The client's program, the names of its metadata keys and the marks that may
/// tell its sessions apart.
fn unnamed_caller(tool: &str, ctx: &RequestContext<RoleServer>) -> String {
    let agent = ctx
        .extensions
        .get::<http::request::Parts>()
        .and_then(|parts| parts.headers.get("user-agent"))
        .and_then(|value| value.to_str().ok())
        .unwrap_or("-");
    let keys: Vec<&str> = ctx.meta.keys().map(String::as_str).take(16).collect();
    let marks = caller_meta::caller_marks(&ctx.meta);
    let mut line =
        format!("mailbox caller names no session tool={tool} agent={agent:?}{marks} meta={keys:?}");
    line.truncate(line.floor_char_boundary(600));
    line
}

/// A client assumes the worst of a write that says nothing more: Codex without
/// someone to approve calls refused to answer a letter. A letter only adds a
/// line to a topic inside herder, so it says that.
fn annotations(name: &str, read_only: bool) -> ToolAnnotations {
    let hints = ToolAnnotations::new().read_only(read_only);
    if name == "mailbox_post" {
        hints.destructive(false).open_world(false)
    } else {
        hints
    }
}

/// The advertised tools, the same on every door.
pub fn tools() -> Vec<Tool> {
    catalog::discovery()
        .into_iter()
        .map(|definition| {
            let mut tool = Tool::new(
                definition.name,
                definition.description,
                definition
                    .input_schema
                    .as_object()
                    .expect("catalog schemas are objects")
                    .clone(),
            );
            tool.annotations = Some(annotations(definition.name, definition.read_only_hint));
            tool.meta = window::tool_meta(definition.name);
            tool
        })
        .collect()
}

fn deprecated_result(
    mut result: CallToolResult,
    deprecated: Option<serde_json::Value>,
) -> CallToolResult {
    if let Some(deprecated) = deprecated
        && let Some(value) = result.structured_content.as_mut()
    {
        catalog::with_deprecation(value, &deprecated);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::tools;

    #[test]
    fn wait_tool_description_requires_end_turn_without_polling() {
        let wait = tools()
            .into_iter()
            .find(|tool| tool.name == "wait_await")
            .expect("wait tool is advertised");
        assert!(
            wait.description
                .as_deref()
                .is_some_and(|text| text.contains("background"))
        );
        assert_eq!(
            wait.annotations
                .as_ref()
                .and_then(|annotations| annotations.read_only_hint),
            Some(true)
        );
    }
}

impl ServerHandler for NativeServer {
    crate::hand_out_guide!();
    fn get_info(&self) -> ServerConfig {
        let capabilities = catalog_watch::announce(ServerCapabilities::builder()
            .enable_tools().enable_resources().enable_skills().enable_prompts().build());
        ServerConfig::new(capabilities)
            .with_instructions(guide::INSTRUCTIONS)
            .with_server_info(Implementation::new("agent-herder", crate::VERSION))
    }
    fn accepted_subscription_filter(&self, _: &SubscriptionFilter) -> Option<SubscriptionFilter> {
        catalog_watch::accepted()
    }
    async fn listen(&self, subscription: SubscriptionContext) -> Result<(), ErrorData> {
        catalog_watch::listen(subscription).await
    }
    fn get_tool(&self, name: &str) -> Option<Tool> {
        tools().into_iter().find(|tool| tool.name == name)
    }
    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        check_metadata(&ctx)?;
        if request.and_then(|p| p.cursor).is_some() {
            return Err(ErrorData::invalid_params("unknown cursor", None));
        }
        let mut result = ListToolsResult::default();
        result.tools = tools();
        Ok(result)
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        check_metadata(&ctx)?;
        use crate::application::fleet::compat;
        if let Some(peer) = ctx.meta.get(compat::META)
            && let Some(code) = compat::incoming_refusal(&request.name, peer["protocolVersion"].as_str())
        {
            return Ok(CallToolResult::structured_error(json!({
                "code":code,"effect":"none","message":compat::message(code)
            })).into());
        }
        let mut server = self.clone();
        if matches!(server.identity.caller(), Caller::Principal(_))
            && let Some(parent) = ctx
                .extensions
                .get::<http::request::Parts>()
                .and_then(|parts| parts.extensions.get::<OpenCodeCallerSession>())
        {
            // Declared parent, not transport-verified self binding.
            server.identity = server.identity.clone().with_caller_session(Some(parent.0.clone()));
        }
        let declared = caller_meta::session_address(&ctx.meta).or_else(|| {
            let peer = server.identity.caller_session()?;
            caller_meta::address(&peer.harness, &peer.native_session_id)
        });
        if declared.is_none() && request.name.starts_with("mailbox_") {
            // Shows which clients cannot be woken without naming their session.
            crate::application::log_queue::line(unnamed_caller(&request.name, &ctx));
        }
        server.identity = server
            .identity
            .with_declared_session(declared)
            .with_caller_mark(caller_meta::caller_mark(&ctx.meta));
        let mut request = request;
        crate::application::human_request::accept_input(&mut request)?;
        let interactive = crate::application::human_request::is_interactive(&request)
            && ctx
                .client_capabilities()
                .and_then(|c| c.elicitation)
                .is_some_and(|e| e.form.is_some());
        let raw_input = Value::Object(request.arguments.clone().unwrap_or_default());
        let deprecated = catalog::legacy_deprecation(&request.name, &raw_input);
        if let Some(deprecated) = &deprecated {
            crate::application::log_queue::line(format!(
                "deprecated herder MCP tool caller={:?} tool={} use={} removed_after={}",
                self.identity.caller(),
                request.name,
                deprecated["use"].as_str().unwrap_or("unknown"),
                deprecated["removed_after"].as_str().unwrap_or("unknown")
            ));
        }
        let input = crate::mcp::await_turn::normalize_arguments(&request.name, raw_input);
        let mut parsed = match catalog::dispatch(&request.name, input) {
            Ok(parsed) => parsed,
            Err(catalog::DispatchError::UnknownTool) => {
                return Err(ErrorData::invalid_params("unknown tool", None));
            }
            // Return correctable argument errors to the model.
            Err(error) => {
                let detail = match error {
                    catalog::DispatchError::InvalidInput(error) => error.to_string(),
                    catalog::DispatchError::InvalidArguments(message) => message,
                    _ => "unclassified action".to_owned(),
                };
                let result = CallToolResult::structured_error(json!({
                    "code":"invalid_arguments","effect":"none","message":detail
                }));
                return Ok(deprecated_result(result, deprecated).into());
            }
        };
        if let catalog::Request::Sessions(catalog::Sessions::List { panel_snapshot, .. }) = &mut parsed.request {
            *panel_snapshot = ctx.extensions.get::<FleetSnapshot>().is_some();
        }
        if matches!(&parsed.request, catalog::Request::Session(catalog::Session::Context { session_ref: None }))
            && let Err(error) = self.identity.require_self(None)
        {
            let (code, message) = match error {
                IdentityError::Unauthorized => ("unauthorized", "verified caller required"),
                IdentityError::SelfBindingRequired => (
                    "self_binding_required",
                    "verified self-session binding required",
                ),
                IdentityError::SelfBindingMismatch => (
                    "self_binding_mismatch",
                    "self-session binding does not match caller",
                ),
            };
            return Ok(CallToolResult::structured_error(
                json!({"code":code, "effect":"none", "message":message}),
            )
            .into());
        }
        if let (
            Some(application),
            catalog::Request::Wait(catalog::Wait::Await { target, timeout_ms }),
        ) = (&self.application, &parsed.request)
        {
            let result = self
                .await_target(application, target, *timeout_ms, ctx.ct.cancelled())
                .await;
            return Ok(deprecated_result(result, deprecated).into());
        }
        if matches!(&parsed.request, catalog::Request::Coordination { name, .. } if *name == window::TOOL) {
            return Ok(window::opened().into());
        }
        let projects_read =
            matches!(&parsed.request, catalog::Request::Discover(catalog::Discover::Projects { .. }));
        if let Some(application) = &self.application {
            if parsed.access == catalog::Access::Mutate
                && !matches!(server.identity.caller(), Caller::Principal(_))
            {
                let result = CallToolResult::structured_error(json!({"code":"unsupported", "effect":"none", "message":"operation is not connected"}));
                return Ok(deprecated_result(result, deprecated).into());
            }
            let read = parsed.access == catalog::Access::Read;
            let result = tokio::select! {
                biased;
                _ = ctx.ct.cancelled(), if read => return Err(ErrorData::internal_error("Read cancelled", None)),
                result = server.call_application_with_method(application, parsed, Some(request.name.as_ref())) => result,
            };
            if let Some(mut result) = result {
                if request.name == "discover_instances"
                    && result.is_error != Some(true)
                    && let Some(content) = result.structured_content.as_mut()
                {
                    compat::describe_instances(content);
                }
                if interactive
                    && let Some(content) = result.structured_content.as_ref()
                    && content["status"] == "input_required"
                    && let Some(id) = content["request_id"].as_str()
                {
                    return Ok(crate::application::human_request::elicit(id)?.into());
                }
                return Ok(deprecated_result(result, deprecated).into());
            }
        }
        // A projects read with nothing behind it still names its cause and the
        // call that helps, instead of a bare refusal (2026-12-27 owner wish).
        if projects_read {
            return Ok(deprecated_result(
                CallToolResult::structured(
                    crate::application::fleet::meshd::fanout::projects_unavailable(
                        "No project is shown because this instance has no connected native source right now.",
                    ),
                ),
                deprecated,
            )
            .into());
        }
        let result = CallToolResult::structured_error(
            json!({"code":"unsupported", "effect":"none", "message":"operation is not connected"}),
        );
        Ok(deprecated_result(result, deprecated).into())
    }
}
