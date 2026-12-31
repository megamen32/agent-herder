//! Several existing AHAP instances behind one native MCP process.
//! Each binding retains its own trusted authority, account state and grants.
use super::{
    owner_launch, owner_native_opencode,
    owner_opencode::{self, BoundOwner},
    scoped_profile::OpenedOwner,
};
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
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};
use std::{borrow::Cow, collections::HashSet, sync::Arc};

#[path = "owner_fleet.rs"]
mod owner_fleet;
#[path = "owner_multi/roster.rs"]
pub(super) mod roster;
#[path = "owner_multi/route_assemble.rs"]
mod route_assemble;
#[cfg(test)]
#[path = "owner_multi/route_assemble_tests.rs"]
mod route_assemble_tests;
#[path = "owner_multi/route_decide.rs"]
mod route_decide;
#[cfg(test)]
#[path = "owner_multi/route_decide_tests.rs"]
mod route_decide_tests;
#[path = "owner_multi/route_effects.rs"]
mod route_effects;
#[path = "owner_multi/route_listing.rs"]
mod route_listing;
#[path = "owner_multi/route_listing_decide.rs"]
mod route_listing_decide;
#[cfg(test)]
#[path = "owner_multi/route_listing_decide_tests.rs"]
mod route_listing_decide_tests;
use route_assemble::{ambiguous_listing, self_binding_required};
use route_decide::Branch;

struct MultiOwner {
    /// One snapshot of the owners, taken when the request arrives.
    bindings: Arc<Vec<Arc<BoundOwner>>>,
}
#[path = "owner_multi/host_identity.rs"]
mod host_identity;
pub(super) use host_identity::canonical_host_id;

#[path = "wait_routes.rs"]
mod wait_routes;

impl MultiOwner {
    /// Routes one tool call. The branch comes from the pure `route_decide::branch`;
    /// each branch's effects live in `route_effects` and `route_listing`.
    async fn route_call(
        &self,
        request: CallToolRequestParams,
        ctx: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        let args = request.arguments.clone().unwrap_or_default();
        let views = self.views();
        match route_decide::branch(request.name.as_ref(), &args, &views) {
            Branch::Call(index) => self.bindings[index].server.call_tool(request, ctx).await,
            Branch::Denied(code) => Ok(denied(code)),
            Branch::ModelQuotas => self.model_quotas(args).await,
            Branch::Watch => Ok(super::owner_watch::call(&self.bindings, request, ctx).await),
            Branch::AwaitWorkflow(run_id) => self.await_workflow(run_id, request, args, ctx).await,
            Branch::AwaitSession(session) | Branch::Register(session) => {
                self.call_session(&session, request, ctx).await
            }
            Branch::SelectSession {
                queue,
                session,
                host,
            } => {
                self.select_session(queue, &session, host.as_deref(), request, ctx)
                    .await
            }
            Branch::Deliver(plan) => self.deliver(plan, request, ctx).await,
            Branch::NativeReference => self.route_native_reference(request, ctx).await,
            Branch::SessionRef(session) => self.route_session_ref(session, request, ctx).await,
            Branch::WaitStatus => self.wait_status(&args, request, ctx).await,
            Branch::RuleRef(rule_ref) => self.route_rule(&rule_ref, request, ctx).await,
            Branch::ResourceBind(execution) => self.resource_bind(execution, request, ctx).await,
            Branch::Reconcile(child) => self.reconcile(child, request, ctx).await,
            Branch::SelfBindingRequired => Ok(self_binding_required()),
            Branch::AmbiguousListing(candidates) => Ok(ambiguous_listing(&views, &candidates)),
            Branch::Fanout(plan) => self.fanout(plan, &args, request, ctx).await,
            Branch::SwitchAll(targets) => self.switch_all(targets, request, ctx).await,
        }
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
use list_shape::*;
#[cfg(test)]
use listing::*;
use port::*;
use routes::*;
pub(super) use serve::serve_bindings;
pub use serve::{LiveOwners, SwapError, build_http, serve};
