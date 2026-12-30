//! Edits one MCP server inside the text of a Codex `config.toml`.
//!
//! People keep comments and settings herder does not know in this file, so only the
//! one server changes; every other byte stays where it was.
use super::{env_reference, shape, Server};
use crate::{
    adapters::opencode::extension_edit::{Edit, EditError},
    domain::extension_change::McpServer,
};
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use toml_edit::{ArrayOfTables, DocumentMut, InlineTable, Item, Table, TableLike};

const SERVERS: &str = "mcp_servers";
const SKILL_DENY_MARKER: &str = " # agent-herder skill switch";
const SKILL_FLAG_WAS_UNSET: &str = " # agent-herder skill switch: enabled was unset";
const SKILL_FLAG_WAS_TRUE: &str = " # agent-herder skill switch: enabled was true";

/// The server as Codex reads it, in the order it is written. A `{env:NAME}` reference
/// becomes Codex's own way to take the value from the environment, so no token lands in the file.
fn pairs(server: &McpServer) -> Result<Vec<(&'static str, Value)>, &'static str> {
    let mut pairs = Vec::new();
    match &server.url {
        Some(url) => {
            pairs.push(("url", json!(url)));
            let (mut plain, mut from_env) = (Map::new(), Map::new());
            for (header, value) in &server.headers {
                let bearer = value.strip_prefix("Bearer ").and_then(env_reference);
                match (
                    header.eq_ignore_ascii_case("authorization"),
                    bearer,
                    env_reference(value),
                ) {
                    (true, Some(name), _) => pairs.push(("bearer_token_env_var", json!(name))),
                    (_, _, Some(name)) => drop(from_env.insert(header.clone(), json!(name))),
                    _ => drop(plain.insert(header.clone(), json!(value))),
                }
            }
            if !plain.is_empty() {
                pairs.push(("http_headers", Value::Object(plain)));
            }
            if !from_env.is_empty() {
                pairs.push(("env_http_headers", Value::Object(from_env)));
            }
        }
        None => {
            let (program, args) = server
                .command
                .split_first()
                .ok_or("server_needs_url_or_command")?;
            pairs.push(("command", json!(program)));
            if !args.is_empty() {
                pairs.push(("args", json!(args)));
            }
            if let Some(cwd) = &server.cwd {
                pairs.push(("cwd", json!(cwd)));
            }
            let (mut plain, mut passed) = (Map::new(), Vec::new());
            for (key, value) in &server.environment {
                match env_reference(value) {
                    Some(name) if name == key.as_str() => passed.push(json!(name)),
                    // Codex passes a variable through only under its own name.
                    Some(_) => return Err("codex_env_reference_must_keep_its_name"),
                    None => drop(plain.insert(key.clone(), json!(value))),
                }
            }
            if !plain.is_empty() {
                pairs.push(("env", Value::Object(plain)));
            }
            if !passed.is_empty() {
                pairs.push(("env_vars", Value::Array(passed)));
            }
        }
    }
    Ok(pairs)
}

/// What the file will hold for this server, for comparison with what it holds now.
pub fn server_json(server: &McpServer) -> Value {
    Value::Object(
        pairs(server)
            .unwrap_or_default()
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v))
            .collect(),
    )
}

/// Refuses a server that Codex cannot express without a secret in the file.
pub fn check(server: &McpServer) -> Result<(), &'static str> {
    pairs(server).map(drop)
}

fn toml_value(value: &Value) -> toml_edit::Value {
    match value {
        Value::Bool(flag) => (*flag).into(),
        Value::Number(number) => match number.as_i64() {
            Some(whole) => whole.into(),
            None => number.as_f64().unwrap_or_default().into(),
        },
        Value::Array(items) => toml_edit::Value::Array(items.iter().map(toml_value).collect()),
        Value::Object(fields) => toml_edit::Value::InlineTable(
            fields
                .iter()
                .map(|(key, value)| (key.as_str(), toml_value(value)))
                .collect::<InlineTable>(),
        ),
        Value::String(text) => text.as_str().into(),
        Value::Null => "".into(),
    }
}

fn json_value(value: &toml_edit::Value) -> Value {
    match value {
        toml_edit::Value::String(text) => json!(text.value()),
        toml_edit::Value::Integer(number) => json!(number.value()),
        toml_edit::Value::Float(number) => json!(number.value()),
        toml_edit::Value::Boolean(flag) => json!(flag.value()),
        toml_edit::Value::Datetime(time) => json!(time.value().to_string()),
        toml_edit::Value::Array(items) => Value::Array(items.iter().map(json_value).collect()),
        toml_edit::Value::InlineTable(table) => Value::Object(
            table
                .iter()
                .map(|(key, value)| (key.to_owned(), json_value(value)))
                .collect(),
        ),
    }
}

fn json_item(item: &Item) -> Value {
    match item {
        Item::None => Value::Null,
        Item::Value(value) => json_value(value),
        Item::Table(table) => Value::Object(
            table
                .iter()
                .map(|(key, item)| (key.to_owned(), json_item(item)))
                .collect(),
        ),
        Item::ArrayOfTables(tables) => Value::Array(
            tables
                .iter()
                .map(|table| json_item(&Item::Table(table.clone())))
                .collect(),
        ),
    }
}

