use super::*;
use super::roster::{Roster, snapshot};
use herder::workflows::fleet_route::{FleetTarget, fleet_route};

/// Lets a workflow `ask` route step create, prompt and read a child session
/// on any owner instance of this process. Each call runs through that
/// owner's own server, limits and receipts, as the operator panel does.
pub(super) struct FleetPort {
    bindings: std::sync::Weak<Roster<BoundOwner>>,
}

impl FleetPort {
    /// Attaches only once the process has several owners: a set of one keeps
    /// the single-owner routing it always had. Called at start and after each add.
    pub(super) fn attach(bindings: &Arc<Roster<BoundOwner>>) {
        if bindings.len() > 1 {
            herder::workflows::attach_fleet(Arc::new(Self {
                bindings: Arc::downgrade(bindings),
            }));
        }
    }
}

impl herder::mcp::transport::ApplicationPort for FleetPort {
    fn instance_harness(&self, instance_ref: &str) -> Option<String> {
        let owner = MultiOwner {
            bindings: snapshot(&self.bindings)?,
        };
        owner.by_instance(instance_ref).ok().map(|binding| binding.harness.clone())
    }

    fn call<'a>(
        &'a self,
        _identity: &'a herder::auth::identity::ConnectionIdentity,
        request: herder::mcp::catalog::Request,
    ) -> herder::mcp::transport::ApplicationFuture<'a> {
        use herder::mcp::catalog::Dispatched;
        Box::pin(async move {
            let owner = MultiOwner {
                bindings: snapshot(&self.bindings)?,
            };
            let (target, access) = fleet_route(&request)?;
            let binding = match target {
                FleetTarget::Instance(instance_ref) => owner.by_instance(instance_ref),
                FleetTarget::Session(reference) if herder::application::claude_web_parent::cloud_channel(reference).is_some() => {
                    match owner.cloud_owner(reference) {
                        Ok(binding) => Ok(binding),
                        Err(_) => return Some(CallToolResult::structured_error(json!({"effect":"none","code":"channel_owner_unavailable"}))),
                    }
                }
                FleetTarget::Session(reference) if matches!(&request, herder::mcp::catalog::Request::Session(
                    herder::mcp::catalog::Session::Status { include_limit: Some(true), .. })) => owner.cloud_owner(reference),
                FleetTarget::Session(session_ref) => owner.by_session(session_ref),
            }
            .ok()?;
            binding
                .server
                .panel_call(Dispatched { request, access })
                .await
        })
    }
}
impl MultiOwner {
    fn cloud_owner(&self, reference: &str) -> Result<&BoundOwner, ErrorData> {
        let mut owners = self.bindings.iter().filter(|b| herder::application::claude_web_parent::owns_cloud_host(&b.harness, "claude-web") &&
            super::super::owner_reads::authorize_reference(&b.identity, &b.policy, &b.instance, reference).is_ok());
        let first = owners.next().ok_or_else(unavailable)?;
        if owners.next().is_some() { return Err(unavailable()); }
        Ok(first.as_ref())
    }
}
pub(super) fn unavailable() -> ErrorData {
    ErrorData::invalid_params("unknown or ambiguous owner instance/session/task", None)
}
pub(super) fn denied(code: &str) -> CallToolResponse {
    CallToolResult::structured_error(json!({"code":code,"effect":"none"})).into()
}
pub(super) fn native_reference_unavailable(
    authorized: bool,
    reason: Option<&str>,
) -> CallToolResponse {
    if authorized {
        let mut value = json!({"code":"owner_adapter_unavailable","effect":"none"});
        if let Some(reason) = reason {
            value["reason"] = json!(reason);
        }
        CallToolResult::structured_error(value).into()
    } else {
        denied("session_unavailable")
    }
}
