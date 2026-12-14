//! Native MCP stdio boundary. The default server has no application attached.
use std::{
    collections::HashMap,
    future::Future,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::Duration,
};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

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
#[derive(Clone)]
pub struct FleetSnapshot;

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
    active: Mutex<HashMap<u64, AdmissionLabel>>,
    read_timeout: Duration,
    mutation_timeout: Duration,
    retry_after: std::sync::Mutex<Option<std::time::Instant>>,
    waiters: Arc<Semaphore>,
    create_preflights: Arc<Semaphore>,
    registry_reads: Arc<Semaphore>,
    workflow_saves: Arc<Semaphore>,
    workflow_controls: Arc<Semaphore>,
    stop_holds: Arc<Semaphore>,
    queued_creates: Mutex<HashMap<String, (String, String)>>,
}

pub const DEFAULT_OWNER_REQUEST_LIMIT: usize = 8;
pub const MAX_OWNER_REQUEST_LIMIT: usize = 8;

#[derive(Clone)]
pub(crate) struct CreateAdmission {
    isolation: Arc<OwnerIsolation>,
    node_slots: Option<Arc<Semaphore>>,
    label: AdmissionLabel,
}

#[derive(Clone)]
struct AdmissionLabel {
    owner: Option<Arc<str>>,
    caller: Option<String>,
    method: String,
}

type Permits = (OwnedSemaphorePermit, Option<OwnedSemaphorePermit>);

pub(crate) struct ActiveRequest {
    isolation: Arc<OwnerIsolation>,
    permits: Option<Permits>,
    label: AdmissionLabel,
    id: u64,
    started: std::time::Instant,
    reason: Mutex<&'static str>,
}

impl ActiveRequest {
    fn new(permits: Permits, label: AdmissionLabel, isolation: Arc<OwnerIsolation>) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let request = Self {
            isolation,
            permits: Some(permits),
            label,
            id: NEXT.fetch_add(1, Ordering::Relaxed),
            started: std::time::Instant::now(),
            reason: Mutex::new("worker_interrupted"),
        };
        request
            .isolation
            .active
            .lock()
            .unwrap()
            .insert(request.id, request.label.clone());
        if let Some(owner) = &request.label.owner {
            let started_at_ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis();
            eprintln!(
                "herder_owner_admission {}",
                json!({"event":"start","request":request.id,"owner":owner.as_ref(),"caller":request.label.caller,"method":request.label.method,"started_at_ms":started_at_ms})
            );
        }
        request
    }

    pub(crate) fn set_reason(&self, reason: &'static str) {
        *self.reason.lock().unwrap() = reason;
    }
}

impl Drop for ActiveRequest {
    fn drop(&mut self) {
        self.isolation.active.lock().unwrap().remove(&self.id);
        drop(self.permits.take());
        if let Some(owner) = &self.label.owner {
            eprintln!(
                "herder_owner_admission {}",
                json!({"event":"end","request":self.id,"owner":owner.as_ref(),"caller":self.label.caller,"method":self.label.method,"elapsed_ms":self.started.elapsed().as_millis(),"reason":*self.reason.get_mut().unwrap()})
            );
        }
    }
}

tokio::task_local! {
    pub(crate) static QUEUED_CREATE: CreateAdmission;
    static ACTIVE_REQUEST: Arc<ActiveRequest>;
    static HOLD_ONLY_STOP: ();
}

/// A nested blocking worker can outlive its application-level response deadline.
pub fn retain_admission() -> Option<impl Send> {
    ACTIVE_REQUEST.try_with(Arc::clone).ok()
}

pub(crate) fn hold_only_stop() -> bool {
    HOLD_ONLY_STOP.try_with(|_| ()).is_ok()
}

