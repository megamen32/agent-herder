use super::*;

/// Lets a workflow `ask` route step create, prompt and read a child session
/// on any owner instance of this process. Each call runs through that
/// owner's own server, limits and receipts, as the operator panel does.
pub(super) struct FleetPort {
    bindings: std::sync::Weak<Vec<BoundOwner>>,
}

impl FleetPort {
    pub(super) fn attach(bindings: &Arc<Vec<BoundOwner>>) {
        if bindings.len() > 1 {
            herder::workflows::attach_fleet(Arc::new(Self {
                bindings: Arc::downgrade(bindings),
            }));
        }
    }
}

impl herder::mcp::transport::ApplicationPort for FleetPort {
    fn call<'a>(
        &'a self,
        _identity: &'a herder::auth::identity::ConnectionIdentity,
        request: herder::mcp::catalog::Request,
    ) -> herder::mcp::transport::ApplicationFuture<'a> {
        use herder::mcp::catalog::{Access, Create, Deliver, Dispatched, Request, Session};
        Box::pin(async move {
            let owner = MultiOwner {
                bindings: self.bindings.upgrade()?,
            };
            let (binding, access) = match &request {
                Request::Create(Create::Named { instance_ref, .. }) => {
                    (owner.by_instance(instance_ref).ok()?, Access::Mutate)
                }
                Request::Deliver(Deliver::Session { session_ref, .. })
                | Request::Stop(herder::mcp::catalog::Stop::Stop { session_ref, .. }) => {
                    (owner.by_session(session_ref).ok()?, Access::Mutate)
                }
                Request::Deliver(Deliver::Receipt { session_ref, .. }) => {
                    (owner.by_session(session_ref).ok()?, Access::Read)
                }
                Request::Session(
                    Session::Status { session_ref }
                    | Session::Messages { session_ref, .. }
                    | Session::Search { session_ref, .. }
                    | Session::LastAssistant { session_ref },
                ) => (owner.by_session(session_ref).ok()?, Access::Read),
                _ => return None,
            };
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
