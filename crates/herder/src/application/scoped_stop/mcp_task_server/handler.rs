//! Scoped task server MCP handler (ServerHandler).

use super::super::mcp_create::model_fallback::carry_warnings;
use super::resolver::*;
use super::transcript_search_answer::compact_transcript_search_answer;
use super::types::*;
use crate::mcp::catalog_watch;
use rmcp::{
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, CreateTaskResult, GetTaskParams,
        GetTaskResult, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
        ServerCapabilities, ServerConfig, SubscriptionFilter, Tool,
    },
    service::{RequestContext, SubscriptionContext},
    ErrorData, RoleServer, ServerHandler,
};
use serde_json::{json, Value};
use std::borrow::Cow;

impl ServerHandler for ScopedTaskServer {
    crate::hand_out_guide!();
    fn get_info(&self) -> ServerConfig {
        let mut info = self.inner.get_info();
        info.capabilities = catalog_watch::announce(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_tasks()
                .enable_resources()
                .enable_skills()
                .enable_prompts()
                .build(),
        );
        info
    }
    fn accepted_subscription_filter(&self, _: &SubscriptionFilter) -> Option<SubscriptionFilter> {
        catalog_watch::accepted()
    }
    async fn listen(&self, subscription: SubscriptionContext) -> Result<(), ErrorData> {
        catalog_watch::listen(subscription).await
    }
    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        self.inner.supported_protocol_versions()
    }
    fn get_tool(&self, name: &str) -> Option<Tool> {
        self.inner.get_tool(name)
    }
    async fn list_tools(
        &self,
        request: Option<PaginatedRequestParams>,
        ctx: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        let result = self.inner.list_tools(request, ctx).await?;
        Ok(result)
    }
    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // A one-shot continuation uses the same durable admission and HumanStop
        // gate as a human message. Replaying the key cannot enqueue it twice.
        let mut request = request;
        let is_transcript_search = request.name == "search_transcripts";
        let route_name = crate::mcp::catalog::routed_tool(request.name.as_ref());
        if route_name == "accounts" {
            let mut args = Value::Object(request.arguments.clone().unwrap_or_default());
            args.as_object_mut()
                .expect("object arguments")
                .remove("action");
            if !matches!(
                crate::mcp::catalog::dispatch("account_list", args),
                Ok(crate::mcp::catalog::Dispatched {
                    request: crate::mcp::catalog::Request::Accounts(_),
                    ..
                })
            ) {
                return Err(ErrorData::invalid_params(
                    "invalid accounts arguments",
                    None,
                ));
            }
            return Ok(super::super::codex_cloud::list().await.into());
        }
        let original_args = Value::Object(request.arguments.clone().unwrap_or_default());
        if route_name == "create"
            && matches!(
                crate::mcp::catalog::dispatch(request.name.as_ref(), original_args.clone()),
                Ok(crate::mcp::catalog::Dispatched {
                    request: crate::mcp::catalog::Request::Create(
                        crate::mcp::catalog::Create::Cloud { .. }
                    ),
                    ..
                })
            )
        {
            let mut args = original_args;
            args.as_object_mut()
                .expect("object arguments")
                .remove("action");
            return Ok(super::super::codex_cloud::launch(&self.authority, args)
                .await
                .into());
        }
        if route_name == "resume" {
            use crate::mcp::catalog::{self, Request, Resume};
            let mut args = Value::Object(request.arguments.take().unwrap_or_default());
            args.as_object_mut()
                .expect("object arguments")
                .remove("action");
            let parsed = catalog::dispatch("session_resume", args)
                .map_err(|_| ErrorData::invalid_params("invalid resume arguments", None))?;
            let Request::Resume(Resume::Resume {
                session_ref,
                request_key,
            }) = parsed.request
            else {
                return Err(ErrorData::invalid_params("invalid resume action", None));
            };
            request.name = "deliver_message".into();
            request.arguments = json!({
                "session_ref":session_ref, "request_key":request_key,
                "mode":"queue", "message":"Продолжи текущую задачу в этой же сессии. Если задача уже завершена, кратко сообщи результат."
            }).as_object().cloned();
        }
        let task_eligible = task_eligible(request.name.as_ref());
        let task_capable = ctx
            .client_capabilities()
            .is_some_and(|capabilities| capabilities.supports_tasks());
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(40);
        let mut response = self.inner.call_tool(request, ctx).await?;
        if is_transcript_search
            && let CallToolResponse::Complete(result) = &mut response
            && result.is_error != Some(true)
            && let Some(content) = result.structured_content.as_mut()
        {
            compact_transcript_search_answer(content);
        }
        let CallToolResponse::Complete(result) = &response else {
            return Ok(response);
        };
        if !task_eligible || result.is_error == Some(true) {
            return Ok(response);
        }
        let Some(content) = result.structured_content.as_ref() else {
            return Ok(response);
        };
        let Some((id, is_create)) = Self::task_id(content) else {
            return Ok(response);
        };
        if task_capable {
            let task = match self.task_result(id, is_create) {
                Ok(Some(task)) => task,
                _ => {
                    let mut diagnostic =
                        serde_json::to_value(crate::error::Diagnostic::outcome_unknown(None))
                            .expect("static diagnostic");
                    diagnostic["task_ref"] = json!(id);
                    return Ok(CallToolResult::structured_error(diagnostic).into());
                }
            };
            let mut handle = CreateTaskResult::new(task.task.task);
            handle.meta = task.meta;
            if !is_create && let Some(warnings) = content.get("warnings") {
                handle
                    .meta
                    .get_or_insert_with(rmcp::model::MetaObject::new)
                    .0
                    .insert("warnings".into(), warnings.clone());
            }
            return Ok(handle.into());
        }

        if is_create {
            if content["state"] != "queued"
                && let Ok(result) =
                    tokio::time::timeout_at(deadline, self.completed_tool_result(id, true)).await
            {
                return Ok(carry_warnings(result, content).into());
            }
            let session = self
                .authority
                .create_session_ref(&self.identity, &self.grants, id);
            let pending = super::working::pending_create_result(id, session.as_deref());
            return Ok(carry_warnings(pending, content).into());
        }
        Ok(carry_warnings(self.completed_tool_result(id, is_create).await, content).into())
    }
    async fn get_task(
        &self,
        request: GetTaskParams,
        _ctx: RequestContext<RoleServer>,
    ) -> Result<GetTaskResult, ErrorData> {
        self.reconcile_task(&request.task_id).await;
        match self.authority.current_task_read_grants(
            &self.identity,
            &self.grants,
            &request.task_id,
            self.create_policy.as_deref(),
        ) {
            Ok(Some(grants)) => self
                .authority
                .get_delivery_task(&self.identity, &grants, &request.task_id)
                .map_err(|_| ErrorData::invalid_params("task unavailable", None))?
                .ok_or_else(|| ErrorData::invalid_params("task unavailable", None)),
            Ok(None) => self
                .authority
                .get_create_task_with_policy(
                    &self.identity,
                    &self.grants,
                    &request.task_id,
                    self.create_policy.as_deref(),
                )
                .map_err(|_| ErrorData::invalid_params("task unavailable", None))?
                .ok_or_else(|| ErrorData::invalid_params("task unavailable", None)),
            Err(_) => Err(ErrorData::invalid_params("task unavailable", None)),
        }
    }
}
