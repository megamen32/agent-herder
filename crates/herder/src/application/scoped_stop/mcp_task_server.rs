//! SEP-2663 bridge around the ordinary NativeServer; no independent task store.
pub mod node_list_slots;
use crate::{
    application::scoped_stop::ScopedAuthority,
    auth::identity::{ConnectionIdentity, Grant},
    domain::address::SessionRef,
    mcp::catalog,
    mcp::transport::{ApplicationPort, NativeServer},
    workflows::WorkflowCreateResolver,
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, CreateTaskResult, GetTaskParams,
        GetTaskResult, ListToolsResult, PaginatedRequestParams, ProtocolVersion,
        ServerCapabilities, ServerConfig, TaskPayload, Tool,
    },
    service::RequestContext,
};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, sync::Arc};
#[derive(Clone)]
pub struct ScopedTaskServer {
    inner: NativeServer,
    identity: ConnectionIdentity,
    grants: Vec<Grant>,
    authority: Arc<ScopedAuthority>,
    create_policy: Option<Arc<dyn super::create_prompt::FreshSessionGrantPolicy + Send + Sync>>,
    reconciler: Option<Arc<dyn super::task_reconcile::TaskReconciler>>,
}

#[derive(Clone)]
pub struct ScopedCreateResolver {
    identity: ConnectionIdentity,
    grants: Vec<Grant>,
    authority: Arc<ScopedAuthority>,
    create_policy: Option<Arc<dyn super::create_prompt::FreshSessionGrantPolicy + Send + Sync>>,
    reconciler: Option<Arc<dyn super::task_reconcile::TaskReconciler>>,
}

fn task_eligible(tool: &str) -> bool {
    matches!(catalog::routed_tool(tool), "create" | "deliver")
}

impl ScopedCreateResolver {
    pub fn new(
        identity: ConnectionIdentity,
        grants: Vec<Grant>,
        authority: Arc<ScopedAuthority>,
        create_policy: Option<Arc<dyn super::create_prompt::FreshSessionGrantPolicy + Send + Sync>>,
        reconciler: Option<Arc<dyn super::task_reconcile::TaskReconciler>>,
    ) -> Self {
        Self {
            identity,
            grants,
            authority,
            create_policy,
            reconciler,
        }
    }
}

impl WorkflowCreateResolver for ScopedCreateResolver {
    fn resolve_create<'a>(
        &'a self,
        task_id: &'a str,
    ) -> crate::mcp::transport::ApplicationFuture<'a> {
        Box::pin(async move {
            if let Some(reconciler) = &self.reconciler {
                let reconciler = reconciler.clone();
                let identity = self.identity.clone();
                let grants = self.grants.clone();
                let task_id = task_id.to_owned();
                let policy = self.create_policy.clone();
                let _ = tokio::task::spawn_blocking(move || {
                    reconciler.reconcile(identity, grants, task_id, policy)
                })
                .await;
            }
            let task = self
                .authority
                .get_create_task_with_policy(
                    &self.identity,
                    &self.grants,
                    task_id,
                    self.create_policy.as_deref(),
                )
                .ok()
                .flatten();
            Some(ScopedTaskServer::ordinary_result(task, task_id))
        })
    }
}
impl ScopedTaskServer {
    /// Identity and grants are issued by the same trusted ingress as the inner
    /// NativeServer; request metadata is never used to establish either.
    pub fn new(
        identity: ConnectionIdentity,
        grants: Vec<Grant>,
        authority: Arc<ScopedAuthority>,
        application: Arc<dyn ApplicationPort>,
    ) -> Self {
        Self {
            inner: NativeServer::with_connection_identity(identity.clone(), application)
                .with_owner_isolation(),
            identity,
            grants,
            authority,
            create_policy: None,
            reconciler: None,
        }
    }
    pub async fn poll_codex_cloud(&self) {
        super::codex_cloud::tick(self.authority.clone()).await;
    }

