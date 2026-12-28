use std::{borrow::Cow, collections::HashSet, sync::Arc};

use rmcp::{
    ErrorData, Peer, RoleClient, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, CancelTaskParams,
        GetSkillRequestParams, GetTaskParams, Implementation, ListResourcesResult, ListResourceTemplatesResult, ListToolsResult,
        PaginatedRequestParams, ProtocolVersion, ReadResourceRequestParams,
        ReadResourceResponse, ServerCapabilities, ServerConfig, Tool,
    },
    service::RequestContext,
};
use serde_json::{Value, json};

use crate::{LEGACY_TOOLS, contract::{CompatChanges, CompatSkill, CompatTask}};

#[derive(Clone)]
pub struct LegacyEdge {
    upstream: Peer<RoleClient>,
    mesh: Option<Arc<crate::export_mesh::Mesh>>,
}

impl LegacyEdge {
    pub fn new(upstream: Peer<RoleClient>) -> Self {
        Self {
            upstream,
            mesh: None,
        }
    }

    pub fn with_export_mesh(mut self, mesh: crate::export_mesh::Mesh) -> Self {
        self.mesh = Some(Arc::new(mesh));
        self
    }

    fn upstream_capabilities(&self) -> Option<rmcp::model::ServerCapabilities> {
        self.upstream.peer_info().map(|info| info.capabilities.clone())
    }

    fn upstream_is_herder(&self) -> bool {
        self.upstream.peer_info().is_some_and(|info| {
            info.server_info.as_ref().is_some_and(|server| server.name == "agent-herder")
        })
    }

    fn helper_available(&self, name: &str) -> bool {
        // Herder's static guide is already readable through resources/read.
        if name != "compat_task" && self.upstream_is_herder() {
            return false;
        }
        self.upstream_capabilities().is_some_and(|capabilities| match name {
            "compat_task" => capabilities.supports_tasks(),
            "compat_skill" => capabilities.supports_skills(),
            "compat_changes" => capabilities.resources.is_some(),
            _ => false,
        })
    }
}

// Browser owners allow 120 seconds for a composed native operation. Leave
// room for the receipt, but never wait indefinitely on a stalled native peer.
async fn bounded<T>(
    ctx: RequestContext<RoleServer>,
    call: impl std::future::Future<Output = Result<T, ErrorData>>,
) -> Result<T, ErrorData> {
    tokio::select! {
        biased;
        _ = ctx.ct.cancelled() => Err(ErrorData::internal_error(
            "MCP request cancelled; reconcile submitted operations by request key", None)),
        result = tokio::time::timeout(std::time::Duration::from_secs(150), call) =>
            result.unwrap_or_else(|_| Err(ErrorData::internal_error(
                "Native response deadline exceeded; reconcile submitted operations by request key", None))),
    }
}

fn helper_tool(name: &str) -> Tool {
    let schema = match name {
        "compat_task" => json!({"type":"object","properties":{"action":{"type":"string","enum":["get","answer","cancel"]},"task_ref":{"type":"string"},"request_ref":{"type":"string"},"answer":{}},"required":["action"],"additionalProperties":false}),
        "compat_skill" => json!({"type":"object","properties":{"action":{"type":"string","enum":["list","get"]},"cursor":{"type":["string","null"]},"skill_ref":{"type":"string"}},"required":["action"],"additionalProperties":false}),
        _ => json!({"type":"object","properties":{"action":{"type":"string","enum":["read","wait"]},"cursor":{"type":["string","null"]},"timeout_ms":{"type":"integer","minimum":0,"maximum":30000}},"required":["action"],"additionalProperties":false}),
    };
    Tool::new(Cow::Owned(name.to_owned()), format!("Temporary compatibility operation: {name}."), schema.as_object().expect("object schema").clone())
}

fn result(value: Value) -> CallToolResponse {
    CallToolResult::structured(value).into()
}

