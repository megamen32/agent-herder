use std::sync::Arc;
use super::*;

#[derive(Debug, PartialEq)]
pub(super) enum AwaitRoute {
    Instance(String),
    Session(String),
    Workflow(String),
}

/// Where `wait action=await` must run: the owner of the awaited session or
/// workflow run. Pure over the call arguments.
pub(super) fn await_route(
    tool: &str,
    args: Option<&serde_json::Map<String, Value>>,
) -> Option<AwaitRoute> {
    let args = args?;
    let input = Value::Object(args.clone());
    if herder::mcp::catalog::routed_tool(tool) != "wait"
        || herder::mcp::catalog::routed_action(tool, &input).as_deref() != Some("await")
    {
        return None;
    }
    let normalized =
        herder::mcp::await_turn::normalize_arguments(tool, Value::Object(args.clone()));
    let target = normalized.get("target")?;
    let text = |key: &str| target.get(key).and_then(Value::as_str).map(str::to_owned);
    if let Some(instance) = text("instance_ref") {
        return Some(AwaitRoute::Instance(instance));
    }
    match target.get("kind").and_then(Value::as_str)? {
        "session" => text("session_ref").map(AwaitRoute::Session),
        "workflow_run" => text("run_id").map(AwaitRoute::Workflow),
        _ => None,
    }
}

pub(super) fn workflow_owner(bindings: &[Arc<BoundOwner>], run_id: &str) -> Option<String> {
    let mut databases = HashSet::new();
    let mut owner = None;
    for binding in bindings.iter().filter(|binding| binding.workflow_engine) {
        let db = &binding.policy.db;
        if !databases.insert(db) {
            continue;
        }
        let Some(job) = WorkflowApplication::read_job(db, run_id).ok()? else {
            continue;
        };
        let instance = WorkflowApplication::job_owner(&job).or_else(|| {
            bindings
                .iter()
                .find(|candidate| candidate.legacy_workflow_owner && &candidate.policy.db == db)
                .map(|candidate| candidate.instance.instance_id.as_str())
        })?;
        if owner.replace(instance.to_owned()).is_some() {
            return None;
        }
    }
    owner
}

pub(super) fn register_route(
    tool: &str,
    args: Option<&serde_json::Map<String, Value>>,
) -> Option<String> {
    let args = args?;
    let input = Value::Object(args.clone());
    if herder::mcp::catalog::routed_tool(tool) != "wait"
        || herder::mcp::catalog::routed_action(tool, &input).as_deref() != Some("register")
    {
        return None;
    }
    let session = args.get("session_ref")?.as_str()?;
    herder::application::claude_web_parent::cloud_wait_session(session)
        .is_none()
        .then(|| session.to_owned())
}

pub(super) fn routed_action_for(
    tool: &str,
    args: Option<&serde_json::Map<String, Value>>,
) -> Option<String> {
    herder::mcp::catalog::routed_action(tool, &Value::Object(args.cloned().unwrap_or_default()))
}