    pub fn set_node_slots(&mut self, slots: Arc<tokio::sync::Semaphore>) {
        self.inner.set_node_slots(slots);
    }
    pub fn with_request_limit(mut self, limit: usize) -> Self {
        self.inner.set_owner_request_limit(limit);
        self
    }
    pub fn with_owner_label(mut self, label: String) -> Self {
        self.inner.set_owner_label(label);
        self
    }
    pub fn with_create_queue(mut self, create: Arc<dyn ApplicationPort>) -> Self {
        self.inner.set_create_queue_application(create);
        self
    }
    pub fn with_saturated_stop_hold(mut self) -> Self {
        self.inner.enable_saturated_stop_hold();
        self
    }

    /// Read-only routing lookup. A multi-instance ingress must select exactly
    /// one owner before invoking reconciliation; this method performs no native I/O.
    pub fn has_task(&self, id: &str) -> Result<bool, ()> {
        match self.authority.current_task_read_grants(
            &self.identity,
            &self.grants,
            id,
            self.create_policy.as_deref(),
        ) {
            // A task of another owner's session is simply not routed here; only
            // its exact instance grant names this owner. A shared store can
            // hold a task for every owner, so a denial is not a store error.
            Err(super::GateError::Invalid) => Ok(false),
            Err(_) => Err(()),
            Ok(Some(grants)) => self
                .authority
                .get_delivery_task(&self.identity, &grants, id)
                .map(|task| task.is_some())
                .map_err(|_| ()),
            Ok(None) => match self.authority.get_create_task_with_policy(
                &self.identity,
                &self.grants,
                id,
                self.create_policy.as_deref(),
            ) {
                Ok(task) => Ok(task.is_some()),
                Err(super::GateError::Invalid) => Ok(false),
                Err(_) => Err(()),
            },
        }
    }

    pub fn with_reconciler(
        mut self,
        reconciler: Arc<dyn super::task_reconcile::TaskReconciler>,
    ) -> Self {
        self.reconciler = Some(reconciler);
        self
    }
    pub fn with_create_policy(
        mut self,
        policy: Arc<dyn super::create_prompt::FreshSessionGrantPolicy + Send + Sync>,
    ) -> Self {
        self.create_policy = Some(policy);
        self
    }

