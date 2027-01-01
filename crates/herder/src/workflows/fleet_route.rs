//! Which calls of a workflow reach another owner of this process, and which owner answers them.

/// The owner one fleet call goes to.
#[derive(Debug, PartialEq, Eq)]
pub enum FleetTarget<'a> {
    Instance(&'a str),
    Session(&'a str),
}

/// Pure: the owner and the access of one workflow call. None for a call this port does not carry,
/// such as a list that names no instance: it would have no single owner to answer it.
pub fn fleet_route(
    request: &crate::mcp::catalog::Request,
) -> Option<(FleetTarget<'_>, crate::mcp::catalog::Access)> {
    use crate::mcp::catalog::{Access, Create, Deliver, Request, Session, Sessions, Stop};
    match request {
        Request::Create(Create::Named { instance_ref, .. } | Create::Create { instance_ref, .. }) => {
            Some((FleetTarget::Instance(instance_ref), Access::Mutate))
        }
        Request::Sessions(Sessions::List {
            instance_ref: Some(instance_ref),
            ..
        }) => Some((FleetTarget::Instance(instance_ref), Access::Read)),
        Request::Deliver(Deliver::Session { session_ref, .. })
        | Request::Stop(Stop::Stop { session_ref, .. })
        | Request::Session(Session::Archive { session_ref, .. }) => {
            Some((FleetTarget::Session(session_ref), Access::Mutate))
        }
        Request::Deliver(Deliver::Receipt { session_ref, .. })
        | Request::Session(
            Session::Status { session_ref, .. }
            | Session::Messages { session_ref, .. }
            | Session::Search { session_ref, .. }
            | Session::LastAssistant { session_ref },
        ) => Some((FleetTarget::Session(session_ref), Access::Read)),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::mcp::catalog::{Access, Request, Session, Sessions};

    fn list(instance_ref: Option<&str>) -> Request {
        Request::Sessions(Sessions::List {
            project_ref: None,
            node_ref: None,
            instance_ref: instance_ref.map(str::to_owned),
            cursor: None,
            scope: None,
            archived: None,
            parent: None,
            panel_snapshot: false, main_session_recent: false, cost_days: None,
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
        let status = Request::Session(Session::Status { session_ref: "session:a".into(), include_limit: Some(true) });
        assert_eq!(fleet_route(&status).map(|(target, _)| target), Some(FleetTarget::Session("session:a")));
    }

    #[test]
    fn fleet_route_carries_the_new_chat_of_the_autopilot() {
        // Live 25.12.2026 17:43: every request for a new chat came back as no answer, and the task stopped.
        let create = Request::Create(crate::mcp::catalog::Create::Create {
            parent: None,
            on_complete: None, sender: None, settings: None, instance_ref: "chatgpt-local".into(), project_ref: None, model: None,
            reasoning_effort: None, service_tier: None, prompt: "p".into(), attachments: None, request_key: "k".into(),
        });
        assert_eq!(
            fleet_route(&create).map(|(target, access)| (target, access == Access::Mutate)),
            Some((FleetTarget::Instance("chatgpt-local"), true))
        );
    }

    #[test]
    fn fleet_route_carries_the_archiving_of_a_finished_worker() {
        let archive = Request::Session(Session::Archive { session_ref: "session:a".into(), request_key: "k".into() });
        assert_eq!(
            fleet_route(&archive).map(|(target, access)| (target, access == Access::Mutate)),
            Some((FleetTarget::Session("session:a"), true))
        );
    }
}
