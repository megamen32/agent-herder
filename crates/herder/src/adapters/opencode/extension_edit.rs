//! Edits one MCP server inside the text of an OpenCode config.
//!
//! People keep comments in this file, so the rest of the text stays as it is.
use crate::domain::extension_change::McpServer;
use jsonc_parser::{
    cst::{CstInputValue, CstObject, CstObjectProp, CstRootNode},
    ParseOptions,
};
use serde_json::{json, Value};

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Edit<'a> {
    Put { server: &'a Value, force: bool },
    Remove,
    Enabled(bool),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EditError {
    /// Not the JSON with comments that OpenCode reads: a rewrite would lose something.
    Unreadable,
    NameTaken,
    NotFound,
    PermissionRuleUnoverridable,
}

fn string_value(prop: &CstObjectProp) -> Option<String> {
    prop.value()?.to_serde_value()?.as_str().map(str::to_owned)
}

fn object_permission(root: &CstRootNode, name: &str) -> Result<Option<bool>, EditError> {
    let Some(permission) = root.object_value_or_create() else {
        return Err(EditError::Unreadable);
    };
    let Some(skill) = permission
        .object_value("permission")
        .and_then(|value| value.object_value("skill"))
    else {
        return Ok(None);
    };
    Ok(skill
        .get(name)
        .and_then(|value| string_value(&value))
        .or_else(|| skill.get("*").and_then(|value| string_value(&value)))
        .map(|value| value == "deny"))
}

fn array_permission(root: &CstRootNode, name: &str) -> Result<Option<bool>, EditError> {
    let Some(permissions) = root
        .object_value_or_create()
        .and_then(|root| root.array_value("permissions"))
    else {
        return Ok(None);
    };
    let mut decision = None;
    for entry in permissions.elements() {
        let Some(value) = entry.to_serde_value() else {
            continue;
        };
        if value["action"] == "skill"
            && (value["resource"] == name || value["resource"] == "*")
            && matches!(value["effect"].as_str(), Some("allow" | "deny"))
        {
            decision = value["effect"].as_str().map(|effect| effect == "deny");
        }
    }
    Ok(decision)
}

fn parse(text: &str) -> Result<CstRootNode, EditError> {
    let options = ParseOptions {
        allow_loose_object_property_names: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
        ..ParseOptions::default()
    };
    CstRootNode::parse(text, &options).map_err(|_| EditError::Unreadable)
}

/// Whether OpenCode's effective permission denies loading this skill.
pub fn skill_denied(text: &str, name: &str) -> Result<bool, EditError> {
    let root = parse(text)?;
    Ok(array_permission(&root, name)?
        .or(object_permission(&root, name)?)
        .unwrap_or(false))
}

/// Add or remove only the deny rule owned by this editor, preserving JSONC trivia.
pub fn edit_skill_permission(
    text: &str,
    name: &str,
    enabled: bool,
) -> Result<Option<String>, EditError> {
    let root = parse(text)?;
    let object = root.object_value_or_create().ok_or(EditError::Unreadable)?;
    if object.array_value("permissions").is_some() {
        let permissions = object
            .array_value("permissions")
            .ok_or(EditError::Unreadable)?;
        let mut exact_deny = None;
        let mut effective = None;
        for entry in permissions.elements() {
            let Some(value) = entry.to_serde_value() else {
                continue;
            };
            if value["action"] == "skill"
                && (value["resource"] == name || value["resource"] == "*")
                && matches!(value["effect"].as_str(), Some("allow" | "deny"))
            {
                effective = value["effect"].as_str().map(|effect| effect == "deny");
                if value["resource"] == name && value["effect"] == "deny" {
                    exact_deny = Some(entry);
                }
            }
        }
        if !enabled {
            if effective == Some(true) {
                return Ok(None);
            }
            permissions.append(input(
                &serde_json::json!({"action":"skill","resource":name,"effect":"deny"}),
            ));
        } else {
            if effective == Some(true) && exact_deny.is_none() {
                return Err(EditError::PermissionRuleUnoverridable);
            }
            if let Some(entry) = exact_deny {
                entry.remove();
            } else {
                return Ok(None);
            }
            if skill_denied(&root.to_string(), name)? {
                return Err(EditError::PermissionRuleUnoverridable);
            }
        }
        return Ok(Some(root.to_string()));
    }
    let permission = object.object_value_or_create("permission").ok_or(EditError::PermissionRuleUnoverridable)?;
    let skill = permission.object_value_or_create("skill").ok_or(EditError::PermissionRuleUnoverridable)?;
    let exact = skill.get(name).and_then(|value| string_value(&value));
    let wildcard = skill.get("*").and_then(|value| string_value(&value));
    if !enabled {
        if exact.as_deref() == Some("deny")
            || (exact.is_none() && wildcard.as_deref() == Some("deny"))
        {
            return Ok(None);
        }
        if let Some(rule) = skill.get(name) {
            rule.set_value(CstInputValue::String("deny".into()));
        } else {
            skill.append(name, CstInputValue::String("deny".into()));
        }
    } else {
        if exact.as_deref() != Some("deny") {
            return Ok(None);
        }
        if wildcard.as_deref() == Some("deny") {
            return Err(EditError::PermissionRuleUnoverridable);
        }
        skill.get(name).ok_or(EditError::Unreadable)?.remove();
        if skill.properties().is_empty() {
            permission
                .get("skill")
                .ok_or(EditError::Unreadable)?
                .remove();
        }
        if permission.properties().is_empty() {
            object
                .get("permission")
                .ok_or(EditError::Unreadable)?
                .remove();
        }
    }
    Ok(Some(root.to_string()))
}

/// Write a last, exact permission without removing any unrelated matching rules.
pub(super) fn override_skill_permission(text: &str, name: &str, allow: bool) -> Result<String, EditError> {
    let root = parse(text)?;
    let object = root.object_value_or_create().ok_or(EditError::Unreadable)?;
    let effect = if allow { "allow" } else { "deny" };
    if let Some(rules) = object.array_value("permissions") {
        rules.append(input(&serde_json::json!({"action":"skill","resource":name,"effect":effect})));
    } else {
        if object.get("permission").is_some() && object.object_value("permission").is_none() {
            return Err(EditError::PermissionRuleUnoverridable);
        }
        let permission = object.object_value_or_create("permission").ok_or(EditError::PermissionRuleUnoverridable)?;
        if let Some(skill) = permission.get("skill")
            && permission.object_value("skill").is_none()
        {
            let default = string_value(&skill).ok_or(EditError::PermissionRuleUnoverridable)?;
            skill.set_value(input(&serde_json::json!({"*":default})));
        }
        let skill = permission.object_value_or_create("skill").ok_or(EditError::PermissionRuleUnoverridable)?;
        if let Some(rule) = skill.get(name) { rule.remove(); }
        skill.append(name, CstInputValue::String(effect.into()));
    }
    Ok(root.to_string())
}

/// The server as OpenCode 2 writes it.
pub fn server_json(server: &McpServer) -> Value {
    let mut value = match &server.url {
        Some(url) => json!({"type":"remote","url":url}),
        None => json!({"type":"local","command":server.command}),
    };
    if !server.headers.is_empty() {
        value["headers"] = json!(server.headers);
    }
    if !server.environment.is_empty() {
        value["environment"] = json!(server.environment);
    }
    if let Some(cwd) = &server.cwd {
        value["cwd"] = json!(cwd);
    }
    value
}

fn input(value: &Value) -> CstInputValue {
    match value {
        Value::Null => CstInputValue::Null,
        Value::Bool(flag) => CstInputValue::Bool(*flag),
        Value::Number(number) => CstInputValue::Number(number.to_string()),
        Value::String(text) => CstInputValue::String(text.clone()),
        Value::Array(items) => CstInputValue::Array(items.iter().map(input).collect()),
        Value::Object(fields) => CstInputValue::Object(
            fields
                .iter()
                .map(|(key, value)| (key.clone(), input(value)))
                .collect(),
        ),
    }
}

struct Found {
    entry: CstObjectProp,
    /// OpenCode 1 kept servers directly under `mcp` and switched them with `enabled`.
    legacy: bool,
}

fn find(root: &CstObject, name: &str) -> Option<Found> {
    let mcp = root.object_value("mcp")?;
    if let Some(entry) = mcp
        .object_value("servers")
        .and_then(|servers| servers.get(name))
    {
        return Some(Found {
            entry,
            legacy: false,
        });
    }
    let entry = mcp.get(name)?;
    let server = entry.value()?.to_serde_value()?;
    matches!(server["type"].as_str(), Some("local" | "remote")).then_some(Found {
        entry,
        legacy: true,
    })
}

fn set(server: &CstObject, key: &str, value: Option<bool>) {
    match (server.get(key), value) {
        (Some(field), Some(value)) => field.set_value(value.into()),
        (Some(field), None) => field.remove(),
        (None, Some(value)) => drop(server.append(key, value.into())),
        (None, None) => {}
    }
}

/// How a server is switched off in `mcp.servers`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Switch {
    /// OpenCode 2: `disabled: true`.
    Disabled,
    /// ZCode: `enabled: false`; its schema is strict, an unknown `disabled` drops the server.
    Enabled,
}