    /// Deliver one parent wake through the same authorized application path
    /// used by ordinary clients. The stable key is derived from the child
    /// event and parent identity so a crashed attempt never replays; the
    /// ledger already rejects changed content under a reused key.
    pub async fn callback_deliver(
        &self,
        parent: &SessionRef,
        key: &str,
        message: &str,
        mode: catalog::DeliveryMode,
    ) -> Result<Value, &'static str> {
        let request_key = format!(
            "callback:{}",
            Sha256::digest(key.as_bytes())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect::<String>(),
        );
        let request = catalog::Request::Deliver(catalog::Deliver::Session {
            settings: None,
            attachments: None,
            session_ref: parent.0.clone(),
            message: message.to_owned(),
            mode,
            request_key,
            sender: None,
            expected_turn: None,
        });
        let dispatched = catalog::Dispatched {
            request,
            access: catalog::Access::Mutate,
        };
        // Reuse the same isolated application path the inner server uses,
        // including the owner admission slots, timeouts and no-replay fence.
        let result = match self.inner.call_application_entry(dispatched).await {
            Some(result) => result,
            None => return Err("delivery_unavailable"),
        };
        if result.is_error == Some(true) {
            let code = result
                .structured_content
                .as_ref()
                .and_then(|v| v.get("code"))
                .and_then(Value::as_str)
                .unwrap_or("delivery_refused");
            // The outbox keeps a short class; the owner's log keeps the exact code.
            eprintln!("parent callback delivery refused: {code}");
            return Err(match code {
                "idempotency_conflict" => "idempotency_conflict",
                "delivery_blocked" => "delivery_blocked",
                "legacy_migration_quarantined" => "legacy_migration_quarantined",
                _ => "delivery_refused",
            });
        }
        let handle = result
            .structured_content
            .as_ref()
            .ok_or("missing_delivery_task")?;
        let (id, false) = Self::task_id(handle).ok_or("missing_delivery_task")? else {
            return Err("invalid_delivery_task");
        };
        self.reconcile_task(id).await;
        let Some(task) = self
            .task_result(id, false)
            .map_err(|_| "task_unavailable")?
        else {
            return Err("task_unavailable");
        };
        let TaskPayload::Completed { result } = task.task.payload else {
            return Err("delivery_unconfirmed");
        };
        let result = serde_json::from_value::<CallToolResult>(Value::Object(result))
            .map_err(|_| "invalid_delivery_result")?;
        result
            .structured_content
            .filter(|receipt| result.is_error != Some(true) && receipt["outcome"] == "confirmed")
            .ok_or("delivery_unconfirmed")
    }

    async fn reconcile_task(&self, id: &str) {
        if let Some(reconciler) = &self.reconciler {
            let reconciler = reconciler.clone();
            let identity = self.identity.clone();
            let grants = self.grants.clone();
            let task_id = id.to_owned();
            let policy = self.create_policy.clone();
            let _ = tokio::task::spawn_blocking(move || {
                reconciler.reconcile(identity, grants, task_id, policy)
            })
            .await;
        }
    }

    fn task_id(content: &Value) -> Option<(&str, bool)> {
        if let Some(id) = content.get("_herder_delivery_task").and_then(Value::as_str) {
            Some((id, false))
        } else {
            content
                .get("_herder_create_task")
                .and_then(Value::as_str)
                .map(|id| (id, true))
        }
    }

    fn task_result(&self, id: &str, is_create: bool) -> Result<Option<GetTaskResult>, ()> {
        let lookup = if is_create {
            self.authority.get_create_task_with_policy(
                &self.identity,
                &self.grants,
                id,
                self.create_policy.as_deref(),
            )
        } else {
            match self.authority.current_task_read_grants(
                &self.identity,
                &self.grants,
                id,
                self.create_policy.as_deref(),
            ) {
                Ok(Some(grants)) => self
                    .authority
                    .get_delivery_task(&self.identity, &grants, id),
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            }
        };
        lookup.map_err(|_| ())
    }

    /// Run a panel operation through the same owner limits and durable receipt path as MCP.
    pub async fn panel_call(
        &self,
        request: crate::mcp::catalog::Dispatched,
    ) -> Option<CallToolResult> {
        let result = self.inner.call_application_entry(request).await?;
        if result.is_error != Some(true)
            && let Some((id, is_create)) =
                result.structured_content.as_ref().and_then(Self::task_id)
        {
            return Some(self.completed_tool_result(id, is_create).await);
        }
        Some(result)
    }

    /// Deliver a verified webhook event through the same owner application
    /// used by the native MCP path.
    pub async fn workflow_trigger(&self, event: Value) -> Option<CallToolResult> {
        self.inner
            .call_application_entry(catalog::Dispatched {
                request: catalog::Request::Workflow(catalog::Workflow::Trigger {
                    event,
                    instance_ref: None,
                }),
                access: catalog::Access::Mutate,
            })
            .await
    }
    /// Internal ingress only; the verified operation has no public MCP action.
    pub async fn coderabbit_finding(
        &self,
        repository_id: u64,
        comment_id: u64,
        delivery: String,
        args: Value,
    ) -> Option<CallToolResult> {
        self.inner
            .call_application_entry(catalog::Dispatched {
                request: catalog::Request::Workflow(catalog::Workflow::VerifiedCodeRabbit {
                    repository_id,
                    comment_id,
                    delivery,
                    args,
                }),
                access: catalog::Access::Mutate,
            })
            .await
    }

    async fn completed_tool_result(&self, id: &str, is_create: bool) -> CallToolResult {
        // Ordinary MCP clients do not poll `tasks/get`. Reconcile the same
        // durable task before returning, then project its completed tool
        // result into the normal `tools/call` envelope. The reconciler only
        // reads native evidence and never submits a second mutation.
        self.reconcile_task(id).await;
        let task = self.task_result(id, is_create).ok().flatten();
        let still_working = task
            .as_ref()
            .is_some_and(|task| matches!(task.task.payload, TaskPayload::Working));
        let mut result = if is_create && still_working {
            working_create_result(
                id,
                self.authority
                    .create_session_ref(&self.identity, &self.grants, id)
                    .as_deref(),
            )
        } else {
            Self::ordinary_result(task, id)
        };
        // A session_create that still waits for its turn already knows what will
        // happen to the notification, or why nothing will be sent.
        if is_create
            && let (Some(callback), Some(content)) = (
                self.authority
                    .create_callback(&self.identity, &self.grants, id),
                result.structured_content.as_mut(),
            )
        {
            content["callback"] = callback;
        }
        result
    }

    fn ordinary_result(task: Option<GetTaskResult>, task_id: &str) -> CallToolResult {
        if let Some(task) = task
            && let TaskPayload::Completed { result } = task.task.payload
            && let Ok(result) = serde_json::from_value::<CallToolResult>(Value::Object(result))
        {
            return result;
        }
        let mut diagnostic = serde_json::to_value(crate::error::Diagnostic::outcome_unknown(None))
            .expect("static diagnostic");
        diagnostic["task_ref"] = json!(task_id);
        diagnostic["message"] = json!(
            "durable mutation was admitted but its native receipt is not yet confirmed; inspect the stored task before retrying"
        );
        CallToolResult::structured_error(diagnostic)
    }
}
/// The answer to a session_create whose task is still working. Once the child session
/// exists the create itself is done: the caller gets the session and reads the
/// first turn through `session_status`, `wait_await` or the parent callback. Before
/// that, the same session_create with the same request_key returns this same task,
/// because the intent is derived from the key.
pub fn working_create_result(task_id: &str, session_ref: Option<&str>) -> CallToolResult {
    match session_ref {
        Some(session_ref) => CallToolResult::structured(json!({
            "create": {"effect": "confirmed", "session_ref": session_ref},
            "prompt": {"effect": "pending", "status": "working"},
            "task_ref": task_id,
        })),
        None => CallToolResult::structured_error(json!({
            "code": "create_pending",
            "effect": "unknown",
            "retry": "safe_same_key",
            "task_ref": task_id,
            "message": "the session_create is admitted and still starting; repeat the same session_create with the same request_key to read its result",
        })),
    }
}

