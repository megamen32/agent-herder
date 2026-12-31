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
    mcp::{catalog, catalog_watch},
};
use rmcp::{
    ErrorData, RoleServer, ServerHandler, ServiceExt,
    model::{
        CallToolRequestParams, CallToolResponse, CallToolResult, Implementation, ListToolsResult,
        PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig,
        SubscriptionFilter, Tool, ToolAnnotations,
    },
    service::{RequestContext, SubscriptionContext},
};
use serde_json::{Value, json};
mod coordination_receipt;
pub(crate) use coordination_receipt::compact_coordination_receipt;
mod message_tail;
pub(crate) use message_tail::{message_last, trim_message_result};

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

    /// The harness behind an instance, for a port that reaches several.
    fn instance_harness(&self, _instance_ref: &str) -> Option<String> {
        None
    }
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
        let last = message_last(&request);
        let result = self.application.call(&identity, request).await.unwrap_or_else(|| CallToolResult::structured_error(json!({"code":"unsupported", "effect":"none", "message":"operation is not connected"})));
        trim_message_result(result, last)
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
    coordination_reads: Arc<Semaphore>,
    workflow_saves: Arc<Semaphore>,
    workflow_controls: Arc<Semaphore>,
    stop_holds: Arc<Semaphore>,
    queued_creates: Mutex<HashMap<String, (String, String)>>,
}

pub const DEFAULT_OWNER_REQUEST_LIMIT: usize = 8;
pub const MAX_OWNER_REQUEST_LIMIT: usize = super::limits::MAX_CONFIGURED_LIMIT;

#[derive(Clone)]
pub(crate) struct CreateAdmission {
    isolation: Arc<OwnerIsolation>,
    node_slots: Option<Arc<Semaphore>>,
    /// Set for a read: the share of the node slots that reads may hold.
    read_slots: Option<Arc<Semaphore>>,
    label: AdmissionLabel,
}

#[derive(Clone)]
struct AdmissionLabel {
    owner: Option<Arc<str>>,
    caller: Option<String>,
    method: String,
}

/// Owner slot, node slot, and for a read its share of the node slots.
type Permits = (OwnedSemaphorePermit, Option<OwnedSemaphorePermit>, Option<OwnedSemaphorePermit>);

pub(crate) struct ActiveRequest {
    isolation: Arc<OwnerIsolation>,
    permits: Option<Permits>,
    list_permit: Option<OwnedSemaphorePermit>,
    label: AdmissionLabel,
    id: u64,
    started: std::time::Instant,
    reason: Mutex<&'static str>,
    /// `code` of an error reply, so the owner journal says why a call failed.
    code: Mutex<Option<String>>,
}

mod active_request;
mod read_failure;
mod admission;
mod dispatch;
mod handler;
pub mod guide;
pub mod window;
pub use handler::tools;
mod native_server;
#[cfg(test)]
mod wire_protocol_tests;
#[cfg(test)]
mod wire_tests;

tokio::task_local! {
    pub(crate) static QUEUED_CREATE: (CreateAdmission, Option<tokio::time::Instant>);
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


#[derive(Clone)]
pub struct NativeServer {
    identity: ConnectionIdentity,
    application: Option<Arc<dyn ApplicationPort>>,
    isolation: Option<Arc<OwnerIsolation>>,
    node_slots: Option<Arc<tokio::sync::Semaphore>>,
    node_read_slots: Option<Arc<tokio::sync::Semaphore>>,
    node_list_slots: Option<Arc<tokio::sync::Semaphore>>,
    create_queue_app: Option<Arc<dyn ApplicationPort>>,
    owner_label: Option<Arc<str>>,
    saturated_stop_hold: bool,
}

impl NativeServer {
    /// Whether both servers answer through the same application object.
    pub(crate) fn same_application(&self, other: &Self) -> bool {
        match (&self.application, &other.application) {
            (Some(ours), Some(theirs)) => Arc::ptr_eq(ours, theirs),
            _ => false,
        }
    }
}

impl Default for NativeServer {
    fn default() -> Self {
        Self {
            identity: ConnectionIdentity::new(Caller::Unknown, None),
            application: None,
            isolation: None,
            node_slots: None,
            node_read_slots: None,
            node_list_slots: None,
            create_queue_app: None,
            owner_label: None,
            saturated_stop_hold: false,
        }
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