/// `None`: the file already says so.
pub fn edit(text: &str, name: &str, edit: Edit) -> Result<Option<String>, EditError> {
    edit_switched(text, name, edit, Switch::Disabled)
}

/// The same edit for a harness that keeps servers in `mcp.servers` with another switch.
pub fn edit_switched(
    text: &str,
    name: &str,
    edit: Edit,
    switch: Switch,
) -> Result<Option<String>, EditError> {
    let root = parse(text)?;
    let object = root.object_value_or_create().ok_or(EditError::Unreadable)?;
    let found = find(&object, name);
    match (edit, found) {
        (Edit::Put { server, .. }, None) => {
            object
                .object_value_or_create("mcp")
                .and_then(|mcp| mcp.object_value_or_create("servers"))
                .ok_or(EditError::Unreadable)?
                .append(name, input(server));
        }
        (Edit::Put { server, force }, Some(found)) => {
            let current = found.entry.value().and_then(|value| value.to_serde_value());
            if current.as_ref() == Some(server) {
                return Ok(None);
            }
            if !force {
                return Err(EditError::NameTaken);
            }
            found.entry.set_value(input(server));
        }
        (Edit::Remove, None) => return Ok(None),
        // The name may stand both in the new and in the old place.
        (Edit::Remove, Some(found)) => {
            found.entry.remove();
            while let Some(other) = find(&object, name) {
                other.entry.remove();
            }
        }
        (Edit::Enabled(_), None) => return Err(EditError::NotFound),
        (Edit::Enabled(on), Some(found)) => {
            let server = found.entry.object_value().ok_or(EditError::Unreadable)?;
            let (key, off) = if found.legacy || switch == Switch::Enabled {
                ("enabled", false)
            } else {
                ("disabled", true)
            };
            set(&server, key, (!on).then_some(off));
        }
    }
    let edited = root.to_string();
    Ok((edited != text).then_some(edited))
}

#[cfg(test)]
#[path = "extension_edit_tests.rs"]
mod tests;