impl ServerHandler for ScopedTaskServer {
    fn get_info(&self) -> ServerConfig {
        let mut info = self.inner.get_info();
        info.capabilities = ServerCapabilities::builder()
            .enable_tools()
            .enable_tasks()
            .build();
        info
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
            return Ok(super::codex_cloud::list().await.into());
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
            return Ok(super::codex_cloud::launch(&self.authority, args)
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
        let response = self.inner.call_tool(request, ctx).await?;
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
                    return Ok(rmcp::model::CallToolResult::structured_error(diagnostic).into());
                }
            };
            let mut handle = CreateTaskResult::new(task.task.task);
            handle.meta = task.meta;
            return Ok(handle.into());
        }

        if is_create && content["state"] == "queued" {
            return Ok(CallToolResult::structured(
                json!({"state":"queued","effect":"pending","task_ref":id}),
            )
            .into());
        }
        Ok(self.completed_tool_result(id, is_create).await.into())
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

#[cfg(test)]
mod working_create_tests {
    use super::working_create_result;
    use serde_json::json;

    #[test]
    fn a_created_child_is_reported_with_its_session_while_the_turn_runs() {
        let result = working_create_result("create-operation:1", Some("session:abc"));
        assert_ne!(result.is_error, Some(true));
        let content = result.structured_content.unwrap();
        assert_eq!(
            content["create"],
            json!({"effect":"confirmed","session_ref":"session:abc"})
        );
        assert_eq!(content["prompt"]["effect"], "pending");
        assert_eq!(content["task_ref"], "create-operation:1");
    }

    #[test]
    fn a_create_without_a_session_yet_can_be_read_again_with_the_same_key() {
        let result = working_create_result("create-operation:1", None);
        assert_eq!(result.is_error, Some(true));
        let content = result.structured_content.unwrap();
        assert_eq!(content["code"], "create_pending");
        assert_eq!(content["retry"], "safe_same_key");
    }
}

#[cfg(test)]
mod task_route_tests {
    use super::task_eligible;

    #[test]
    fn legacy_and_flat_mutations_share_task_handling() {
        for tool in ["create", "session_create", "deliver", "deliver_message"] {
            assert!(task_eligible(tool), "{tool}");
        }
        assert!(!task_eligible("session_list"));
    }
}
