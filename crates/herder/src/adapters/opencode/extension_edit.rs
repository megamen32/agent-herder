//! Edits one MCP server inside the text of an OpenCode config.
//!
//! People keep comments in this file, so the rest of the text stays as it is.
use crate::domain::extension_change::McpServer;
use jsonc_parser::{
    cst::{CstInputValue, CstObject, CstObjectProp, CstRootNode},
    ParseOptions,
};
use serde_json::{json, Value};

mod skill_spans;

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

/// Skill rules use an anchored wildcard, with \`*\` and \`?\`.
pub(super) fn skill_matches(pattern: &str, name: &str) -> bool {
    let (pattern, name) = (pattern.as_bytes(), name.as_bytes());
    let (mut p, mut n) = (0, 0);
    let mut star = None;
    while n < name.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p + 1, n));
                p += 1;
            }
            Some(ch) if *ch == b'?' || *ch == name[n] => {
                p += 1;
                n += 1;
            }
            _ => match star.as_mut() {
                Some((next, consumed)) => {
                    *consumed += 1;
                    p = *next;
                    n = *consumed;
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|ch| *ch == b'*')
}

pub(super) fn decision(effect: &str) -> Option<bool> {
    match effect {
        "allow" | "ask" => Some(false),
        "deny" => Some(true),
        _ => None,
    }
}

fn object_permission(root: &CstObject, name: &str) -> Option<bool> {
    let permission = root.get("permission")?;
    let Some(permission) = permission.object_value() else {
        return decision(&string_value(&permission)?);
    };
    let skill = permission.get("skill")?;
    let Some(skill) = skill.object_value() else {
        return decision(&string_value(&skill)?);
    };
    skill
        .properties()
        .into_iter()
        .filter_map(|rule| {
            let pattern = rule.name()?.decoded_value().ok()?;
            skill_matches(&pattern, name)
                .then(|| decision(&string_value(&rule)?))
                .flatten()
        })
        .last()
}

pub(super) fn array_rule(rule: &Value, name: &str) -> Option<bool> {
    if !matches!(rule["action"].as_str(), Some("skill" | "*")) {
        return None;
    }
    if !skill_matches(rule["resource"].as_str()?, name) {
        return None;
    }
    decision(rule["effect"].as_str()?)
}

fn array_permission(root: &CstObject, name: &str) -> Option<bool> {
    root.array_value("permissions")?
        .elements()
        .into_iter()
        .filter_map(|entry| array_rule(&entry.to_serde_value()?, name))
        .last()
}

fn parse_options() -> ParseOptions {
    ParseOptions {
        allow_loose_object_property_names: false,
        allow_missing_commas: false,
        allow_single_quoted_strings: false,
        allow_hexadecimal_numbers: false,
        allow_unary_plus_numbers: false,
        ..ParseOptions::default()
    }
}

fn parse(text: &str) -> Result<CstRootNode, EditError> {
    CstRootNode::parse(text, &parse_options()).map_err(|_| EditError::Unreadable)
}

/// Whether OpenCode's effective permission denies loading this skill.
pub fn skill_denied(text: &str, name: &str) -> Result<bool, EditError> {
    let root = parse(text)?;
    let object = root.object_value_or_create().ok_or(EditError::Unreadable)?;
    Ok(array_permission(&object, name)
        .or_else(|| object_permission(&object, name))
        .unwrap_or(false))
}

/// Add or remove only the deny rule owned by this editor, preserving JSONC trivia.
pub fn edit_skill_permission(
    text: &str,
    name: &str,
    enabled: bool,
) -> Result<Option<String>, EditError> {
    if skill_denied(text, name)? != enabled {
        return Ok(None);
    }
    let next = skill_spans::edit(text, name, enabled)?;
    if skill_denied(&next, name)? == enabled {
        return Err(EditError::PermissionRuleUnoverridable);
    }
    Ok(Some(next))
}

#[path = "skill_permission_entries.rs"]
mod skill_permission_entries;
pub(super) use skill_permission_entries::EDITOR as SKILL_EDITOR;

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
