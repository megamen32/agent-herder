use super::*;

pub(super) fn collect_refs(value: &serde_json::Value, refs: &mut std::collections::BTreeSet<String>) {
    match value {
        serde_json::Value::Object(object) => {
            if let Some(reference) = object.get("$ref").and_then(serde_json::Value::as_str) {
                refs.insert(reference.to_owned());
            }
            for value in object.values() {
                collect_refs(value, refs);
            }
        }
        serde_json::Value::Array(values) => {
            for value in values {
                collect_refs(value, refs);
            }
        }
        _ => {}
    }
}

pub(super) fn prune_definitions(schema: &mut serde_json::Value) {
    for key in ["$defs", "definitions"] {
        let Some(definitions) = schema.as_object_mut().and_then(|object| object.remove(key)) else {
            continue;
        };
        let Some(definitions) = definitions.as_object() else {
            schema
                .as_object_mut()
                .expect("schema object")
                .insert(key.into(), definitions);
            continue;
        };
        let mut refs = std::collections::BTreeSet::new();
        collect_refs(schema, &mut refs);
        let mut needed = std::collections::BTreeSet::new();
        let prefix = format!("{key}/");
        while let Some(reference) = refs.pop_first() {
            let Some(name) = reference
                .strip_prefix("#/")
                .and_then(|path| path.strip_prefix(&prefix))
            else {
                continue;
            };
            if !needed.insert(name.to_owned()) {
                continue;
            }
            if let Some(definition) = definitions.get(name) {
                collect_refs(definition, &mut refs);
            }
        }
        let kept = definitions
            .iter()
            .filter(|(name, _)| needed.contains(*name))
            .map(|(name, value)| (name.clone(), value.clone()))
            .collect::<serde_json::Map<_, _>>();
        schema
            .as_object_mut()
            .expect("schema object")
            .insert(key.into(), serde_json::Value::Object(kept));
    }
}

/// Reduce a tagged legacy schema to the exact action variant advertised by a flat tool.
pub fn variant_schema(schema: serde_json::Value, action: &str) -> serde_json::Value {
    let root_defs = schema.get("$defs").cloned();
    let root_definitions = schema.get("definitions").cloned();
    let Some(branch) = schema
        .get("oneOf")
        .and_then(serde_json::Value::as_array)
        .and_then(|branches| {
            branches.iter().find(|branch| {
                branch["properties"]["action"]["const"] == action
                    || branch["properties"]["action"]["enum"]
                        .as_array()
                        .is_some_and(|values| values.len() == 1 && values[0] == action)
            })
        })
        .cloned()
    else {
        return schema;
    };
    let mut branch = branch;
    if let Some(definitions) = root_defs {
        branch["$defs"] = definitions;
    }
    if let Some(definitions) = root_definitions {
        branch["definitions"] = definitions;
    }
    if let Some(properties) = branch["properties"].as_object_mut() {
        properties.remove("action");
    }
    if let Some(required) = branch["required"].as_array_mut() {
        required.retain(|value| value != "action");
    }
    prune_definitions(&mut branch);
    branch
}

pub(super) fn flat(name: &str) -> Option<Flat> {
    let name = match name {
        "resume_after" => "wait_register",
        "resume_after_status" => "automation_get",
        "resume_after_cancel" => "automation_delete",
        _ => name,
    };
    FLAT.iter().copied().find(|row| row.name == name)
}

/// `search_transcripts` limited to one session is that session's own index read.
pub(super) fn narrowed<'a>(name: &'a str, input: &serde_json::Value) -> &'a str {
    if name == "search_transcripts" && input["session_ref"].is_string() {
        "session_search"
    } else {
        name
    }
}

pub fn routed_tool(name: &str) -> &str {
    match name {
        "agent_herder_search" => return "search",
        "session_queue" | "session_queue_processing_get" | "session_queue_processing_resume" => {
            return "session";
        }
        _ => {}
    }
    flat(name).map_or(name, |row| row.tool)
}

