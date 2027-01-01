use crate::mcp::catalog;

/// The ordered dispatch boundaries in OwnerApp::call. Each decision is pure:
/// the tool name and parsed arguments enter; the next route leaves.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum EarlyRoute {
    CodexQuestion,
    HumanRequest,
    WaitProcess,
    WaitAutomation,
    Workflow,
    Jobs,
    Archive,
    Continue,
}

/// First matching route in the original OwnerApp::call check order.
pub(super) fn early(tool: &str, args: &catalog::Request) -> EarlyRoute {
    use catalog::Request as R;
    match (tool, args) {
        ("human_request", R::HumanRequest(
            catalog::HumanRequest::CodexListForPanel { .. }
            | catalog::HumanRequest::CodexAnswerForPanel { .. },
        )) => EarlyRoute::CodexQuestion,
        ("human_request", R::HumanRequest(
            catalog::HumanRequest::Get { .. }
            | catalog::HumanRequest::ListForPanel { .. }
            | catalog::HumanRequest::DeliverKeptForPanel { .. }
            | catalog::HumanRequest::AnswerForPanel { .. },
        )) => EarlyRoute::HumanRequest,
        ("wait", R::Wait(catalog::Wait::Register {
            kind: catalog::WaitKind::Process { .. }, ..
        })) => EarlyRoute::WaitProcess,
        ("wait", R::Wait(catalog::Wait::Register { .. })) => EarlyRoute::WaitAutomation,
        ("workflow", R::Workflow(_)) | ("workflow_block", R::Block(_)) => EarlyRoute::Workflow,
        ("job_list", R::JobList(_))
        | ("job_get", R::JobGet(_))
        | ("job_cancel", R::JobCancel(_)) => EarlyRoute::Jobs,
        ("session", R::Session(
            catalog::Session::Archive { .. } | catalog::Session::Unarchive { .. }
        )) => EarlyRoute::Archive,
        _ => EarlyRoute::Continue,
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SpecializedStage {
    Models, Extensions, Export, NativeSearch, RegisteredList, Inventory,
    Discovery, Registration, Create, Deliver, Autopilot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum SpecializedRoute { Handle, Continue }

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum FinalRoute {
    Resource, ScopedMessages, ScopedConfigure, ScopedStop, Unhandled,
}

pub(super) fn specialized(
    stage: SpecializedStage,
    tool: &str,
    args: &catalog::Request,
) -> SpecializedRoute {
    use catalog::Request as R;
    let matches = match stage {
        SpecializedStage::Models => tool == "discover" && matches!(args, R::Discover(catalog::Discover::Models { .. })),
        SpecializedStage::Extensions => tool == "discover" && matches!(args, R::Discover(catalog::Discover::Extensions { .. } | catalog::Discover::SetExtension { .. })),
        SpecializedStage::Export => matches!(args, R::Export(catalog::Export::Export { .. })),
        SpecializedStage::NativeSearch => matches!(args, R::Search(_)),
        SpecializedStage::RegisteredList => matches!(args, R::Sessions(catalog::Sessions::List { .. })),
        SpecializedStage::Inventory => matches!(args, R::Sessions(catalog::Sessions::Inventory { .. })),
        SpecializedStage::Discovery => tool == "discover" && matches!(args, R::Discover(catalog::Discover::Nodes { .. } | catalog::Discover::Instances { .. })),
        SpecializedStage::Registration => matches!(args, R::Session(catalog::Session::Register { .. } | catalog::Session::Workspace { .. })),
        SpecializedStage::Create => matches!(args, R::Create(_)),
        SpecializedStage::Deliver => matches!(args, R::Deliver(_)),
        SpecializedStage::Autopilot => matches!(args, R::Automation(_)),
    };
    if matches { SpecializedRoute::Handle } else { SpecializedRoute::Continue }
}

pub(super) fn final_route(tool: &str, args: &catalog::Request) -> FinalRoute {
    use catalog::Request as R;
    match (tool, args) {
        ("resource", R::Resource(_)) => FinalRoute::Resource,
        ("session", R::Session(catalog::Session::Messages { .. })) => FinalRoute::ScopedMessages,
        ("configure", R::Configure(catalog::Configure::SetSession { .. })) => FinalRoute::ScopedConfigure,
        ("stop", R::Stop(catalog::Stop::Stop { .. })) => FinalRoute::ScopedStop,
        _ => FinalRoute::Unhandled,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wait(kind: catalog::WaitKind) -> catalog::Request {
        catalog::Request::Wait(catalog::Wait::Register {
            session_ref: "s".into(),
            request_key: "k".into(),
            kind,
            wake_message: "wake".into(),
        })
    }

    #[test]
    fn early_routes_are_exhaustively_table_driven() {
        use catalog::{HumanRequest as H, Request as R};
        let rows = [
            ("human_request", R::HumanRequest(H::CodexListForPanel {
                instance_ref:"i".into(),host_id:"h".into(),harness:"codex".into()
            }), EarlyRoute::CodexQuestion),
            ("human_request", R::HumanRequest(H::CodexAnswerForPanel {
                instance_ref:"i".into(),host_id:"h".into(),harness:"codex".into(),
                session_ref:"s".into(),native_session_id:"n".into(),id:"q".into(),
                answers:Default::default()
            }), EarlyRoute::CodexQuestion),
            ("human_request", R::HumanRequest(H::Get {
                session_ref:"s".into(),request_id:"r".into(),include_answer:None
            }), EarlyRoute::HumanRequest),
            ("human_request", R::HumanRequest(H::ListForPanel {
                instance_ref:"i".into(),host_id:"h".into(),harness:"codex".into()
            }), EarlyRoute::HumanRequest),
            ("wait", wait(catalog::WaitKind::Timer { delay_ms: 1 }), EarlyRoute::WaitAutomation),
            ("wait", wait(catalog::WaitKind::Process {
                execution: catalog::ProcessExecution::Start {
                    argv: vec!["true".into()], cwd:"/tmp".into(),
                    deadline_unix_ms:None, stop_grace_ms:None, scratch:None
                }
            }), EarlyRoute::WaitProcess),
            ("workflow", R::Workflow(catalog::Workflow::List {
                instance_ref: None, archived: None
            }), EarlyRoute::Workflow),
            ("workflow_block", R::Block(catalog::Block::List { instance_ref:None }), EarlyRoute::Workflow),
            ("job_list", R::JobList(catalog::JobList {
                instance_ref: None, limit: None, full: None
            }), EarlyRoute::Jobs),
            ("job_get", R::JobGet(catalog::JobGet {
                instance_ref:None,job_id:"j".into()
            }), EarlyRoute::Jobs),
            ("job_cancel", R::JobCancel(catalog::JobCancel {
                instance_ref:None,job_id:"j".into()
            }), EarlyRoute::Jobs),
            ("session", R::Session(catalog::Session::Archive {
                session_ref:"s".into(),request_key:"k".into()
            }), EarlyRoute::Archive),
            ("session", R::Session(catalog::Session::Unarchive {
                session_ref:"s".into(),request_key:"k".into()
            }), EarlyRoute::Archive),
            ("resource", R::Resource(catalog::Resource::Status { resource_ref:None }), EarlyRoute::Continue),
        ];
        for (tool, args, expected) in rows {
            assert_eq!(early(tool, &args), expected, "{tool}: {args:?}");
        }
    }

    #[test]
    fn specialized_routes_preserve_each_ordered_handler() {
        use catalog::Request as R;
        let models = R::Discover(catalog::Discover::Models {
            instance_ref:Some("i".into()), name:None, include_all:None, limit:None, cursor:None
        });
        let extensions = R::Discover(catalog::Discover::Extensions {
            instance_ref:"i".into(), kind:None, project:None
        });
        let nodes = R::Discover(catalog::Discover::Nodes {});
        let instances = R::Discover(catalog::Discover::Instances { node_ref:None });
        let registration = R::Session(catalog::Session::Register {
            instance_ref:"i".into(),native_session_id:"n".into(),workspace:None,
            request_key:"k".into(),cloud_completion:None
        });
        let search = R::Search(catalog::Search::Search {
            query:"q".into(), project_ref:None, cursor:None
        });
        let workspace = R::Session(catalog::Session::Workspace {
            session_ref:"s".into(),workspace:None,request_key:"k".into()
        });
        let rows = [
            (SpecializedStage::Models,"discover",&models,SpecializedRoute::Handle),
            (SpecializedStage::Extensions,"discover",&models,SpecializedRoute::Continue),
            (SpecializedStage::Extensions,"discover",&extensions,SpecializedRoute::Handle),
            (SpecializedStage::Extensions,"discover",&R::Discover(catalog::Discover::SetExtension {
                instance_ref:Some("i".into()),change:crate::domain::extension_change::ExtensionAction::Add,kind:crate::domain::extensions::ExtensionKind::Mcp,
                name:Some("x".into()),names:None,project:None,server:None,content:None,force:None
            }),SpecializedRoute::Handle),
            (SpecializedStage::Discovery,"discover",&extensions,SpecializedRoute::Continue),
            (SpecializedStage::Models,"discover",&nodes,SpecializedRoute::Continue),
            (SpecializedStage::Extensions,"discover",&nodes,SpecializedRoute::Continue),
            (SpecializedStage::Discovery,"discover",&nodes,SpecializedRoute::Handle),
            (SpecializedStage::Discovery,"discover",&instances,SpecializedRoute::Handle),
            (SpecializedStage::NativeSearch,"search",&search,SpecializedRoute::Handle),
            (SpecializedStage::Export,"search",&search,SpecializedRoute::Continue),
            (SpecializedStage::Export,"export",&R::Export(catalog::Export::Export {
                session_ref:"s".into(),format:catalog::ExportFormat::Native,
                options:Default::default()
            }),SpecializedRoute::Handle),
            (SpecializedStage::RegisteredList,"sessions",&R::Sessions(catalog::Sessions::List {
                project_ref:None,node_ref:None,instance_ref:None,cursor:None,scope:None,
                archived:None,parent:None,panel_snapshot: false, main_session_recent: false, cost_days:None,limit:None,status:None
            }),SpecializedRoute::Handle),
            (SpecializedStage::Inventory,"sessions",&R::Sessions(catalog::Sessions::Inventory {
                node_ref:"n".into(),instance_ref:"i".into(),cwd:None,cursor:None,
                limit:None,updated_since_ms:None,archived:None
            }),SpecializedRoute::Handle),
            (SpecializedStage::Registration,"session",&registration,SpecializedRoute::Handle),
            (SpecializedStage::Registration,"session",&workspace,SpecializedRoute::Handle),
            (SpecializedStage::Create,"create",&R::Create(catalog::Create::Named {
                instance_ref:"i".into(),name:"n".into(),title:None,recover_only:false,
                cwd:"/tmp".into(),model:None,reasoning_effort:None,service_tier:None
            }),SpecializedRoute::Handle),
            (SpecializedStage::Deliver,"deliver",&R::Deliver(catalog::Deliver::Receipt {
                session_ref:"s".into(),request_key:"k".into(),reconcile:false
            }),SpecializedRoute::Handle),
            (SpecializedStage::Autopilot,"automation",&R::Automation(catalog::Automation::List {
                session_ref:None,cursor:None
            }),SpecializedRoute::Handle),
            (SpecializedStage::Create,"session",&workspace,SpecializedRoute::Continue),
            (SpecializedStage::Deliver,"session",&workspace,SpecializedRoute::Continue),
        ];
        for (stage,tool,args,expected) in rows {
            assert_eq!(specialized(stage,tool,args),expected,"{stage:?}: {args:?}");
        }
    }

    #[test]
    fn final_routes_are_exhaustively_table_driven() {
        use catalog::Request as R;
        let rows = [
            ("session", R::Session(catalog::Session::Messages {
                session_ref:"s".into(),cursor:None,last:None
            }), FinalRoute::ScopedMessages),
            ("configure", R::Configure(catalog::Configure::SetSession {
                session_ref:"s".into(),settings:Default::default()
            }), FinalRoute::ScopedConfigure),
            ("stop", R::Stop(catalog::Stop::Stop {
                session_ref:"s".into(),request_key:"k".into(),expected_delivery_key:None
            }), FinalRoute::ScopedStop),
            ("resource", R::Resource(catalog::Resource::Status { resource_ref:None }), FinalRoute::Resource),
            ("discover", R::Discover(catalog::Discover::Nodes {}), FinalRoute::Unhandled),
        ];
        for (tool, args, expected) in rows {
            assert_eq!(final_route(tool, &args), expected, "{tool}: {args:?}");
        }
    }
}
