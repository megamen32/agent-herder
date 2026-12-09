//! Native MCP stdio boundary. The default server has no application attached.
use std::{future::Future, pin::Pin, sync::Arc, time::Duration};

use crate::{
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, IdentityError, OAuthAuthority, OAuthPolicy,
        PrivateResource, authenticate_oauth_request,
    },
    config::Config,
    mcp::catalog,
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig, Tool,
        ToolAnnotations,
    },
    service::RequestContext,
};
use serde_json::{Value, json};

/// The application must authorize each operation and its exact resources using
/// the trusted caller; a verified principal alone is not a grant.
pub type ApplicationFuture<'a> = Pin<Box<dyn Future<Output = Option<CallToolResult>> + Send + 'a>>;

#[derive(Clone)]
pub struct OpenCodeCallerSession(pub catalog::DeliveryPeer);

pub trait ApplicationPort: Send + Sync + 'static {
    /// None means this operation has no handler and must have no effect.
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a>;
}

/// Request-scoped gate for a trusted HTTP ingress. The ingress supplies the
/// Bearer value from the current HTTP request, never from MCP metadata.
/// This object stores no credential or identity between calls. The authority
/// must be the owner of the live token store, not another cached copy.
pub struct OAuthRequestGate {
    authority: Arc<dyn OAuthAuthority>,
    policy: OAuthPolicy,
    application: Arc<dyn ApplicationPort>,
}

impl OAuthRequestGate {
    pub fn new(
        authority: Arc<dyn OAuthAuthority>,
        policy: OAuthPolicy,
        application: Arc<dyn ApplicationPort>,
    ) -> Self {
        Self {
            authority,
            policy,
            application,
        }
    }

    pub async fn call(&self, bearer: &str, request: catalog::Request) -> CallToolResult {
        let identity = match authenticate_oauth_request(
            self.authority.as_ref(),
            bearer,
            &self.policy,
        )
        .await
        {
            Ok(identity) => identity,
            Err(_) => {
                return CallToolResult::structured_error(
                    json!({"code":"unauthorized", "effect":"none", "message":"OAuth authority rejected this request"}),
                );
            }
        };
        if matches!(
            &request,
            catalog::Request::Session(catalog::Session::Context { session_ref: None })
        ) {
            return CallToolResult::structured_error(
                json!({"code":"self_binding_required", "effect":"none", "message":"verified self-session binding required"}),
            );
        }
        self.application.call(&identity, request).await.unwrap_or_else(|| CallToolResult::structured_error(json!({"code":"unsupported", "effect":"none", "message":"operation is not connected"})))
    }
}

/// Read-only configuration-backed operations; no native action is attached.
pub struct ConfigApplication {
    config: Config,
    grants: Vec<Grant>,
}

/// Granting read on this exact resource permits listing all configured nodes.
pub const NODE_DISCOVERY_RESOURCE: &str = "herder:discover:nodes";

impl ConfigApplication {
    /// Grants must come from trusted server policy, never client metadata.
    pub fn new(config: Config, grants: Vec<Grant>) -> Self {
        Self { config, grants }
    }
}

impl ApplicationPort for ConfigApplication {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            match request {
                catalog::Request::Discover(catalog::Discover::Nodes {}) => {
                    if identity
                        .authorize(
                            &self.grants,
                            &PrivateResource::Resource(NODE_DISCOVERY_RESOURCE.into()),
                            Action::Read,
                        )
                        .is_err()
                    {
                        return Some(CallToolResult::structured_error(
                            json!({"code":"unauthorized", "effect":"none", "message":"node discovery requires a read grant"}),
                        ));
                    }
                    let nodes: Vec<_> = self
                        .config
                        .nodes
                        .iter()
                        .map(|node| json!({"id": node.id, "endpoint": node.endpoint}))
                        .collect();
                    Some(CallToolResult::structured(json!({"nodes": nodes})))
                }
                _ => None,
            }
        })
    }
}

struct OwnerIsolation {
    slots: Arc<tokio::sync::Semaphore>,
    read_timeout: Duration,
    mutation_timeout: Duration,
    retry_after: std::sync::Mutex<Option<std::time::Instant>>,
}

#[derive(Clone)]
pub struct NativeServer {
    identity: ConnectionIdentity,
    application: Option<Arc<dyn ApplicationPort>>,
    isolation: Option<Arc<OwnerIsolation>>,
    node_slots: Option<Arc<tokio::sync::Semaphore>>,
    workflow_save_waiter: Option<Arc<tokio::sync::Mutex<()>>>,
}