impl ServerHandler for LegacyEdge {
    fn get_info(&self) -> ServerConfig {
        let capabilities = if self.upstream_capabilities().is_some_and(|caps| caps.resources.is_some()) {
            ServerCapabilities::builder().enable_tools().enable_resources().build()
        } else {
            ServerCapabilities::builder().enable_tools().build()
        };
        ServerConfig::new(capabilities)
            .with_protocol_version(ProtocolVersion::V_2025_06_18)
            .with_server_info(Implementation::new("herder-compat", env!("CARGO_PKG_VERSION")))
            .with_instructions(self.upstream.peer_info()
                .filter(|_| self.upstream_is_herder())
                .and_then(|info| info.instructions.clone())
                .unwrap_or_else(|| "Legacy compatibility endpoint. Native clients should connect to Herder directly.".into()))
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&[ProtocolVersion::V_2025_06_18])
    }

    fn get_tool(&self, name: &str) -> Option<Tool> {
        (LEGACY_TOOLS.contains(&name) && self.helper_available(name)).then(|| helper_tool(name))
    }

    async fn list_tools(&self, cursor: Option<PaginatedRequestParams>, ctx: RequestContext<RoleServer>) -> Result<ListToolsResult, ErrorData> {
        let mut listing = bounded(ctx, async {
            self.upstream.list_tools(cursor).await.map_err(|_| ErrorData::internal_error("Native tool discovery failed", None))
        }).await?;
        let names = listing.tools.iter().map(|tool| tool.name.to_string()).collect::<HashSet<_>>();
        if names.iter().any(|name| LEGACY_TOOLS.contains(&name.as_str())) {
            return Err(ErrorData::internal_error("Native discovery collides with a reserved compatibility tool", None));
        }
        for tool in &mut listing.tools {
            let schema = Arc::make_mut(&mut tool.input_schema);
            match schema.get("type") {
                None => { schema.insert("type".to_owned(), json!("object")); }
                Some(Value::String(kind)) if kind == "object" => {}
                Some(_) => return Err(ErrorData::internal_error("Native tool input schema is not an object", None)),
            }
            // Claude filters tools with a top-level union. A local reference
            // keeps the complete variant schemas and their original $defs.
            if let Some(variants) = schema.remove("oneOf") {
                let definitions = schema.entry("$defs").or_insert_with(|| json!({}))
                    .as_object_mut().ok_or_else(|| ErrorData::internal_error("Invalid native schema definitions", None))?;
                let mut key = String::from("LegacyToolArguments");
                while definitions.contains_key(&key) {
                    key.push('_');
                }
                definitions.insert(key.clone(), json!({"oneOf": variants}));
                schema.insert("$ref".into(), json!(format!("#/$defs/{key}")));
            }
        }
        if listing.next_cursor.is_none() {
            listing.tools.extend(LEGACY_TOOLS.iter().filter(|name| self.helper_available(name)).map(|name| helper_tool(name)));
        }
        crate::contract::project_catalog(&mut listing.tools);
        Ok(listing)
    }

    async fn call_tool(&self, request: CallToolRequestParams, ctx: RequestContext<RoleServer>) -> Result<CallToolResponse, ErrorData> {
        bounded(ctx, self.forward_tool(request)).await
    }

    async fn list_resources(&self, request: Option<PaginatedRequestParams>, ctx: RequestContext<RoleServer>) -> Result<ListResourcesResult, ErrorData> {
        bounded(ctx, async {
            self.upstream.list_resources(request).await.map_err(|_| ErrorData::internal_error("Resource listing failed", None))
        }).await
    }

    async fn list_resource_templates(&self, request: Option<PaginatedRequestParams>, ctx: RequestContext<RoleServer>) -> Result<ListResourceTemplatesResult, ErrorData> {
        bounded(ctx, async {
            self.upstream.list_resource_templates(request).await.map_err(|_| ErrorData::internal_error("Resource template listing failed", None))
        }).await
    }

    async fn read_resource(&self, request: ReadResourceRequestParams, ctx: RequestContext<RoleServer>) -> Result<ReadResourceResponse, ErrorData> {
        bounded(ctx, async {
            self.upstream.read_resource_once(request).await.map_err(|_| ErrorData::internal_error("Resource read failed", None))
        }).await
    }
}

