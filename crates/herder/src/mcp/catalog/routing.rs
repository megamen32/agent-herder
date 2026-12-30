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
    flat(name).map_or(name, |row| row.tool)
}

pub fn routed_action(name: &str, input: &serde_json::Value) -> Option<String> {
    flat(name)
        .and_then(|row| row.action.map(str::to_owned))
        .or_else(|| {
            input
                .get("action")
                .and_then(|value| value.as_str())
                .map(str::to_owned)
        })
}

pub fn legacy_deprecation(name: &str, _input: &serde_json::Value) -> Option<serde_json::Value> {
    retired(name).map(|group| serde_json::json!({
        "use": group.replaced_by,
        "removed_after": group.remove_after,
    }))
}

/// A retired tool's answer, a success or an error, names what replaces it.
pub fn with_deprecation(content: &mut serde_json::Value, deprecated: &serde_json::Value) {
    let Some(fields) = content.as_object_mut() else { return };
    fields.insert("deprecated".into(), deprecated.clone());
    if fields.contains_key("code") {
        let hint = format!(
            "This tool is retired: use {}. It answers until {}.",
            deprecated["use"].as_str().unwrap_or("its replacement"),
            deprecated["removed_after"].as_str().unwrap_or("its removal")
        );
        fields.insert("hint".into(), serde_json::Value::String(hint));
    }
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