impl Default for NativeServer {
    fn default() -> Self {
        Self {
            identity: ConnectionIdentity::new(Caller::Unknown, None),
            application: None,
            isolation: None,
            node_slots: None,
            workflow_save_waiter: None,
        }
    }
}

impl NativeServer {
    /// Caller must come from a trusted authentication boundary, never MCP metadata.
    pub fn with_application(caller: Caller, application: Arc<dyn ApplicationPort>) -> Self {
        Self::with_connection_identity(ConnectionIdentity::new(caller, None), application)
    }

    /// The identity is verified externally and belongs only to this connection.
    pub fn with_connection_identity(
        identity: ConnectionIdentity,
        application: Arc<dyn ApplicationPort>,
    ) -> Self {
        Self {
            identity,
            application: Some(application),
            isolation: None,
            node_slots: None,
            workflow_save_waiter: None,
        }
    }

    /// Each trusted owner gets its own admission limit. Synchronous adapter I/O
    /// must never run on the MCP executor, including a current-thread runtime.
    pub fn with_owner_isolation(mut self) -> Self {
        self.isolation = Some(Arc::new(OwnerIsolation {
            slots: Arc::new(tokio::sync::Semaphore::new(4)),
            retry_after: Default::default(),
            mutation_timeout: Duration::from_secs(135),
            read_timeout: Duration::from_secs(20),
        }));
        self
    }

    pub fn set_node_slots(&mut self, slots: Arc<tokio::sync::Semaphore>) {
        self.node_slots = Some(slots);
    }
    pub(crate) fn with_workflow_save_wait(mut self) -> Self {
        self.workflow_save_waiter = Some(Arc::new(tokio::sync::Mutex::new(())));
        self
    }

    /// Narrow internal entry for a trusted application-internal caller.
    /// Same isolation, admission and fence as ordinary tool calls; never
    /// exposed through the public MCP surface.
    pub(crate) async fn call_application_entry(
        &self,
        request: catalog::Dispatched,
    ) -> Option<CallToolResult> {
        let application = self.application.as_ref()?;
        self.call_application(application, request, None).await
    }