impl CreateAdmission {
    fn try_acquire(&self) -> Result<Permits, &'static str> {
        let node = self
            .node_slots
            .clone()
            .map(|slots| slots.try_acquire_owned())
            .transpose()
            .map_err(|_| "node_busy")?;
        let owner = self
            .isolation
            .slots
            .clone()
            .try_acquire_owned()
            .map_err(|_| "owner_busy")?;
        Ok((owner, node))
    }
    pub(crate) fn reserve(
        &self,
        intent: String,
        payload: String,
        record: impl FnOnce() -> Result<String, crate::application::scoped_stop::GateError>,
    ) -> Result<(String, Option<CreateReservation>), &'static str> {
        let mut queued = self.isolation.queued_creates.lock().unwrap();
        if let Some((expected, task)) = queued.get(&intent) {
            return if payload == *expected {
                Ok((task.clone(), None))
            } else {
                Err("idempotency_conflict")
            };
        }
        let pending = self
            .isolation
            .waiters
            .clone()
            .try_acquire_owned()
            .map_err(|_| "owner_queue_full")?;
        let task = record().map_err(|error| match error {
            crate::application::scoped_stop::GateError::IdempotencyConflict => {
                "idempotency_conflict"
            }
            _ => "create_queue_unavailable",
        })?;
        queued.insert(intent.clone(), (payload, task.clone()));
        Ok((
            task,
            Some(CreateReservation {
                isolation: self.isolation.clone(),
                intent,
                _pending: pending,
            }),
        ))
    }

    async fn acquire_permits(&self) -> Permits {
        loop {
            let owner = self
                .isolation
                .slots
                .clone()
                .acquire_owned()
                .await
                .expect("owner slots stay open");
            let Some(node) = &self.node_slots else {
                return (owner, None);
            };
            if let Ok(permit) = node.clone().try_acquire_owned() {
                return (owner, Some(permit));
            }
            drop(owner);
            let node = node
                .clone()
                .acquire_owned()
                .await
                .expect("node slots stay open");
            if let Ok(owner) = self.isolation.slots.clone().try_acquire_owned() {
                return (owner, Some(node));
            }
            drop(node);
        }
    }

    pub(crate) async fn acquire(&self) -> ActiveRequest {
        ActiveRequest::new(
            self.acquire_permits().await,
            self.label.clone(),
            self.isolation.clone(),
        )
    }
}

pub(crate) struct CreateReservation {
    isolation: Arc<OwnerIsolation>,
    intent: String,
    _pending: OwnedSemaphorePermit,
}

impl Drop for CreateReservation {
    fn drop(&mut self) {
        self.isolation
            .queued_creates
            .lock()
            .unwrap()
            .remove(&self.intent);
    }
}

#[derive(Clone)]
pub struct NativeServer {
    identity: ConnectionIdentity,
    application: Option<Arc<dyn ApplicationPort>>,
    isolation: Option<Arc<OwnerIsolation>>,
    node_slots: Option<Arc<tokio::sync::Semaphore>>,
    create_queue_app: Option<Arc<dyn ApplicationPort>>,
    owner_label: Option<Arc<str>>,
    saturated_stop_hold: bool,
}

impl Default for NativeServer {
    fn default() -> Self {
        Self {
            identity: ConnectionIdentity::new(Caller::Unknown, None),
            application: None,
            isolation: None,
            node_slots: None,
            create_queue_app: None,
            owner_label: None,
            saturated_stop_hold: false,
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
            create_queue_app: None,
            owner_label: None,
            saturated_stop_hold: false,
        }
    }

    /// Each trusted owner gets its own admission limit. Synchronous adapter I/O
    /// must never run on the MCP executor, including a current-thread runtime.
    pub fn with_owner_isolation(mut self) -> Self {
        self.set_owner_request_limit(DEFAULT_OWNER_REQUEST_LIMIT);
        self
    }
    pub fn set_owner_request_limit(&mut self, limit: usize) {
        assert!((1..=MAX_OWNER_REQUEST_LIMIT).contains(&limit));
        self.isolation = Some(Arc::new(OwnerIsolation {
            slots: Arc::new(Semaphore::new(limit)),
            active: Mutex::default(),
            retry_after: Default::default(),
            mutation_timeout: Duration::from_secs(135),
            read_timeout: Duration::from_secs(20),
            waiters: Arc::new(Semaphore::new(DEFAULT_OWNER_REQUEST_LIMIT)),
            create_preflights: Arc::new(Semaphore::new(DEFAULT_OWNER_REQUEST_LIMIT)),
            registry_reads: Arc::new(Semaphore::new(2)),
            workflow_saves: Arc::new(Semaphore::new(1)),
            workflow_controls: Arc::new(Semaphore::new(4)),
            stop_holds: Arc::new(Semaphore::new(1)),
            queued_creates: Mutex::default(),
        }));
    }