impl LegacyEdge {
    async fn forward_tool(
        &self,
        request: CallToolRequestParams,
    ) -> Result<CallToolResponse, ErrorData> {
        if herder::mcp::catalog::routed_tool(request.name.as_ref()) == "watch"
            && let Some(mesh) = &self.mesh
            && let Some(result) = mesh.watch(&self.upstream, request.clone()).await
        {
            return Ok(result);
        }
        if herder::mcp::catalog::routed_tool(request.name.as_ref()) == "export"
            && request
                .arguments
                .as_ref()
                .is_some_and(|a| a.contains_key("sessionId") || a.contains_key("session_ref"))
            && let Some(mesh) = &self.mesh
        {
            return Ok(mesh.export(&self.upstream, request).await);
        }
        let args = request.arguments.unwrap_or_default();
        match request.name.as_ref() {
            "compat_task" => {
                if !self.helper_available("compat_task") { return Err(ErrorData::method_not_found::<rmcp::model::CallToolRequestMethod>()); }
                let action: CompatTask = serde_json::from_value(Value::Object(args)).map_err(|_| ErrorData::invalid_params("Invalid compat_task arguments", None))?;
                match action {
                    CompatTask::Get { task_ref } => self.upstream.get_task(GetTaskParams::new(task_ref)).await.map(|task| result(serde_json::to_value(task).unwrap_or(Value::Null))).map_err(|_| ErrorData::internal_error("Task read failed", None)),
                    CompatTask::Cancel { task_ref } => self.upstream.cancel_task(CancelTaskParams::new(task_ref)).await.map(|()| result(json!({"cancel_requested":true,"effect":"unknown","retry":"read_receipt"}))).map_err(|_| ErrorData::internal_error("Task cancellation request failed", None)),
                    CompatTask::Answer { task_ref, request_ref, answer } => {
                        let params = serde_json::from_value(json!({"taskId":task_ref,"inputResponses":{request_ref:answer}})).map_err(|_| ErrorData::invalid_params("Invalid task input response", None))?;
                        self.upstream.update_task(params).await.map(|()| result(json!({"accepted":true}))).map_err(|_| ErrorData::internal_error("Task answer was not accepted", None))
                    }
                }
            }
            "compat_skill" => {
                if !self.helper_available("compat_skill") { return Err(ErrorData::method_not_found::<rmcp::model::CallToolRequestMethod>()); }
                let action: CompatSkill = serde_json::from_value(Value::Object(args)).map_err(|_| ErrorData::invalid_params("Invalid compat_skill arguments", None))?;
                match action {
                    CompatSkill::List { cursor } => {
                        let params = cursor.map(|cursor| PaginatedRequestParams::default().with_cursor(Some(cursor)));
                        self.upstream.list_skills(params).await.map(|items| result(serde_json::to_value(items).unwrap_or(Value::Null))).map_err(|_| ErrorData::internal_error("Skill listing failed", None))
                    }
                    CompatSkill::Get { skill_ref } => self.upstream.get_skill(GetSkillRequestParams::new(skill_ref)).await.map(|skill| result(serde_json::to_value(skill).unwrap_or(Value::Null))).map_err(|_| ErrorData::internal_error("Skill read failed", None))
                }
            }
            "compat_changes" => {
                if !self.helper_available("compat_changes") { return Err(ErrorData::method_not_found::<rmcp::model::CallToolRequestMethod>()); }
                let action: CompatChanges = serde_json::from_value(Value::Object(args)).map_err(|_| ErrorData::invalid_params("Invalid compat_changes arguments", None))?;
                match action {
                    CompatChanges::Read { cursor } => self.upstream.list_resources(cursor.map(|cursor| PaginatedRequestParams::default().with_cursor(Some(cursor)))).await.map(|items| result(serde_json::to_value(items).unwrap_or(Value::Null))).map_err(|_| ErrorData::internal_error("Change snapshot failed", None)),
                    CompatChanges::Wait { cursor, timeout_ms } => {
                        let before = self.upstream.list_resources(cursor.map(|cursor| PaginatedRequestParams::default().with_cursor(Some(cursor)))).await.map_err(|_| ErrorData::internal_error("Change snapshot failed", None))?;
                        if timeout_ms > 0 { tokio::time::sleep(std::time::Duration::from_millis(u64::from(timeout_ms.min(30_000)))).await; }
                        let after = self.upstream.list_resources(None).await.map_err(|_| ErrorData::internal_error("Change resync failed", None))?;
                        let changed = serde_json::to_value(&before).ok() != serde_json::to_value(&after).ok();
                        Ok(result(json!({"changed":changed,"snapshot":after,"resync_required":true})))
                    }
                }
            }
            // A reconnecting client may retain its catalog and call a native
            // tool before tools/list. Discovery is not authorization: preserve
            // the native endpoint as the authority for non-compat tool names.
            name => {
                let mut params = CallToolRequestParams::new(Cow::Owned(name.to_owned())).with_arguments(args);
                params.meta = Some(serde_json::from_value(json!({"task":{"ttl":60000}})).expect("valid task metadata"));
                match self.upstream.call_tool_once(params).await.map_err(|_| ErrorData::internal_error("Native operation failed; reconcile its receipt before retrying", None))? {
                    CallToolResponse::Task(task) => {
                        let mut handle = json!({"task_ref":task.task.task_id,"status":"working","native_task":true});
                        if let Some(decision) = task
                            .meta
                            .as_ref()
                            .and_then(|meta| meta.get("herder/settingsDecision"))
                        {
                            handle["settingsDecision"] = decision.clone();
                        }
                        Ok(result(handle))
                    }
                    CallToolResponse::Complete(done) => Ok(CallToolResponse::Complete(done)),
                    CallToolResponse::InputRequired(input) => Ok(CallToolResponse::InputRequired(input)),
                    _ => Err(ErrorData::internal_error("Unsupported native response; reconcile its receipt before retrying", None)),
                }
            }
        }
    }
}
