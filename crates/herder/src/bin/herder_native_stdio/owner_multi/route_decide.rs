//! Pure routing decisions of `MultiOwner::route_call`: which branch runs and
//! which bound owner (by index into the bindings) it names. The effect layer
//! reads each binding once into a `BindingView` and performs the chosen branch.
//! No I/O, no clock, no environment: the same inputs always give the same
//! branch. The branch order below is the order the former `route_call` used;
//! the first matching branch wins.
use super::host_identity::canonical_host_id;
use super::listing::{is_instance_scoped_listing, serves_listing};
use super::routes::{AwaitRoute, await_route, register_route, routed_action_for};
use herder::application::claude_web_parent::{cloud_channel, cloud_wait_session};
use herder::mcp::catalog::{COORDINATION_TOOLS, routed_tool};
use serde_json::{Map, Value, json};

/// Routing facts of one bound owner, read once by the effect layer.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct BindingView {
    pub(super) instance_id: String,
    pub(super) node: String,
    pub(super) harness: String,
    pub(super) adapter_available: bool,
    pub(super) workflow_engine: bool,
    pub(super) native_queue: bool,
    pub(super) indexed_search: bool,
}

/// The branch a call takes. Every variant names what the effect layer does.
#[derive(Debug, PartialEq)]
pub(super) enum Branch {
    /// Call the bound owner at this index.
    Call(usize),
    /// Answer with this denial code without calling an owner.
    Denied(&'static str),
    ModelQuotas,
    Watch,
    AwaitWorkflow(String),
    AwaitSession(String),
    Register(String),
    /// `queue_get`/`queue_resume` (queue) or `export`: the owner that
    /// authorizes the session is the one that answers.
    SelectSession {
        queue: bool,
        session: String,
        host: Option<String>,
    },
    Deliver(DeliverPlan),
    NativeReference,
    SessionRef(String),
    WaitStatus,
    RuleRef(String),
    ResourceBind(Option<String>),
    Reconcile(Option<String>),
    SelfBindingRequired,
    /// Several instances serve an instance-scoped listing; name the candidates.
    AmbiguousListing(Vec<usize>),
    Fanout(FanoutPlan),
    SwitchAll(Vec<usize>),
}

#[derive(Debug, PartialEq)]
pub(super) enum DeliverPlan {
    Denied(&'static str),
    Call(usize),
    /// Several owners share a host and harness: resolve once on `candidates[0]`
    /// and pick the candidate whose instance the registry names.
    Resolve {
        candidates: Vec<usize>,
        harness: String,
        native_session_id: String,
        host: String,
    },
}

/// A listing answered by reading every selected owner and merging the rows.
#[derive(Debug, PartialEq)]
pub(super) struct FanoutPlan {
    pub(super) field: &'static str,
    pub(super) indexed: bool,
    pub(super) paged: bool,
    /// Indices of the owners that are read, in binding order.
    pub(super) targets: Vec<usize>,
}

/// The branch for one tool call. `views` lists the bound owners in order.
pub(super) fn branch(name: &str, args: &Map<String, Value>, views: &[BindingView]) -> Branch {
    // A neighbour's switch that stands for a joined tool routes like that tool.
    if let Some((joined_name, Value::Object(joined))) = herder::mcp::catalog::joined(name, &Value::Object(args.clone()))
        && joined_name != name
    {
        return branch(joined_name, &joined, views);
    }
    let route_name = routed_tool(name);
    let action = routed_action_for(name, Some(args));
    let action = action.as_deref();
    if route_name == "discover" && action == Some("model_quotas") {
        return Branch::ModelQuotas;
    }
    if route_name == "watch" {
        return Branch::Watch;
    }
    // `wait action=await` names its owner inside `target`, not at top level.
    if let Some(route) = await_route(name, Some(args)) {
        return match route {
            AwaitRoute::Instance(instance) => match index_by_instance(views, &instance) {
                Some(index) => Branch::Call(index),
                None => Branch::Denied("instance_or_session_required"),
            },
            AwaitRoute::Session(session) => Branch::AwaitSession(session),
            AwaitRoute::Workflow(run_id) => Branch::AwaitWorkflow(run_id),
        };
    }
    if let Some(session) = register_route(name, Some(args)) {
        return Branch::Register(session);
    }
    if route_name == "export" && (args.contains_key("link")
        || session_argument(args).is_some_and(|s| s.starts_with("https://claude.ai/"))) {
        return index_by_instance(views, "claude-web")
            .map_or(Branch::Denied("claude_web_unavailable"), Branch::Call);
    }
    let cloud_create = route_name == "create" && action == Some("cloud");
    if views.len() == 1 || route_name == "accounts" || cloud_create {
        return Branch::Call(primary_index(views));
    }
    let queue = route_name == "session" && matches!(action, Some("queue_get" | "queue_resume"));
    if queue || route_name == "export" {
        return match session_argument(args) {
            Some(session) => Branch::SelectSession {
                queue,
                session: session.to_owned(),
                host: args
                    .get("hostId")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            },
            None => Branch::Denied("invalid_request"),
        };
    }
    if route_name == "deliver"
        && action.is_none()
        && let Some(target) = args.get("target")
    {
        return Branch::Deliver(deliver_plan(target, views));
    }
    if route_name == "session" && action == Some("resolve") {
        return Branch::Call(primary_index(views));
    }
    if let Some(instance) = args.get("instance_ref").and_then(Value::as_str) {
        return match index_by_instance(views, instance) {
            Some(index) => Branch::Call(index),
            None => Branch::Denied("invalid_instance"),
        };
    }
    if let Some(session) = args.get("session_ref").and_then(Value::as_str) {
        if route_name == "session" && action == Some("status") {
            return Branch::NativeReference;
        }
        if route_name == "session" && matches!(action, Some("recent" | "context" | "messages")) {
            return Branch::NativeReference;
        }
        if matches!(route_name, "automation" | "wait") && cloud_wait_session(session).is_some() {
            return Branch::Call(0);
        }
        // No owner registers a claude.ai address; every owner can send to it.
        if route_name == "deliver" && cloud_wait_session(session).is_some() {
            return Branch::Call(primary_index(views));
        }
        // A channel is registered; only its owner knows its current session.
        if let Some(channel) = cloud_channel(session) {
            return Branch::SessionRef(channel.to_owned());
        }
        return Branch::SessionRef(session.to_owned());
    }
    if route_name == "automation" && action == Some("wait_status") {
        return Branch::WaitStatus;
    }
    if route_name == "automation"
        && let Some(rule_ref) = args.get("rule_ref").and_then(Value::as_str)
        && is_process_or_wait_rule(rule_ref)
    {
        return Branch::RuleRef(rule_ref.to_owned());
    }
    if route_name == "resource" {
        if action == Some("bind") {
            return Branch::ResourceBind(
                args.get("execution_ref")
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            );
        }
        return Branch::Call(primary_index(views));
    }
    if route_name == "automation" && action == Some("reconcile") {
        return Branch::Reconcile(
            args.get("child_ref")
                .and_then(Value::as_str)
                .map(str::to_owned),
        );
    }
    if COORDINATION_TOOLS.contains(&route_name) {
        return Branch::Call(primary_index(views));
    }
    let action = action.unwrap_or("");
    if route_name == "session" && action == "context" {
        return Branch::SelfBindingRequired;
    }
    if route_name == "discover"
        && action == "set_extension"
        && args.get("instance_ref").is_none_or(Value::is_null)
        && matches!(args.get("change").and_then(Value::as_str), Some("enable" | "disable" | "project_only"))
    {
        return Branch::SwitchAll(
            views.iter().enumerate().map(|(index, _)| index).collect(),
        );
    }
    listing_branch(route_name, action, args, views)
}

/// Listings: the single-owner shortcut, the instance-scoped listings, then the
/// merged fan-out. Unknown tools are denied.
fn listing_branch(
    route_name: &str,
    action: &str,
    args: &Map<String, Value>,
    views: &[BindingView],
) -> Branch {
    let indexed = route_name == "search"
        && (action == "indexed"
            || args.contains_key("mode")
            || args.get("scope") == Some(&json!("indexed")));
    if (route_name == "search" && action == "search" && !indexed)
        || (route_name == "sessions" && action == "list")
    {
        let node = args.get("node_ref").and_then(Value::as_str);
        let owners: Vec<usize> = views
            .iter()
            .enumerate()
            .filter(|(_, view)| node.is_none_or(|node| node == view.node))
            .map(|(index, _)| index)
            .collect();
        if let [only] = owners.as_slice() {
            return Branch::Call(*only);
        }
    }
    if is_instance_scoped_listing(route_name) {
        let candidates: Vec<usize> = views
            .iter()
            .enumerate()
            .filter(|(_, view)| {
                view.adapter_available
                    && serves_listing(route_name, view.workflow_engine, &view.harness)
            })
            .map(|(index, _)| index)
            .collect();
        return match candidates.as_slice() {
            [one] => Branch::Call(*one),
            [] => Branch::Denied("instance_or_session_required"),
            _ => Branch::AmbiguousListing(candidates),
        };
    }
    let Some(field) = fanout_field(route_name, action, indexed) else {
        return Branch::Denied("instance_or_session_required");
    };
    let node = args.get("node_ref").and_then(Value::as_str);
    let mut targets = read_targets(views, node, indexed);
    if indexed && let Some(harnesses) = named_harnesses(args) {
        targets.retain(|&index| harnesses.contains(&views[index].harness.as_str()));
        if targets.is_empty() {
            return Branch::Denied("harness_not_found");
        }
    }
    Branch::Fanout(FanoutPlan {
        field,
        indexed,
        paged: (field == "hits" && !indexed) || field == "sessions",
        targets,
    })
}

/// The harnesses a transcript search names; an empty list names none.
fn named_harnesses(args: &Map<String, Value>) -> Option<Vec<&str>> {
    let names: Vec<_> = args.get("harnesses")?.as_array()?.iter().filter_map(Value::as_str).collect();
    (!names.is_empty()).then_some(names)
}

/// The field of the merged answer that a listing fills.
pub(super) fn fanout_field(route_name: &str, action: &str, indexed: bool) -> Option<&'static str> {
    if indexed {
        return Some("results");
    }
    match (route_name, action) {
        ("discover", "nodes") => Some("nodes"),
        ("discover", "instances") => Some("instances"),
        ("discover", "projects") => Some("projects"),
        ("sessions", "list") => Some("sessions"),
        ("search", "search") => Some("hits"),
        ("automation", "list") => Some("rules"),
        _ => None,
    }
}

/// Process, wait and autopilot rule references are located in the exact owner.
pub(super) fn is_process_or_wait_rule(rule_ref: &str) -> bool {
    rule_ref.starts_with("process-rule:")
        || rule_ref.starts_with("wait-rule:")
        || rule_ref.starts_with("autopilot-rule:")
}

/// The session named by `sessionId`, else `session_ref`. A non-string value
/// under `sessionId` is not replaced by `session_ref`.
pub(super) fn session_argument(args: &Map<String, Value>) -> Option<&str> {
    args.get("sessionId")
        .or_else(|| args.get("session_ref"))
        .and_then(Value::as_str)
}

/// The owner that answers when no narrower route applies: the first bound
/// owner whose adapter is available, else the first binding.
pub(super) fn primary_index(views: &[BindingView]) -> usize {
    views
        .iter()
        .position(|view| view.adapter_available)
        .unwrap_or(0)
}

pub(super) fn index_by_instance(views: &[BindingView], instance: &str) -> Option<usize> {
    views.iter().position(|view| view.instance_id == instance)
}

/// The owner for a `deliver` with a structured target.
pub(super) fn deliver_plan(target: &Value, views: &[BindingView]) -> DeliverPlan {
    let Some(host) = target.get("hostId").and_then(Value::as_str) else {
        return DeliverPlan::Denied("invalid_target");
    };
    let Some(harness) = target.get("harness").and_then(Value::as_str) else {
        return DeliverPlan::Denied("invalid_target");
    };
    let Some(native_session_id) = target.get("nativeSessionId").and_then(Value::as_str) else {
        return DeliverPlan::Denied("invalid_target");
    };
    let host = canonical_host_id(host);
    let candidates: Vec<usize> = views
        .iter()
        .enumerate()
        .filter(|(_, view)| canonical_host_id(&view.node) == host && view.harness == harness)
        .map(|(index, _)| index)
        .collect();
    match candidates.as_slice() {
        [] => DeliverPlan::Denied("owner_profile_mismatch"),
        [one] => DeliverPlan::Call(*one),
        _ => DeliverPlan::Resolve {
            candidates,
            harness: harness.to_owned(),
            native_session_id: native_session_id.to_owned(),
            host: host.to_owned(),
        },
    }
}

/// After a shared resolve: the candidate whose instance the registry names.
pub(super) fn pick_resolved(
    views: &[BindingView],
    candidates: &[usize],
    instance: Option<&str>,
) -> Option<usize> {
    candidates
        .iter()
        .copied()
        .find(|&index| Some(views[index].instance_id.as_str()) == instance)
}

/// Owners that may answer a session lookup: queue calls only reach owners with
/// a native queue, and a host filter keeps the canonical host only.
pub(super) fn session_candidates(
    views: &[BindingView],
    queue: bool,
    host: Option<&str>,
) -> Vec<usize> {
    views
        .iter()
        .enumerate()
        .filter(|(_, view)| !queue || view.native_queue)
        .filter(|(_, view)| {
            host.is_none_or(|h| canonical_host_id(h) == canonical_host_id(&view.node))
        })
        .map(|(index, _)| index)
        .collect()
}

/// A second match for a unique owner is an ambiguity, reported by its code.
pub(super) fn claim_unique(
    selected: Option<usize>,
    index: usize,
    ambiguous: &'static str,
) -> Result<usize, &'static str> {
    match selected {
        Some(_) => Err(ambiguous),
        None => Ok(index),
    }
}

/// Read targets for a fan-out, as a plain selection over the views.
pub(super) fn read_targets(views: &[BindingView], node: Option<&str>, indexed: bool) -> Vec<usize> {
    views
        .iter()
        .enumerate()
        .filter(|(_, view)| {
            node.is_none_or(|node| node == view.node) && (!indexed || view.indexed_search)
        })
        .map(|(index, _)| index)
        .collect()
}