    /// Effectful edge of `wait_await`: repeat the pure probe until the
    /// pure verdict ends it, the hold runs out, or the client cancels.
    async fn await_target(
        &self,
        application: &Arc<dyn ApplicationPort>,
        target: &catalog::AwaitKind,
        timeout_ms: Option<u64>,
        cancelled: impl Future<Output = ()>,
    ) -> CallToolResult {
        tokio::pin!(cancelled);
        use crate::mcp::await_turn::{self, Progress, Verdict};
        let clock = || {
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_millis() as u64)
                .unwrap_or(0)
        };
        let limit = Duration::from_millis(await_turn::timeout_ms(timeout_ms));
        let begun = std::time::Instant::now();
        let mut progress = Progress {
            started_ms: clock(),
            saw_running: false,
        };
        loop {
            let probe = catalog::Dispatched {
                request: await_turn::probe(target),
                access: catalog::Access::Read,
            };
            let read = self.call_application(application, probe, None).await;
            let (content, is_error) = match read {
                Some(result) => (
                    result.structured_content.unwrap_or(Value::Null),
                    result.is_error == Some(true),
                ),
                None => (json!({"code":"unsupported"}), true),
            };
            match await_turn::verdict(target, progress, &content, is_error, clock()) {
                Verdict::Done(outcome) if is_error => {
                    return CallToolResult::structured_error(outcome);
                }
                Verdict::Done(outcome) => return CallToolResult::structured(outcome),
                Verdict::Pending(next) => progress = next,
            }
            let last = content;
            let left = limit.saturating_sub(begun.elapsed());
            if left.is_zero() {
                return CallToolResult::structured(await_turn::timed_out(
                    target,
                    begun.elapsed().as_millis() as u64,
                    &last,
                ));
            }
            tokio::select! {
                _ = &mut cancelled => {
                    return CallToolResult::structured_error(json!({"code":"cancelled","effect":"none"}));
                }
                _ = tokio::time::sleep(left.min(Duration::from_millis(await_turn::POLL_INTERVAL_MS))) => {}
            }
        }
    }

    async fn call_application(
        &self,
        application: &Arc<dyn ApplicationPort>,
        request: catalog::Dispatched,
        ctx: Option<&RequestContext<RoleServer>>,
    ) -> Option<CallToolResult> {
        // These owner-policy operations use verified configuration only, so
        // discovery remains available even when this owner's adapter is busy.
        let local_discovery = matches!(
            &request.request,
            catalog::Request::Discover(
                catalog::Discover::Nodes {} | catalog::Discover::Instances { .. }
            )
        );
        let Some(isolation) = self.isolation.as_ref().filter(|_| !local_discovery) else {
            return application.call(&self.identity, request.request).await;
        };
        let read = request.access == catalog::Access::Read;
        if read
            && isolation
                .retry_after
                .lock()
                .unwrap()
                .is_some_and(|t| std::time::Instant::now() < t)
        {
            return Some(CallToolResult::structured_error(
                json!({"code":"owner_read_cooling_down","effect":"none"}),
            ));
        }
        let started = tokio::time::Instant::now();
        let acquire_node = || {
            self.node_slots
                .clone()
                .map(|slots| slots.try_acquire_owned())
                .transpose()
        };
        let node_busy = || {
            Some(CallToolResult::structured_error(
                json!({"code":"node_busy","effect":"none"}),
            ))
        };
        let owner_busy = || {
            Some(CallToolResult::structured_error(
                json!({"code":"owner_busy","effect":"none","message":"This owner has too many active requests"}),
            ))
        };
        let Ok(node_permit) = acquire_node() else {
            return node_busy();
        };
        let (permit, node_permit) = match isolation.slots.clone().try_acquire_owned() {
            Ok(permit) => (permit, node_permit),
            Err(_) => {
                let (
                    Some(waiter),
                    Some(ctx),
                    catalog::Request::Workflow(catalog::Workflow::Save { .. }),
                ) = (&self.workflow_save_waiter, ctx, &request.request)
                else {
                    return owner_busy();
                };
                // One live save may wait without tying up shared node capacity.
                drop(node_permit);
                let Ok(_waiter) = waiter.try_lock() else {
                    return owner_busy();
                };
                let permit = tokio::select! {
                    biased;
                    _ = ctx.ct.cancelled() => {
                        return Some(CallToolResult::structured_error(json!({"code":"cancelled","effect":"none"})));
                    }
                    result = tokio::time::timeout(
                        isolation.read_timeout,
                        isolation.slots.clone().acquire_owned(),
                    ) => {
                        let Ok(Ok(permit)) = result else { return owner_busy(); };
                        permit
                    }
                };
                let Ok(node_permit) = acquire_node() else {
                    return node_busy();
                };
                (permit, node_permit)
            }
        };
        let application = application.clone();
        let identity = self.identity.clone();
        let runtime = tokio::runtime::Handle::current();
        let (_read_lifetime, cancelled) = tokio::sync::oneshot::channel::<()>();
        let read_timeout = match &request.request {
            catalog::Request::Search(catalog::Search::Indexed(input))
                if input.mode != catalog::SearchMode::Exact =>
            {
                isolation.read_timeout + crate::rag::SEARCH_TIMEOUT
            }
            _ => isolation.read_timeout,
        };
        let mut task = tokio::task::spawn_blocking(move || {
            // Keep admission until the actual work ends, even if its caller
            // times out. Dropping a JoinHandle cannot cancel blocking native I/O.
            let _permits = (permit, node_permit);
            runtime.block_on(async {
                let call = application.call(&identity, request.request);
                if read {
                    tokio::select! {
                        biased;
                        _ = cancelled => None,
                        result = call => result,
                    }
                } else {
                    call.await
                }
            })
        });
        let result = if read {
            match tokio::time::timeout(read_timeout, task).await {
                Ok(result) => result,
                Err(_) => {
                    *isolation.retry_after.lock().unwrap() =
                        Some(std::time::Instant::now() + isolation.read_timeout);
                    return Some(CallToolResult::structured_error(
                        json!({"code":"owner_read_timeout","effect":"none","message":"Owner read exceeded its response deadline"}),
                    ));
                }
            }
        } else {
            // Submitted mutations retain their durable receipt and execution
            // guard until the adapter reports its bounded outcome. Never replay.
            match tokio::time::timeout_at(started + isolation.mutation_timeout, &mut task).await {
                Ok(result) => result,
                Err(_) => {
                    task.abort(); // Cancels only work that has not started.
                    return Some(CallToolResult::structured_error(json!({
                        "code":"owner_response_timeout","effect":"unknown","retry":"read_receipt",
                        "message":"Reconcile the original request key with the ledger and native state"
                    })));
                }
            }
        };
        match result {
            Ok(result) => result,
            Err(_) => Some(CallToolResult::structured_error(
                json!({"code":"owner_execution_unavailable","effect":if read {"none"} else {"unknown"},"retryable":false}),
            )),
        }
    }
}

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

fn tools() -> Vec<Tool> {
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
            tool.annotations = Some(ToolAnnotations::new().read_only(definition.read_only_hint));
            tool
        })
        .collect()
}

