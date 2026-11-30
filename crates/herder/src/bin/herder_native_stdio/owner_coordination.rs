//! Coordination actions for an already authenticated owner transport.

use herder::{
    application::coordination::{Error, Store, coordinator::Source, notes::Actor},
    auth::identity::{Caller, ConnectionIdentity},
};
use rmcp::model::CallToolResult;
use serde_json::{Value, json};
use std::path::PathBuf;

pub const TOOLS: &[&str] = &[
    "coordination_note",
    "coordination_note_create",
    "coordination_note_list",
    "coordination_note_get",
    "coordination_note_update",
    "coordination_note_delete",
    "coordination_ownership_read",
    "coordination_ownership_claim",
    "coordination_ownership_answer",
    "project_memory",
    "worker",
    "message_reaction",
    "human_messages",
    "project_digest",
    "project_integration",
];

pub fn is_read(name: &str, args: &Value) -> bool {
    match name {
        "coordination_note_get" | "coordination_note_list" | "human_messages" => true,
        "coordination_note" => matches!(args["action"].as_str(), Some("list" | "get")),
        "project_memory" => args["action"] == "read",
        "worker" => args["action"] == "list",
        "project_integration" => matches!(args["action"].as_str(), Some("status" | "inventory")),
        "message_reaction" => args.get("ack").is_none(),
        _ => false,
    }
}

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