    pub fn set_node_slots(&mut self, slots: Arc<tokio::sync::Semaphore>) {
        self.node_slots = Some(slots);
    }
    pub(crate) fn set_owner_label(&mut self, label: String) {
        self.owner_label = Some(Arc::from(label));
    }
    pub(crate) fn set_create_queue_application(&mut self, application: Arc<dyn ApplicationPort>) {
        self.create_queue_app = Some(application);
    }
    pub(crate) fn enable_saturated_stop_hold(&mut self) {
        self.saturated_stop_hold = true;
    }

    /// Narrow internal entry for a trusted application-internal caller.
    /// Same isolation, admission and fence as ordinary tool calls; never
    /// exposed through the public MCP surface.
    pub(crate) async fn call_application_entry(
        &self,
        request: catalog::Dispatched,
    ) -> Option<CallToolResult> {
        let application = self.application.as_ref()?;
        self.call_application(application, request).await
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
        let deadline = tokio::time::Instant::now() + limit;
        let mut last = Value::Null;
        let mut progress = Progress {
            started_ms: clock(),
            saw_running: false,
        };
        loop {
            let probe = catalog::Dispatched {
                request: await_turn::probe(target),
                access: catalog::Access::Read,
            };
            let read = tokio::select! {
                _ = &mut cancelled => {
                    return CallToolResult::structured_error(json!({"code":"cancelled","effect":"none"}));
                }
                _ = tokio::time::sleep_until(deadline) => {
                    return CallToolResult::structured(await_turn::timed_out(
                        target, begun.elapsed().as_millis() as u64, &last,
                    ));
                }
                read = self.call_application(application, probe) => read,
            };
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
            last = content;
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
    ) -> Option<CallToolResult> {
        self.call_application_with_method(application, request, None)
            .await
    }

    async fn call_application_with_method(
        &self,
        application: &Arc<dyn ApplicationPort>,
        request: catalog::Dispatched,
        method: Option<&str>,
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
        if matches!(
            &request.request,
            catalog::Request::Workflow(
                catalog::Workflow::Save { .. }
                    | catalog::Workflow::Get { .. }
                    | catalog::Workflow::List { .. }
                    | catalog::Workflow::Status { .. }
                    | catalog::Workflow::Resume { .. }
                    | catalog::Workflow::Answer { .. }
                    | catalog::Workflow::Artifact { .. }
                    | catalog::Workflow::Cancel { .. }
            ) | catalog::Request::JobGet(_)
                | catalog::Request::JobList(_)
        ) {
            let save = matches!(
                &request.request,
                catalog::Request::Workflow(catalog::Workflow::Save { .. })
            );
            let (slots, busy) = if save {
                (&isolation.workflow_saves, "workflow_save_busy")
            } else {
                (&isolation.workflow_controls, "workflow_control_busy")
            };
            let Ok(permit) = slots.clone().try_acquire_owned() else {
                return Some(CallToolResult::structured_error(
                    json!({"code":busy,"effect":"none"}),
                ));
            };
            let read = request.access == catalog::Access::Read;
            let timeout = if read {
                isolation.read_timeout
            } else {
                isolation.mutation_timeout
            };
            let application = application.clone();
            let identity = self.identity.clone();
            let runtime = tokio::runtime::Handle::current();
            let mut task = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                runtime.block_on(application.call(&identity, request.request))
            });
            let code = match tokio::time::timeout(timeout, &mut task).await {
                Ok(Ok(result)) => return result,
                Ok(Err(_)) => "owner_worker_unavailable",
                Err(_) => {
                    task.abort(); // Already running workers keep their permits until they exit.
                    if read {
                        "owner_read_timeout"
                    } else {
                        "owner_response_timeout"
                    }
                }
            };
            return Some(CallToolResult::structured_error(
                json!({"code":code,"effect":if read { "none" } else { "unknown" }}),
            ));
        }
        if matches!(
            &request.request,
            catalog::Request::Session(catalog::Session::Resolve { .. })
        ) {
            // Registry lookups check scope without entering a native adapter.
            let Ok(permit) = isolation.registry_reads.clone().try_acquire_owned() else {
                return Some(CallToolResult::structured_error(
                    json!({"code":"registry_busy","effect":"none"}),
                ));
            };
            let application = application.clone();
            let identity = self.identity.clone();
            let runtime = tokio::runtime::Handle::current();
            return tokio::task::spawn_blocking(move || {
                let _permit = permit;
                runtime.block_on(application.call(&identity, request.request))
            })
            .await
            .unwrap_or_else(|_| {
                Some(CallToolResult::structured_error(
                    json!({"code":"registry_unavailable","effect":"none"}),
                ))
            });
        }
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
        let read_timeout = match &request.request {
            catalog::Request::Search(catalog::Search::Indexed(input))
                if input.mode != catalog::SearchMode::Exact =>
            {
                isolation.read_timeout + crate::rag::SEARCH_TIMEOUT
            }
            _ => isolation.read_timeout,
        };
        let admission = CreateAdmission {
            isolation: isolation.clone(),
            node_slots: self.node_slots.clone(),
            label: AdmissionLabel {
                owner: self.owner_label.clone(),
                caller: match self.identity.caller() {
                    Caller::Principal(p) => Some(p.id.0.clone()),
                    _ => None,
                },
                method: method.unwrap_or("internal").to_owned(),
            },
        };
        let queue_create = self.create_queue_app.is_some()
            && matches!(
                &request.request,
                catalog::Request::Create(catalog::Create::Create { .. })
            );
        // A retry must attach to its accepted ticket even if a slot has since opened.
        let slots = if queue_create
            && !isolation
                .queued_creates
                .try_lock()
                .is_ok_and(|queued| queued.is_empty())
        {
            Err("owner_queued")
        } else {
            admission.try_acquire()
        };
        let (permit, node_permit) = match slots {
            Ok(permits) => permits,
            Err(_) if queue_create => {
                let Ok(preflight) = isolation.create_preflights.clone().try_acquire_owned() else {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"owner_queue_full","effect":"none"}),
                    ));
                };
                let application = self.create_queue_app.as_ref().unwrap().clone();
                let identity = self.identity.clone();
                let runtime = tokio::runtime::Handle::current();
                return tokio::task::spawn_blocking(move || {
                    let _preflight = preflight;
                    runtime.block_on(
                        QUEUED_CREATE
                            .scope(admission, application.call(&identity, request.request)),
                    )
                })
                .await
                .unwrap_or_else(|_| {
                    Some(CallToolResult::structured_error(
                        json!({"code":"create_queue_unavailable","effect":"unknown"}),
                    ))
                });
            }
            Err(_)
                if self.saturated_stop_hold
                    && matches!(&request.request, catalog::Request::Stop(_)) =>
            {
                // Persist the scoped hold without issuing a native interrupt.
                let Ok(permit) = isolation.stop_holds.clone().try_acquire_owned() else {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"stop_hold_busy","effect":"none"}),
                    ));
                };
                let application = application.clone();
                let identity = self.identity.clone();
                let runtime = tokio::runtime::Handle::current();
                let job = tokio::task::spawn_blocking(move || {
                    let _permit = permit;
                    runtime.block_on(
                        HOLD_ONLY_STOP.scope((), application.call(&identity, request.request)),
                    )
                });
                return match tokio::time::timeout(isolation.mutation_timeout, job).await {
                    Ok(Ok(reply)) => reply,
                    _ => Some(CallToolResult::structured_error(
                        json!({"code":"stop_hold_unconfirmed","effect":"unknown"}),
                    )),
                };
            }
            Err(_)
                if method.is_some() && !matches!(&request.request, catalog::Request::Stop(_)) =>
            {
                let Ok(_waiting) = isolation.waiters.clone().try_acquire_owned() else {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"owner_queue_full","effect":"none"}),
                    ));
                };
                let Ok(permits) = tokio::time::timeout_at(
                    started + isolation.read_timeout,
                    admission.acquire_permits(),
                )
                .await
                else {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"owner_queue_timeout","effect":"none"}),
                    ));
                };
                permits
            }
            Err(code) => {
                if code == "owner_busy" {
                    let active = isolation.active.lock().unwrap();
                    let holders: Vec<_> = active
                        .values()
                        .map(|label| json!({"method":label.method, "caller":label.caller}))
                        .collect();
                    return Some(CallToolResult::structured_error(
                        json!({"code":code,"effect":"none","retry_after_ms":250,"holders":holders}),
                    ));
                }
                return Some(CallToolResult::structured_error(
                    json!({"code":code,"effect":"none"}),
                ));
            }
        };
        let application = application.clone();
        let identity = self.identity.clone();
        let runtime = tokio::runtime::Handle::current();
        let active = Arc::new(ActiveRequest::new(
            (permit, node_permit),
            admission.label,
            isolation.clone(),
        ));
        let mut task = tokio::task::spawn_blocking(move || {
            // Keep admission until the actual work ends, even if its caller
            // times out: an adapter may be joining its own blocking worker.
            let result = runtime.block_on(
                ACTIVE_REQUEST.scope(active.clone(), application.call(&identity, request.request)),
            );
            active.set_reason(match &result {
                Some(reply) if reply.is_error != Some(true) => "completed",
                Some(_) => "error",
                None => "unsupported",
            });
            result
        });
        let result = if read {
            match tokio::time::timeout_at(started + read_timeout, task).await {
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
            // Declared parent, not transport-verified self binding.
            server.identity = server.identity.clone().with_caller_session(Some(parent.0.clone()));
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
                return Ok(CallToolResult::structured_error(json!({
                    "code":"invalid_arguments","effect":"none","message":detail
                }))
                .into());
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
                result = server.call_application_with_method(application, parsed, Some(request.name.as_ref())) => result,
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
    async fn read_deadline_keeps_both_permits_until_nested_native_work_exits() {
        nested_read_keeps_permits(false).await;
    }

    #[tokio::test]
    async fn disconnected_read_keeps_both_permits_until_native_work_exits() {
        nested_read_keeps_permits(true).await;
    }

    async fn nested_read_keeps_permits(disconnect: bool) {
        struct NestedRead {
            release: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            started: Arc<tokio::sync::Notify>,
        }
        impl ApplicationPort for NestedRead {
            fn call<'a>(
                &'a self,
                _: &'a ConnectionIdentity,
                _: catalog::Request,
            ) -> ApplicationFuture<'a> {
                let release = self.release.lock().unwrap().take().unwrap();
                let started = self.started.clone();
                Box::pin(async move {
                    tokio::task::spawn_blocking(move || {
                        started.notify_one();
                        release.recv_timeout(Duration::from_secs(3)).unwrap();
                    })
                    .await
                    .unwrap();
                    Some(CallToolResult::structured(json!({})))
                })
            }
        }
        let (release, held) = std::sync::mpsc::channel();
        let started = Arc::new(tokio::sync::Notify::new());
        let app: Arc<dyn ApplicationPort> = Arc::new(NestedRead {
            release: Mutex::new(Some(held)),
            started: started.clone(),
        });
        let mut server =
            NativeServer::with_application(Caller::Unknown, app.clone()).with_owner_isolation();
        let isolation = Arc::get_mut(server.isolation.as_mut().unwrap()).unwrap();
        isolation.read_timeout = if disconnect {
            Duration::from_secs(3)
        } else {
            Duration::from_millis(100)
        };
        let owner_slots = isolation.slots.clone();
        let owner_limit = owner_slots.available_permits();
        let node_slots = Arc::new(tokio::sync::Semaphore::new(1));
        server.set_node_slots(node_slots.clone());
        let request = catalog::dispatch("discover_projects", json!({})).unwrap();
        let call =
            tokio::spawn(async move { server.call_application(&app, request).await.unwrap() });
        tokio::time::timeout(Duration::from_secs(2), started.notified())
            .await
            .unwrap();
        if disconnect {
            call.abort();
            assert!(call.await.unwrap_err().is_cancelled());
        } else {
            let result = call.await.unwrap();
            assert_eq!(
                result.structured_content.unwrap()["code"],
                "owner_read_timeout"
            );
        }
        let early = tokio::time::timeout(Duration::from_millis(60), node_slots.acquire()).await;
        let held_owner = owner_slots.available_permits();
        release.send(()).unwrap();
        assert!(
            early.is_err(),
            "node permit released before the native read exited"
        );
        assert_eq!(held_owner, owner_limit - 1);
        let permit = tokio::time::timeout(Duration::from_secs(2), node_slots.acquire())
            .await
            .unwrap()
            .unwrap();
        drop(permit);
        assert_eq!(owner_slots.available_permits(), owner_limit);
        assert_eq!(node_slots.available_permits(), 1);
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
            active: Mutex::default(),
            retry_after: Default::default(),
            mutation_timeout: Duration::from_secs(135),
            read_timeout: Duration::from_millis(20),
            waiters: Arc::new(Semaphore::new(DEFAULT_OWNER_REQUEST_LIMIT)),
            create_preflights: Arc::new(Semaphore::new(DEFAULT_OWNER_REQUEST_LIMIT)),
            registry_reads: Arc::new(Semaphore::new(2)),
            workflow_saves: Arc::new(Semaphore::new(1)),
            workflow_controls: Arc::new(Semaphore::new(4)),
            stop_holds: Arc::new(Semaphore::new(1)),
            queued_creates: Mutex::default(),
        }));
        let read = || catalog::dispatch("discover_projects", json!({})).unwrap();
        let started = std::time::Instant::now();
        let result = server.call_application(&app, read()).await.unwrap();
        assert_eq!(
            result.structured_content.unwrap()["code"],
            "owner_read_timeout"
        );
        assert!(started.elapsed() < Duration::from_millis(150));
        assert_eq!(
            server.isolation.as_ref().unwrap().slots.available_permits(),
            3
        );
        let result = server.call_application(&app, read()).await.unwrap();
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
        let result = server.call_application(&app, mutation).await.unwrap();
        assert_eq!(result.structured_content.unwrap()["completed"], true);
        assert_eq!(concrete.calls.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn workflow_control_bypasses_occupied_session_slots() {
        let app: Arc<dyn ApplicationPort> = Arc::new(SlowApplication {
            calls: AtomicUsize::new(0),
        });
        let mut server = NativeServer::with_application(Caller::Unknown, app.clone());
        server.set_owner_request_limit(1);
        let admission = CreateAdmission {
            isolation: server.isolation.clone().unwrap(),
            node_slots: None,
            label: AdmissionLabel {
                owner: None,
                caller: None,
                method: "session_deliver".into(),
            },
        };
        let _held = admission.acquire().await;
        let read = catalog::dispatch("discover_projects", json!({})).unwrap();
        let refused = server
            .call_application(&app, read)
            .await
            .unwrap()
            .structured_content
            .unwrap();
        assert_eq!(refused["code"], "owner_busy");
        assert!(refused["retry_after_ms"].as_u64().unwrap() > 0);
        assert_eq!(refused["holders"][0]["method"], "session_deliver");

        for request in [
            catalog::dispatch("workflow_status", json!({"run_id":"run"})).unwrap(),
            catalog::dispatch(
                "workflow_save",
                json!({"name":"fixture","source":"export default async function main() {}"}),
            )
            .unwrap(),
        ] {
            let reply = tokio::time::timeout(
                Duration::from_secs(2),
                server.call_application(&app, request),
            )
            .await
            .unwrap()
            .unwrap();
            assert_eq!(reply.structured_content.unwrap()["completed"], true);
        }
    }

    #[tokio::test]
    async fn workflow_control_deadlines_and_save_backpressure() {
        struct BlockedSave {
            release: Mutex<Option<std::sync::mpsc::Receiver<()>>>,
            started: tokio::sync::Notify,
        }
        impl ApplicationPort for BlockedSave {
            fn call<'a>(
                &'a self,
                _: &'a ConnectionIdentity,
                request: catalog::Request,
            ) -> ApplicationFuture<'a> {
                Box::pin(async move {
                    if matches!(
                        request,
                        catalog::Request::Workflow(catalog::Workflow::Save { .. })
                    ) {
                        let release = self.release.lock().unwrap().take().unwrap();
                        self.started.notify_one();
                        let _ = release.recv_timeout(Duration::from_secs(3));
                    } else {
                        std::thread::sleep(Duration::from_millis(200));
                    }
                    Some(CallToolResult::structured(json!({"completed":true})))
                })
            }
        }
        let (release, receiver) = std::sync::mpsc::channel();
        let worker = Arc::new(BlockedSave {
            release: Mutex::new(Some(receiver)),
            started: tokio::sync::Notify::new(),
        });
        let app: Arc<dyn ApplicationPort> = worker.clone();
        let mut server = NativeServer::with_application(Caller::Unknown, app.clone());
        server.set_owner_request_limit(1);
        let isolation = Arc::get_mut(server.isolation.as_mut().unwrap()).unwrap();
        isolation.read_timeout = Duration::from_millis(20);
        isolation.mutation_timeout = Duration::from_millis(100);
        let save = || {
            catalog::dispatch(
                "workflow_save",
                json!({"name":"fixture","source":"fixture"}),
            )
            .unwrap()
        };
        let status = || catalog::dispatch("workflow_status", json!({"run_id":"run"})).unwrap();
        let first = server.call_application(&app, save());
        let (first, started) = tokio::join!(
            first,
            tokio::time::timeout(Duration::from_secs(1), worker.started.notified())
        );
        started.unwrap();
        let first = first.unwrap().structured_content.unwrap();
        assert_eq!(first["code"], "owner_response_timeout");
        assert_eq!(first["effect"], "unknown");
        for (request, code, effect) in [
            (save(), "workflow_save_busy", "none"),
            (status(), "owner_read_timeout", "none"),
        ] {
            let result = server
                .call_application(&app, request)
                .await
                .unwrap()
                .structured_content
                .unwrap();
            assert_eq!(result["code"], code);
            assert_eq!(result["effect"], effect);
        }
        let controls = &server.isolation.as_ref().unwrap().workflow_controls;
        drop(release);
        let _saturated = controls.acquire_many(4).await.unwrap();
        let result = server.call_application(&app, status()).await.unwrap();
        assert_eq!(
            result.structured_content.unwrap()["code"],
            "workflow_control_busy"
        );
    }
    #[tokio::test]
    async fn workflow_wait_deadline_includes_status_probe() {
        let app: Arc<dyn ApplicationPort> = Arc::new(SlowApplication {
            calls: AtomicUsize::new(0),
        });
        let server =
            NativeServer::with_application(Caller::Unknown, app.clone()).with_owner_isolation();
        let target = catalog::AwaitKind::WorkflowRun {
            run_id: "run".into(),
            instance_ref: None,
        };
        let result = tokio::time::timeout(
            Duration::from_millis(100),
            server.await_target(&app, &target, Some(10), std::future::pending()),
        )
        .await
        .unwrap();
        assert_eq!(result.structured_content.unwrap()["status"], "timeout");
        let result = tokio::time::timeout(
            Duration::from_millis(100),
            server.await_target(
                &app,
                &target,
                Some(1_000),
                tokio::time::sleep(Duration::from_millis(10)),
            ),
        )
        .await
        .unwrap();
        assert_eq!(result.structured_content.unwrap()["code"], "cancelled");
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
        let result = owner.call_application(&app, mutation).await.unwrap();
        assert_eq!(result.structured_content.unwrap()["retry"], "read_receipt");
        let read = catalog::dispatch("discover_projects", json!({})).unwrap();
        let result = sibling.call_application(&app, read).await.unwrap();
        assert_eq!(result.structured_content.unwrap()["code"], "node_busy");
        // The worker returns the slot when the submitted operation finishes.
        let _permit = tokio::time::timeout(Duration::from_secs(2), node.acquire())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(concrete.calls.load(Ordering::SeqCst), 1);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn shared_node_wakes_waiting_owner_without_permit_livelock() {
        let server = NativeServer::with_application(
            Caller::Unknown,
            Arc::new(SlowApplication {
                calls: AtomicUsize::new(0),
            }),
        )
        .with_owner_isolation();
        let node = Arc::new(tokio::sync::Semaphore::new(8));
        let held = node.clone().acquire_many_owned(8).await.unwrap();
        let admission = CreateAdmission {
            isolation: server.isolation.unwrap(),
            node_slots: Some(node),
            label: AdmissionLabel {
                owner: None,
                caller: None,
                method: "create".into(),
            },
        };
        let release = Arc::new(tokio::sync::Notify::new());
        let (ready, mut arrivals) = tokio::sync::mpsc::channel(9);
        for _ in 0..9 {
            let admission = admission.clone();
            let ready = ready.clone();
            let release = release.clone();
            tokio::spawn(async move {
                let active = admission.acquire().await;
                ready.send(()).await.unwrap();
                release.notified().await;
                drop(active);
            });
        }
        drop(held);
        for _ in 0..8 {
            tokio::time::timeout(Duration::from_secs(2), arrivals.recv())
                .await
                .unwrap()
                .unwrap();
        }
        release.notify_waiters();
        tokio::time::timeout(Duration::from_secs(2), arrivals.recv())
            .await
            .unwrap()
            .unwrap();
        release.notify_waiters();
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