fn parse(text: &str) -> Result<DocumentMut, EditError> {
    text.parse::<DocumentMut>()
        .map_err(|_| EditError::Unreadable)
}

/// The servers a file declares, reduced to what may be shown to anyone.
pub fn servers(text: &str) -> Result<Vec<Server>, EditError> {
    let document = parse(text)?;
    let Some(table) = document.get(SERVERS) else {
        return Ok(Vec::new());
    };
    let table = table.as_table_like().ok_or(EditError::Unreadable)?;
    Ok(table
        .iter()
        .map(|(name, item)| {
            let server = json_item(item);
            let mut row = shape(name, server["url"].as_str(), server["command"].as_str());
            row.enabled = server["enabled"].as_bool() != Some(false);
            row
        })
        .collect())
}

fn skill_matches(table: &Table, name: &str) -> bool {
    table.get("name").and_then(Item::as_str) == Some(name)
}

/// Effective disabled state from Codex's own `[[skills.config]]` entries.
pub fn skill_disabled(text: &str, name: &str) -> Result<bool, EditError> {
    let document = parse(text)?;
    let Some(skills) = document.get("skills").and_then(Item::as_table_like) else {
        return Ok(false);
    };
    let Some(Item::ArrayOfTables(config)) = skills.get("config") else {
        return Ok(false);
    };
    Ok(named_skill_disabled(config, name))
}

fn named_skill_disabled(config: &ArrayOfTables, name: &str) -> bool {
    config
        .iter()
        .filter(|table| skill_matches(table, name))
        .last()
        .is_some_and(denies_skill)
}

fn denies_skill(table: &Table) -> bool {
    table.get("enabled").and_then(Item::as_bool) == Some(false)
}

/// Only trailing denies affect the selected names or paths. Leave any earlier
/// rules shadowed by an allow intact, including when undoing an appended deny.
fn trailing_skill_denies(config: &ArrayOfTables, names: &[String], paths: &[&str]) -> Vec<usize> {
    let mut allowed_names = BTreeSet::new();
    let mut allowed_paths = BTreeSet::new();
    let mut indices = Vec::new();
    for index in (0..config.len()).rev() {
        let Some(table) = config.get(index) else {
            continue;
        };
        let name = table.get("name").and_then(Item::as_str);
        let path = table.get("path").and_then(Item::as_str);
        if !denies_skill(table) {
            allowed_names.extend(name);
            allowed_paths.extend(path);
        } else if name.is_some_and(|name| {
            names.iter().any(|selected| selected.as_str() == name) && !allowed_names.contains(name)
        }) || path
            .is_some_and(|path| paths.contains(&path) && !allowed_paths.contains(path))
        {
            indices.push(index);
        }
    }
    indices
}

/// Restore a flag changed by the legacy editor, or lift a manual deny in place.
pub(super) fn lift_skill_deny(table: &mut Table) -> bool {
    let Some(value) = table.get_mut("enabled").and_then(Item::as_value_mut) else {
        return false;
    };
    if value.as_bool() != Some(false) {
        return false;
    }
    let mut decor = value.decor().clone();
    if let Some(suffix) = decor.suffix().and_then(toml_edit::RawString::as_str) {
        if suffix == SKILL_FLAG_WAS_UNSET {
            table.remove("enabled");
            return true;
        }
        if let Some(original) = suffix.strip_suffix(SKILL_FLAG_WAS_TRUE) {
            decor.set_suffix(original.to_owned());
        }
    }
    *value = true.into();
    *value.decor_mut() = decor;
    true
}

/// Switch several skills in the single Codex user config text.
pub fn edit_skill_states(
    text: &str,
    names: &[String],
    enabled: bool,
) -> Result<Option<String>, EditError> {
    edit_skill_config(text, names, &[], enabled)
}