fn deprecated_result(
    mut result: CallToolResult,
    deprecated: Option<serde_json::Value>,
) -> CallToolResult {
    if let Some(deprecated) = deprecated
        && let Some(value) = result
            .structured_content
            .as_mut()
            .and_then(|value| value.as_object_mut())
    {
        value.insert("deprecated".into(), deprecated);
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
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build()).with_server_info(
            Implementation::new("agent-herder", env!("CARGO_PKG_VERSION")),
        )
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
        let mut server = self.clone();
        if matches!(server.identity.caller(), Caller::Principal(_))
            && let Some(parent) = ctx
                .extensions
                .get::<http::request::Parts>()
                .and_then(|parts| parts.extensions.get::<OpenCodeCallerSession>())
        {
            // This resolves the caller's declared session under the owner's principal; it is not transport-verified self binding.
            server.identity = server
                .identity
                .clone()
                .with_caller_session(Some(parent.0.clone()));
        }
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
            eprintln!(
                "deprecated herder MCP tool caller={:?} tool={} use={} removed_after={}",
                self.identity.caller(),
                request.name,
                deprecated["use"].as_str().unwrap_or("unknown"),
                deprecated["removed_after"].as_str().unwrap_or("unknown")
            );
        }
        let input = crate::mcp::await_turn::normalize_arguments(&request.name, raw_input);
        let parsed = match catalog::dispatch(&request.name, input) {
            Ok(parsed) => parsed,
            Err(catalog::DispatchError::UnknownTool) => {
                return Err(ErrorData::invalid_params("unknown tool", None));
            }
            // A tool-level error reaches the model, which can correct its
            // arguments; a JSON-RPC error is often dropped by proxies.
            Err(error) => {
                let detail = match error {
                    catalog::DispatchError::InvalidInput(error) => error.to_string(),
                    catalog::DispatchError::InvalidArguments(message) => message,
                    _ => "unclassified action".to_owned(),
                };
                return Ok(CallToolResult::structured_error(json!({
                    "code":"invalid_arguments","effect":"none","message":detail
                }))
                .into());
            }
        };
        if matches!(
            &parsed.request,
            catalog::Request::Session(catalog::Session::Context { session_ref: None })
        ) && let Err(error) = self.identity.require_self(None)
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
        if let Some(application) = &self.application {
            if parsed.access == catalog::Access::Mutate
                && !matches!(server.identity.caller(), Caller::Principal(_))
            {
                return Ok(CallToolResult::structured_error(json!({"code":"unsupported", "effect":"none", "message":"operation is not connected"})).into());
            }
            let read = parsed.access == catalog::Access::Read;
            let result = tokio::select! {
                biased;
                _ = ctx.ct.cancelled(), if read => return Err(ErrorData::internal_error("Read cancelled", None)),
                result = server.call_application(application, parsed, Some(&ctx)) => result,
            };
            if let Some(result) = result {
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
        Ok(CallToolResult::structured_error(
            json!({"code":"unsupported", "effect":"none", "message":"operation is not connected"}),
        )
        .into())
    }
}

pub async fn serve_stdio() -> Result<(), Box<dyn std::error::Error>> {
    serve_stdio_server(NativeServer::default()).await
}

pub async fn serve_stdio_server(server: NativeServer) -> Result<(), Box<dyn std::error::Error>> {
    server
        .serve(rmcp::transport::stdio())
        .await?
        .waiting()
        .await?;
    Ok(())
}