pub fn routed_action(name: &str, input: &serde_json::Value) -> Option<String> {
    if name == "agent_herder_search" {
        return Some("indexed".into());
    }
    if matches!(
        name,
        "session_queue_processing_get" | "session_queue_processing_resume"
    ) {
        return Some(
            if name.ends_with("_get") {
                "queue_get"
            } else {
                "queue_resume"
            }
            .into(),
        );
    }
    if name == "session_queue" {
        return match input.get("action").and_then(serde_json::Value::as_str) {
            Some("get") => Some("queue_get".into()),
            Some("resume") => Some("queue_resume".into()),
            _ => None,
        };
    }
    flat(name)
        .and_then(|row| row.action.map(str::to_owned))
        .or_else(|| {
            input
                .get("action")
                .and_then(|value| value.as_str())
                .map(str::to_owned)
        })
}

pub(super) fn legacy_flat(name: &str, input: &serde_json::Value) -> Option<Flat> {
    if name.starts_with("resume_after") {
        return flat(name);
    }
    if name == "agent_herder_search" {
        return flat("search_transcripts");
    }
    if name == "session_queue" {
        return match input["action"].as_str() {
            Some("get") => flat("session_queue_get"),
            Some("resume") => flat("session_queue_resume"),
            _ => None,
        };
    }
    if matches!(
        name,
        "session_queue_processing_get" | "session_queue_processing_resume"
    ) {
        return flat(if name.ends_with("_get") {
            "session_queue_get"
        } else {
            "session_queue_resume"
        });
    }
    if name == "search"
        && (input["scope"] == "indexed" || input["mode"].is_string() || input["mode"].is_object())
    {
        return flat("search_transcripts");
    }
    if name == "export" && input.get("action").is_none() {
        return flat("session_export");
    }
    if name == "deliver" && input.get("action").is_none() {
        return flat("deliver_envelope");
    }
    if name == "coordination_note" {
        return input["action"]
            .as_str()
            .and_then(|action| flat(&format!("coordination_note_{action}")));
    }
    if name == "project_digest" {
        return input["action"]
            .as_str()
            .and_then(|action| flat(&format!("project_digest_{action}")));
    }
    if let Some(action) = input["action"].as_str() {
        if name == "worker" || name == "project_integration" {
            return flat(&format!("{name}_{action}"));
        }
        return FLAT
            .iter()
            .copied()
            .find(|row| row.tool == name && row.action == Some(action));
    }
    None
}

pub fn legacy_deprecation(name: &str, input: &serde_json::Value) -> Option<serde_json::Value> {
    if let Some(group) = retired(name) {
        return Some(serde_json::json!({
            "use": group.replaced_by,
            "removed_after": group.remove_after,
        }));
    }
    legacy_flat(name, input).map(|row| {
        let mut hint = serde_json::json!({
            "use": row.name,
            "removed_after": LEGACY_TOOL_NAMES_REMOVE_AFTER,
        });
        if name == "search" && input["action"] == "search" && input["mode"].is_string() {
            hint["argument_renames"] = serde_json::json!({"project_ref":"project"});
        }
        hint
    })
}

/// Translate a flat name for a peer that still exposes the multiplexed catalog.
pub fn flat_to_legacy(
    name: &str,
    mut args: serde_json::Value,
) -> Option<(&'static str, serde_json::Value)> {
    let row = flat(name)?;
    if let Some(action) = row.action {
        args.as_object_mut()?
            .insert("action".into(), serde_json::Value::String(action.into()));
    }
    Some((row.tool, args))
}

#[derive(Debug, Clone, PartialEq)]
pub struct ToolDefinition {
    pub name: &'static str,
    pub description: &'static str,
    pub read_only_hint: bool,
    pub input_schema: serde_json::Value,
}
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Access {
    Read,
    Mutate,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Dispatched {
    pub request: Request,
    pub access: Access,
}
#[derive(Debug)]
pub enum DispatchError {
    UnknownTool,
    InvalidInput(serde_json::Error),
    InvalidArguments(String),
    UnclassifiedAction,
}
