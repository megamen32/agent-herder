//! Coordination actions for an already authenticated owner transport.

use herder::{
    application::coordination::{Error, Store, coordinator::Source, notes::Actor},
    auth::identity::{Caller, ConnectionIdentity},
    mcp::{
        catalog::{
            COORDINATION_TOOLS as TOOLS, DeliveryPeer, Request, coordination_is_read as is_read,
        },
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::{path::PathBuf, sync::Arc};

pub struct OwnerCoordination {
    store: Store,
    local_host: String,
    project: Option<(PathBuf, Option<PathBuf>)>,
}

impl OwnerCoordination {
    pub fn new(database: PathBuf, local_host: String) -> Self {
        Self {
            store: Store::new(database),
            local_host,
            project: None,
        }
    }

    pub fn with_project(mut self, root: PathBuf, release_bridge: Option<PathBuf>) -> Self {
        self.project = Some((root, release_bridge));
        self
    }

    pub fn call(
        &self,
        identity: &ConnectionIdentity,
        verified_session: Option<&str>,
        name: &str,
        mut args: Value,
        authorize_source: impl Fn(&Source) -> bool,
    ) -> Option<CallToolResult> {
        if !TOOLS.contains(&name) {
            return None;
        }
        let Caller::Principal(principal) = identity.caller() else {
            return Some(CallToolResult::structured_error(
                json!({"code":"unauthorized","effect":"none"}),
            ));
        };
        let name = if name == "coordination_note" {
            let action = args.as_object_mut().and_then(|args| args.remove("action"));
            match action.as_ref().and_then(Value::as_str) {
                Some("create") => "coordination_note_create",
                Some("list") => "coordination_note_list",
                Some("get") => "coordination_note_get",
                Some("update") => "coordination_note_update",
                Some("delete") => "coordination_note_delete",
                _ => {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"invalid_arguments","effect":"none"}),
                    ));
                }
            }
        } else {
            name
        };
        if verified_session.is_none()
            && !is_read(name, &args)
            && (name.starts_with("coordination_") || name == "message_reaction")
        {
            return Some(CallToolResult::structured_error(
                json!({"code":"self_binding_required","effect":"none"}),
            ));
        }
        let actor = Actor {
            principal: &principal.id.0,
            session: verified_session,
            local_host: &self.local_host,
        };
        let advisory_read = is_read(name, &args);
        let result = match name {
            "project_memory" => self.store.memory(args),
            "worker" => self.store.worker(args),
            "message_reaction" => self
                .store
                .reaction(args, verified_session.unwrap_or(&principal.id.0)),
            "human_messages" => self.store.human_messages(args, authorize_source),
            "project_digest" => self.store.digest(args),
            "project_integration" => match self.project.as_ref() {
                Some((root, bridge)) => {
                    herder::application::coordination::coordinator::project_integration(
                        args,
                        root,
                        bridge.as_deref(),
                        None,
                    )
                }
                None => Err(Error("workspace_grant_required")),
            },
            _ => self.store.note_call(name, args, &actor),
        };
        Some(match result {
            Ok(value) => CallToolResult::structured(value),
            Err(Error("coordination_unavailable")) if advisory_read => {
                let mut value = json!({"partial":true,"code":"coordination_unavailable"});
                match name {
                    "coordination_note_list" => value["notes"] = json!([]),
                    "worker" => value["workers"] = json!([]),
                    "message_reaction" => value["reactions"] = json!([]),
                    _ => {}
                }
                CallToolResult::structured(value)
            }
            Err(Error(code)) => {
                CallToolResult::structured_error(json!({"code":code,"effect":"none"}))
            }
        })
    }
}

/// Mount on trusted owner profiles only. The database path comes from the
/// launch environment, never from an MCP request.
pub(super) fn mount(
    inner: Arc<dyn ApplicationPort>,
    host: &str,
    caller: Option<&DeliveryPeer>,
) -> Arc<dyn ApplicationPort> {
    let Some(path) = std::env::var_os("AGENT_HERDER_COORDINATION_DB")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
    else {
        return inner;
    };
    let mut coordinator = OwnerCoordination::new(path, host.into());
    if let Some(root) = std::env::var_os("AGENT_HERDER_COORDINATION_PROJECT_ROOT")
        .and_then(|root| PathBuf::from(root).canonicalize().ok())
    {
        coordinator = coordinator.with_project(
            root,
            std::env::var_os("AGENT_HERDER_COORDINATION_BRIDGE_CONFIG").map(PathBuf::from),
        );
    }
    Arc::new(Mounted {
        inner,
        coordinator,
        caller: caller.cloned(),
    })
}

struct Mounted {
    inner: Arc<dyn ApplicationPort>,
    coordinator: OwnerCoordination,
    caller: Option<DeliveryPeer>,
}

impl ApplicationPort for Mounted {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: Request,
    ) -> ApplicationFuture<'a> {
        if let Request::Coordination { name, arguments } = request {
            Box::pin(async move {
                self.coordinator.call(
                    identity,
                    self.caller
                        .as_ref()
                        .map(|peer| peer.native_session_id.as_str()),
                    name,
                    arguments,
                    |source| {
                        self.caller.as_ref().is_some_and(|peer| {
                            source.harness == peer.harness
                                && source.session_id == peer.native_session_id
                        })
                    },
                )
            })
        } else {
            self.inner.call(identity, request)
        }
    }
}