#[cfg(test)]
mod wire_tests {
    use super::*;
    use crate::auth::identity::{PrincipalId, VerifiedPrincipal};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    struct SlowApplication {
        calls: AtomicUsize,
    }
    impl ApplicationPort for SlowApplication {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            _: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                self.calls.fetch_add(1, Ordering::SeqCst);
                std::thread::sleep(Duration::from_millis(200));
                Some(CallToolResult::structured(json!({"completed":true})))
            })
        }
    }

    #[tokio::test]
    async fn timed_out_owner_read_keeps_capacity_and_mutations_keep_their_outcome() {
        let concrete = Arc::new(SlowApplication {
            calls: AtomicUsize::new(0),
        });
        let app: Arc<dyn ApplicationPort> = concrete.clone();
        let mut server =
            NativeServer::with_application(Caller::Unknown, app.clone()).with_owner_isolation();
        server.isolation = Some(Arc::new(OwnerIsolation {
            slots: Arc::new(tokio::sync::Semaphore::new(4)),
            retry_after: Default::default(),
            mutation_timeout: Duration::from_secs(135),
            read_timeout: Duration::from_millis(20),
        }));
        let read = || catalog::dispatch("discover_projects", json!({})).unwrap();
        let started = std::time::Instant::now();
        let result = server.call_application(&app, read(), None).await.unwrap();
        assert_eq!(
            result.structured_content.unwrap()["code"],
            "owner_read_timeout"
        );
        assert!(started.elapsed() < Duration::from_millis(150));
        assert_eq!(
            server.isolation.as_ref().unwrap().slots.available_permits(),
            3
        );
        let result = server.call_application(&app, read(), None).await.unwrap();
        assert_eq!(
            result.structured_content.unwrap()["code"],
            "owner_read_cooling_down"
        );
        assert_eq!(concrete.calls.load(Ordering::SeqCst), 1);

        tokio::time::sleep(Duration::from_millis(220)).await;
        let mutation = catalog::dispatch(
            "session_stop",
            json!({"session_ref":"fixture","request_key":"fixture"}),
        )
        .unwrap();
        let result = server.call_application(&app, mutation, None).await.unwrap();
        assert_eq!(result.structured_content.unwrap()["completed"], true);
        assert_eq!(concrete.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn mutation_deadline_keeps_node_slot_until_worker_finishes() {
        let concrete = Arc::new(SlowApplication {
            calls: AtomicUsize::new(0),
        });
        let app: Arc<dyn ApplicationPort> = concrete.clone();
        let mut owner =
            NativeServer::with_application(Caller::Unknown, app.clone()).with_owner_isolation();
        let node = Arc::new(tokio::sync::Semaphore::new(1));
        owner.set_node_slots(node.clone());
        Arc::get_mut(owner.isolation.as_mut().unwrap())
            .unwrap()
            .mutation_timeout = Duration::from_millis(60);
        let mut sibling =
            NativeServer::with_application(Caller::Unknown, app.clone()).with_owner_isolation();
        sibling.set_node_slots(node.clone());
        let mutation = catalog::dispatch(
            "session_stop",
            json!({"session_ref":"fixture","request_key":"fixture"}),
        )
        .unwrap();
        let result = owner.call_application(&app, mutation, None).await.unwrap();
        assert_eq!(result.structured_content.unwrap()["retry"], "read_receipt");
        let read = catalog::dispatch("discover_projects", json!({})).unwrap();
        let result = sibling.call_application(&app, read, None).await.unwrap();
        assert_eq!(result.structured_content.unwrap()["code"], "node_busy");
        // The worker returns the slot when the submitted operation finishes.
        let _permit = tokio::time::timeout(Duration::from_secs(2), node.acquire())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(concrete.calls.load(Ordering::SeqCst), 1);
    }

    /// A session that runs for two reads and then completes.
    struct TurnThatEnds(AtomicUsize);
    impl ApplicationPort for TurnThatEnds {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                assert!(matches!(
                    request,
                    catalog::Request::Session(catalog::Session::Status { .. })
                ));
                let n = self.0.fetch_add(1, Ordering::SeqCst);
                let status = if n < 2 { "running" } else { "completed" };
                Some(CallToolResult::structured(
                    json!({"status": status, "assistant": "готово", "failure": null}),
                ))
            })
        }
    }

    #[tokio::test]
    async fn await_holds_until_the_turn_ends_and_returns_the_answer() {
        let app = Arc::new(TurnThatEnds(AtomicUsize::new(0)));
        let caller = Caller::Principal(VerifiedPrincipal {
            id: PrincipalId("alice".into()),
        });
        let server = NativeServer::with_application(caller, app.clone());
        let application: Arc<dyn ApplicationPort> = app.clone();
        let target = catalog::AwaitKind::Session {
            session_ref: "session:child".into(),
        };
        let result = server
            .await_target(&application, &target, Some(60_000), std::future::pending())
            .await;
        let content = result.structured_content.unwrap();
        assert_eq!(content["status"], "ended");
        assert_eq!(content["assistant"], "готово");
        assert_eq!(app.0.load(Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn await_times_out_with_the_last_read() {
        struct AlwaysRunning;
        impl ApplicationPort for AlwaysRunning {
            fn call<'a>(
                &'a self,
                _: &'a ConnectionIdentity,
                _: catalog::Request,
            ) -> ApplicationFuture<'a> {
                Box::pin(async { Some(CallToolResult::structured(json!({"status":"running"}))) })
            }
        }
        let application: Arc<dyn ApplicationPort> = Arc::new(AlwaysRunning);
        let server = NativeServer::with_application(
            Caller::Principal(VerifiedPrincipal {
                id: PrincipalId("alice".into()),
            }),
            application.clone(),
        );
        let target = catalog::AwaitKind::Session {
            session_ref: "session:child".into(),
        };
        let result = server
            .await_target(&application, &target, Some(1), std::future::pending())
            .await;
        let content = result.structured_content.unwrap();
        assert_eq!(content["status"], "timeout");
        assert_eq!(content["last"]["status"], "running");
    }

    #[tokio::test]
    async fn configured_nodes_require_verified_principal_and_exact_read_grant() {
        let config = Config::from_json(r#"{"local_node_id":"one","nodes":[{"id":"one","endpoint":"https://one.invalid","authority":{"principal":"one","secret_ref":null},"instances":[]},{"id":"two","endpoint":"https://two.invalid","authority":{"principal":"two","secret_ref":null},"instances":[]}]}"#).unwrap();
        let alice = Caller::Principal(VerifiedPrincipal {
            id: PrincipalId("alice".into()),
        });
        let bob = Caller::Principal(VerifiedPrincipal {
            id: PrincipalId("bob".into()),
        });
        let grant = Grant {
            principal: PrincipalId("alice".into()),
            resource: PrivateResource::Resource(NODE_DISCOVERY_RESOURCE.into()),
            action: Action::Read,
        };
        let app = ConfigApplication::new(config.clone(), vec![grant.clone()]);
        for caller in [&Caller::Unknown, &Caller::NodeCredential, &bob] {
            let result = app
                .call(
                    &ConnectionIdentity::new(caller.clone(), None),
                    catalog::Request::Discover(catalog::Discover::Nodes {}),
                )
                .await
                .unwrap();
            assert_eq!(result.is_error, Some(true));
            assert!(
                !serde_json::to_string(&result)
                    .unwrap()
                    .contains("one.invalid")
            );
        }
        let no_grant = ConfigApplication::new(config.clone(), vec![]);
        let denied = no_grant
            .call(
                &ConnectionIdentity::new(alice.clone(), None),
                catalog::Request::Discover(catalog::Discover::Nodes {}),
            )
            .await
            .unwrap();
        assert_eq!(denied.is_error, Some(true));
        for wrong in [
            Grant {
                action: Action::Write,
                ..grant.clone()
            },
            Grant {
                resource: PrivateResource::Resource("other".into()),
                ..grant.clone()
            },
        ] {
            let denied = ConfigApplication::new(config.clone(), vec![wrong])
                .call(
                    &ConnectionIdentity::new(alice.clone(), None),
                    catalog::Request::Discover(catalog::Discover::Nodes {}),
                )
                .await
                .unwrap();
            assert_eq!(denied.is_error, Some(true));
        }

        let server = NativeServer::with_application(alice, Arc::new(app));
        let (client, io) = tokio::io::duplex(65536);
        let task =
            tokio::spawn(async move { server.serve(io).await.unwrap().waiting().await.unwrap() });
        let (read, mut write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28", "io.modelcontextprotocol/clientCapabilities":{}, "caller":"bob"});
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"_meta":meta,"name":"discover_nodes","arguments":{}}});
        write
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let response: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        assert_eq!(
            response["result"]["structuredContent"]["nodes"],
            json!([{"id":"one","endpoint":"https://one.invalid"},{"id":"two","endpoint":"https://two.invalid"}])
        );
        drop(write);
        drop(lines);
        task.await.unwrap();
    }

    struct FakeApp(AtomicUsize);
    impl ApplicationPort for FakeApp {
        fn call<'a>(
            &'a self,
            identity: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                assert_eq!(*identity.caller(), Caller::Unknown);
                if matches!(
                    request,
                    catalog::Request::Discover(catalog::Discover::Instances { .. })
                ) {
                    return None;
                }
                assert!(matches!(
                    request,
                    catalog::Request::Discover(catalog::Discover::Nodes {})
                ));
                self.0.fetch_add(1, Ordering::SeqCst);
                Some(CallToolResult::structured(json!({"fake": "read"})))
            })
        }
    }

    #[tokio::test]
    async fn wire_injected_app_rejects_before_effect() {
        let app = Arc::new(FakeApp(AtomicUsize::new(0)));
        let server = NativeServer::with_application(Caller::Unknown, app.clone());
        let (client, io) = tokio::io::duplex(65536);
        let task =
            tokio::spawn(async move { server.serve(io).await.unwrap().waiting().await.unwrap() });
        let (read, mut write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28", "io.modelcontextprotocol/clientCapabilities":{}, "io.modelcontextprotocol/clientInfo":{"name":"admin", "version":"1"}});
        let mut requests = vec![
            json!({"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":meta}}),
            json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"_meta":meta,"name":"discover_nodes","arguments":{}}}),
            json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"_meta":meta,"name":"discover_nodes","arguments":{"extra":true}}}),
            json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"_meta":meta,"name":"deliver_message","arguments":{"session_ref":"s","message":"m","mode":"current","request_key":"k"}}}),
        ];
        let mut old = meta.clone();
        old["io.modelcontextprotocol/protocolVersion"] = json!("2025-06-18");
        requests.push(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"_meta":old,"name":"discover_nodes","arguments":{}}}));
        requests.push(json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"_meta":meta,"name":"discover_instances","arguments":{}}}));
        for (index, request) in requests.iter().enumerate() {
            write
                .write_all(format!("{request}\n").as_bytes())
                .await
                .unwrap();
            let response: Value =
                serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            match index {
                0 => assert!(response.get("result").is_some(), "{response}"),
                1 => assert_eq!(response["result"]["structuredContent"]["fake"], "read"),
                2 => {
                    assert_eq!(response["result"]["isError"], true, "{response}");
                    assert_eq!(
                        response["result"]["structuredContent"]["code"],
                        "invalid_arguments"
                    );
                    assert_eq!(response["result"]["structuredContent"]["effect"], "none");
                }
                4 => assert!(response.get("error").is_some(), "{response}"),
                3 => {
                    assert_eq!(response["result"]["isError"], true);
                    assert_eq!(response["result"]["structuredContent"]["effect"], "none");
                }
                5 => {
                    assert_eq!(response["result"]["isError"], true);
                    assert_eq!(
                        response["result"]["structuredContent"]["code"],
                        "unsupported"
                    );
                    assert_eq!(response["result"]["structuredContent"]["effect"], "none");
                }
                _ => unreachable!(),
            }
        }
        assert_eq!(app.0.load(Ordering::SeqCst), 1);
        drop(write);
        drop(lines);
        task.await.unwrap();
    }

    async fn wire_exchange(
        write: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
        lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        message: &Value,
    ) -> Value {
        write
            .write_all(format!("{message}\n").as_bytes())
            .await
            .unwrap();
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap()
    }

    struct WorkflowWithHeldReads {
        workflows: crate::workflows::WorkflowApplication,
        started: tokio::sync::Semaphore,
        release: tokio::sync::Semaphore,
    }

    impl ApplicationPort for WorkflowWithHeldReads {
        fn call<'a>(
            &'a self,
            identity: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                if matches!(
                    request,
                    catalog::Request::Session(catalog::Session::Messages { .. })
                ) {
                    self.started.add_permits(1);
                    self.release.acquire().await.unwrap().forget();
                    return Some(CallToolResult::structured(json!({"messages":[]})));
                }
                self.workflows.call(identity, request).await
            })
        }
    }

    #[tokio::test]
    async fn workflow_save_waits_for_existing_owner_capacity() {
        use crate::application::scoped_stop::{ScopedAuthority, mcp_task_server::ScopedTaskServer};

        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("state.db");
        let authority = Arc::new(
            ScopedAuthority::new(
                database.clone(),
                directory.path().join("gate"),
                "test".into(),
            )
            .unwrap(),
        );
        let app = Arc::new(WorkflowWithHeldReads {
            workflows: crate::workflows::WorkflowApplication::open(&database).unwrap(),
            started: tokio::sync::Semaphore::new(0),
            release: tokio::sync::Semaphore::new(0),
        });
        let identity = ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal {
                id: PrincipalId("test-owner".into()),
            }),
            None,
        );
        let mut server = ScopedTaskServer::new(identity, vec![], authority, app.clone())
            .with_workflow_save_wait();
        let node = Arc::new(tokio::sync::Semaphore::new(8));
        server.set_node_slots(node.clone());
        let (client, io) = tokio::io::duplex(65536);
        let task =
            tokio::spawn(async move { server.serve(io).await.unwrap().waiting().await.unwrap() });
        let (read, mut write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28", "io.modelcontextprotocol/clientCapabilities":{}, "io.modelcontextprotocol/clientInfo":{"name":"admission-test","version":"1"}});
        let call = |id, name, arguments| json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"_meta":meta,"name":name,"arguments":arguments}});
        for id in 1..=4 {
            let read = call(
                id,
                "session_messages",
                json!({"session_ref":"session:fixture"}),
            );
            write
                .write_all(format!("{read}\n").as_bytes())
                .await
                .unwrap();
        }
        tokio::time::timeout(Duration::from_secs(3), app.started.acquire_many(4))
            .await
            .unwrap()
            .unwrap()
            .forget();
        assert_eq!(node.available_permits(), 4);

        let source = "export default async function main() { return 'fixture'; }";
        let args = json!({"name":"admission-fixture","source":source,"triggers":[]});
        let save = call(5, "workflow_save", args.clone());
        write
            .write_all(format!("{save}\n").as_bytes())
            .await
            .unwrap();
        let early = tokio::time::timeout(Duration::from_millis(100), lines.next_line()).await;
        assert!(
            early.is_err(),
            "save replied before an owner slot returned: {early:?}"
        );
        assert_eq!(
            node.available_permits(),
            4,
            "waiting must not hold node capacity"
        );
        let second = call(
            8,
            "workflow_save",
            json!({"name":"refused-fixture","source":source}),
        );
        let refused = wire_exchange(&mut write, &mut lines, &second).await;
        assert_eq!(refused["id"], 8, "{refused}");
        assert_eq!(
            refused["result"]["structuredContent"]["code"], "owner_busy",
            "{refused}"
        );
        assert_eq!(refused["result"]["structuredContent"]["effect"], "none");
        assert!(!database.with_extension("workflows.json").exists());

        app.release.add_permits(1);
        let mut saved = None;
        for _ in 0..2 {
            let line = tokio::time::timeout(Duration::from_secs(10), lines.next_line())
                .await
                .unwrap()
                .unwrap()
                .unwrap();
            let response: Value = serde_json::from_str(&line).unwrap();
            if response["id"] == 5 {
                saved = Some(response);
            }
        }
        let saved = saved.expect("one response must be the admitted save");
        assert_eq!(
            saved["result"]["structuredContent"]["workflow"]["source"], source,
            "{saved}"
        );
        assert_eq!(
            node.available_permits(),
            5,
            "three reads still hold their leases"
        );

        app.release.add_permits(3);
        for _ in 0..3 {
            lines.next_line().await.unwrap().unwrap();
        }
        let replay = wire_exchange(&mut write, &mut lines, &call(6, "workflow_save", args)).await;
        let get = call(7, "workflow_get", json!({"name":"admission-fixture"}));
        let readback = wire_exchange(&mut write, &mut lines, &get).await;
        let saved = &readback["result"]["structuredContent"]["workflow"];
        assert_eq!(saved["source"], source, "{readback}");
        assert_eq!(saved["triggers"], json!([]));
        assert_eq!(&replay["result"]["structuredContent"]["workflow"], saved);
        let refused = call(9, "workflow_get", json!({"name":"refused-fixture"}));
        let missing = wire_exchange(&mut write, &mut lines, &refused).await;
        assert_eq!(
            missing["result"]["structuredContent"]["code"], "workflow_not_found",
            "{missing}"
        );
        drop(write);
        drop(lines);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn legacy_initialize_handshake_negotiates_a_revision_and_serves_without_inline_metadata()
    {
        let app = Arc::new(FakeApp(AtomicUsize::new(0)));
        let server = NativeServer::with_application(Caller::Unknown, app.clone());
        let (client, io) = tokio::io::duplex(65536);
        let task =
            tokio::spawn(async move { server.serve(io).await.unwrap().waiting().await.unwrap() });
        let (read, mut write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        let initialize = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"legacy-client","version":"1"}}});
        let response = wire_exchange(&mut write, &mut lines, &initialize).await;
        assert_eq!(
            response["result"]["protocolVersion"], "2025-06-18",
            "{response}"
        );
        assert!(
            response["result"]["capabilities"]["tools"].is_object(),
            "{response}"
        );
        write
            .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
            .await
            .unwrap();
        let listing = wire_exchange(
            &mut write,
            &mut lines,
            &json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
        )
        .await;
        let names: Vec<&str> = listing["result"]["tools"]
            .as_array()
            .map(|tools| {
                tools
                    .iter()
                    .filter_map(|tool| tool["name"].as_str())
                    .collect()
            })
            .unwrap_or_default();
        assert!(
            [
                "discover_nodes",
                "session_list",
                "session_create",
                "deliver_message"
            ]
            .iter()
            .all(|name| names.contains(name)),
            "{listing}"
        );
        let call = json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"discover_nodes","arguments":{}}});
        let response = wire_exchange(&mut write, &mut lines, &call).await;
        assert_eq!(
            response["result"]["structuredContent"]["fake"], "read",
            "{response}"
        );
        assert_eq!(app.0.load(Ordering::SeqCst), 1);
        // The inline contract exists for 2026-07-28 only: an older revision
        // declared in _meta is not a lifecycle this server answers.
        let inline = json!({"jsonrpc":"2.0","id":4,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2025-06-18","io.modelcontextprotocol/clientCapabilities":{}}}});
        let response = wire_exchange(&mut write, &mut lines, &inline).await;
        assert_eq!(response["error"]["code"], -32602, "{response}");
        drop(write);
        drop(lines);
        task.await.unwrap();
    }
}