/// Native skill paths let us clear legacy path-keyed denies without guessing from a basename.
pub(super) fn edit_skill_config(
    text: &str,
    names: &[String],
    paths: &[&str],
    enabled: bool,
) -> Result<Option<String>, EditError> {
    let mut document = parse(text)?;
    if enabled {
        let Some(skills) = document.get_mut("skills").and_then(Item::as_table_like_mut) else {
            return Ok(None);
        };
        let Some(Item::ArrayOfTables(config)) = skills.get_mut("config") else {
            return Ok(None);
        };
        let indices = trailing_skill_denies(config, names, paths);
        if indices.is_empty() {
            return Ok(None);
        }
        for index in indices {
            let Some(table) = config.get_mut(index) else {
                continue;
            };
            let observed_path = table
                .get("path")
                .and_then(Item::as_str)
                .is_some_and(|path| paths.contains(&path));
            if table.len() == 2
                && ((observed_path && table.get("name").is_none())
                    || (table.get("name").and_then(Item::as_str).is_some()
                        && table
                            .decor()
                            .suffix()
                            .and_then(toml_edit::RawString::as_str)
                            == Some(SKILL_DENY_MARKER)))
            {
                config.remove(index);
            } else {
                lift_skill_deny(table);
            }
        }
        if config.is_empty() {
            skills.remove("config");
            if document
                .get("skills")
                .and_then(Item::as_table)
                .is_some_and(|table| table.is_empty() && table.is_implicit())
            {
                document.remove("skills");
            }
        }
        return Ok(Some(document.to_string()));
    }

    let skills = match document.get_mut("skills") {
        Some(Item::Table(table)) => table,
        Some(_) => return Err(EditError::Unreadable),
        None => {
            let mut table = Table::new();
            table.set_implicit(true);
            document.insert("skills", Item::Table(table));
            document
                .get_mut("skills")
                .and_then(Item::as_table_mut)
                .ok_or(EditError::Unreadable)?
        }
    };
    let config = match skills.get_mut("config") {
        Some(Item::ArrayOfTables(config)) => config,
        Some(_) => return Err(EditError::Unreadable),
        None => {
            skills.insert("config", Item::ArrayOfTables(ArrayOfTables::new()));
            skills
                .get_mut("config")
                .and_then(Item::as_array_of_tables_mut)
                .ok_or(EditError::Unreadable)?
        }
    };
    let mut changed = false;
    for name in names {
        // Append a deny after the existing rule so enabling can restore the old bytes.
        if !named_skill_disabled(config, name) {
            let mut table = Table::new();
            table.decor_mut().set_suffix(SKILL_DENY_MARKER);
            table.insert("name", Item::Value(name.as_str().into()));
            table.insert("enabled", Item::Value(false.into()));
            config.push(table);
            changed = true;
        }
    }
    Ok(changed.then(|| document.to_string()))
}

fn servers_mut(
    document: &mut DocumentMut,
    create: bool,
) -> Result<Option<&mut dyn TableLike>, EditError> {
    if document.get(SERVERS).is_none() {
        if !create {
            return Ok(None);
        }
        let mut table = Table::new();
        table.set_implicit(true);
        document.insert(SERVERS, Item::Table(table));
    }
    let item = document.get_mut(SERVERS).ok_or(EditError::Unreadable)?;
    item.as_table_like_mut()
        .map(Some)
        .ok_or(EditError::Unreadable)
}

/// `None`: the file already says so.
pub fn edit(text: &str, name: &str, edit: Edit) -> Result<Option<String>, EditError> {
    let mut document = parse(text)?;
    let create = matches!(edit, Edit::Put { .. });
    let Some(servers) = servers_mut(&mut document, create)? else {
        return match edit {
            Edit::Enabled(_) => Err(EditError::NotFound),
            _ => Ok(None),
        };
    };
    let inline = servers.get(name).is_some_and(Item::is_inline_table);
    match (edit, servers.get(name).is_some()) {
        (Edit::Put { server, force }, found) => {
            if found {
                if servers.get(name).map(json_item).as_ref() == Some(server) {
                    return Ok(None);
                }
                if !force {
                    return Err(EditError::NameTaken);
                }
            }
            let fields = server.as_object().ok_or(EditError::Unreadable)?;
            let mut table = Table::new();
            for (key, value) in ordered(fields) {
                table.insert(key, Item::Value(toml_value(value)));
            }
            let item = if inline || servers_is_inline(&document) {
                Item::Value(toml_edit::Value::InlineTable(table.into_inline_table()))
            } else {
                Item::Table(table)
            };
            servers_mut(&mut document, true)?
                .ok_or(EditError::Unreadable)?
                .insert(name, item);
        }
        (Edit::Remove, false) => return Ok(None),
        (Edit::Remove, true) => drop(servers.remove(name)),
        (Edit::Enabled(_), false) => return Err(EditError::NotFound),
        (Edit::Enabled(on), true) => {
            let server = servers
                .get_mut(name)
                .and_then(Item::as_table_like_mut)
                .ok_or(EditError::Unreadable)?;
            match (on, server.get("enabled").and_then(Item::as_bool)) {
                (true, Some(false)) => drop(server.remove("enabled")),
                (false, Some(false)) | (true, None | Some(true)) => {}
                (false, _) => drop(server.insert("enabled", Item::Value(false.into()))),
            }
        }
    }
    let edited = document.to_string();
    Ok((edited != text).then_some(edited))
}

fn servers_is_inline(document: &DocumentMut) -> bool {
    document.get(SERVERS).is_some_and(Item::is_inline_table)
}

/// The fields in the order Codex's own documentation writes them.
fn ordered(fields: &Map<String, Value>) -> Vec<(&str, &Value)> {
    const ORDER: [&str; 9] = [
        "command",
        "args",
        "cwd",
        "env",
        "env_vars",
        "url",
        "bearer_token_env_var",
        "http_headers",
        "env_http_headers",
    ];
    let rank = |key: &str| {
        ORDER
            .iter()
            .position(|known| *known == key)
            .unwrap_or(ORDER.len())
    };
    let mut fields: Vec<_> = fields
        .iter()
        .map(|(key, value)| (key.as_str(), value))
        .collect();
    fields.sort_by_key(|(key, _)| rank(key));
    fields
}

#[cfg(test)]
#[path = "codex_toml_tests.rs"]
mod tests;
