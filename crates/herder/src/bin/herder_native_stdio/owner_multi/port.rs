use super::*;
use super::roster::{Roster, snapshot};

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

/// The owner one fleet call goes to.
#[derive(Debug, PartialEq, Eq)]
enum FleetTarget<'a> {
    Instance(&'a str),
    Session(&'a str),
}

/// Pure: the owner and the access of one workflow call. None for a call this port does not carry,
/// such as a list that names no instance: it would have no single owner to answer it.
fn fleet_route(
    request: &herder::mcp::catalog::Request,
) -> Option<(FleetTarget<'_>, herder::mcp::catalog::Access)> {
    use herder::mcp::catalog::{Access, Create, Deliver, Request, Session, Sessions, Stop};
    match request {
        Request::Create(Create::Named { instance_ref, .. }) => {
            Some((FleetTarget::Instance(instance_ref), Access::Mutate))
        }
        Request::Sessions(Sessions::List {
            instance_ref: Some(instance_ref),
            ..
        }) => Some((FleetTarget::Instance(instance_ref), Access::Read)),
        Request::Deliver(Deliver::Session { session_ref, .. })
        | Request::Stop(Stop::Stop { session_ref, .. }) => {
            Some((FleetTarget::Session(session_ref), Access::Mutate))
        }
        Request::Deliver(Deliver::Receipt { session_ref, .. })
        | Request::Session(
            Session::Status { session_ref }
            | Session::Messages { session_ref, .. }
            | Session::Search { session_ref, .. }
            | Session::LastAssistant { session_ref },
        ) => Some((FleetTarget::Session(session_ref), Access::Read)),
        _ => None,
    }
}

impl herder::mcp::transport::ApplicationPort for FleetPort {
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

#[cfg(test)]
mod tests {
    use super::*;
    use herder::mcp::catalog::{Access, Request, Session, Sessions};

    fn list(instance_ref: Option<&str>) -> Request {
        Request::Sessions(Sessions::List {
            project_ref: None,
            node_ref: None,
            instance_ref: instance_ref.map(str::to_owned),
            cursor: None,
            scope: None,
            archived: None,
            parent: None,
            panel_snapshot: false,
            limit: Some(50),
            status: None,
        })
    }

    #[test]
    fn fleet_route_carries_the_reads_of_the_session_autopilot() {
        // The autopilot lists one instance and reads its sessions through this port. A call that is not
        // carried comes back as no answer at all (seen live 23.12.2026 as `no_port`).
        assert_eq!(
            fleet_route(&list(Some("opencode-local"))).map(|(target, access)| (target, access == Access::Read)),
            Some((FleetTarget::Instance("opencode-local"), true))
        );
        assert!(fleet_route(&list(None)).is_none(), "a list without an instance has no single owner");
        let status = Request::Session(Session::Status { session_ref: "session:a".into() });
        assert_eq!(fleet_route(&status).map(|(target, _)| target), Some(FleetTarget::Session("session:a")));
    }
}
