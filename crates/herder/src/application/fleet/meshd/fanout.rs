//! Routing and fleet listing assembly, independent of the transport and adapters.
use crate::mcp::catalog::FLAT;
use serde_json::{json, Value};

/// The `discover_projects` answer when no project can be observed: one
/// sentence of cause and the call that helps instead. Every path that cannot
/// read projects answers with this shape, never with a bare refusal alone.
pub const PROJECTS_HELP: &str =
    "discover_instances shows whether the instance is connected; sessions list still answers from registered sessions.";

pub fn projects_unavailable(reason: &str) -> Value {
    json!({"projects": [], "complete": false, "scope": "authorized_registered_sessions",
        "reason": reason, "help": PROJECTS_HELP})
}

#[derive(Debug, PartialEq)]
pub enum Route<'a> {
    Primary,
    Instance(&'a str),
    Session(&'a str),
    All,
}

pub fn route<'a>(tool: &str, args: &'a Value) -> Route<'a> {
    if let Some(id) = args["instance_ref"].as_str() {
        return Route::Instance(id);
    }
    if let Some(id) = args["session_ref"].as_str() {
        return Route::Session(id);
    }
    let listing = FLAT.iter().any(|row| {
        row.read_only
            && (row.name.starts_with("discover_")
                || row.name.starts_with("search_")
                || row.name.ends_with("_list")
                || row.name == "session_inventory")
            && (row.name == tool || (row.tool == tool && row.action == args["action"].as_str()))
    });
    if listing {
        Route::All
    } else {
        Route::Primary
    }
}

/// An unavailable lookup cannot prove uniqueness.
pub fn unique(matches: impl IntoIterator<Item = Option<bool>>) -> Option<usize> {
    let mut found = None;
    for (index, matched) in matches.into_iter().enumerate() {
        if matched? && found.replace(index).is_some() {
            return None;
        }
    }
    found
}

pub fn owner_args(tool: &str, mut args: Value, instance: &str, node: &str) -> Value {
    let inventory =
        tool == "session_inventory" || (tool == "sessions" && args["action"] == "inventory");
    if args.is_object()
        && (inventory
            || matches!(tool, "discover_models" | "extension_list")
            || (tool == "discover" && matches!(args["action"].as_str(), Some("models" | "extensions"))))
    {
        args["instance_ref"] = json!(instance);
        if inventory && args["node_ref"].is_null() {
            args["node_ref"] = json!(node);
        }
    }
    args
}

/// Session rows say whose they are: merged rows of several instances of one
/// machine cannot be told apart, and a compact row carries no address.
pub fn named(mut reply: Value, instance: &str, node: &str) -> Value {
    for row in reply["sessions"].as_array_mut().into_iter().flatten() {
        if let Some(fields) = row.as_object_mut().filter(|fields| !fields.contains_key("address")) {
            fields.insert("instance_ref".into(), json!(instance));
            fields.insert("node_ref".into(), json!(node));
        }
    }
    reply
}

pub fn merge_rows(rows: &mut Vec<Value>, items: &[Value]) {
    for item in items {
        if !rows.contains(item) {
            rows.push(item.clone());
        }
    }
}

pub fn source_complete(data: &Value, adapter_available: bool, hits: bool) -> bool {
    adapter_available
        && if hits {
            data.get("coverage") == Some(&json!("complete"))
        } else {
            data.get("complete") == Some(&Value::Bool(true))
        }
}

use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
use std::collections::BTreeMap;

/// Native page to request and row offset within that page, never the rows themselves.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Position(Option<String>, usize);

impl Position {
    pub fn request(&self, mut args: Value) -> Value {
        if let Some(fields) = args.as_object_mut() {
            fields.remove("cursor");
            if let Some(cursor) = &self.0 {
                fields.insert("cursor".into(), json!(cursor));
            }
        }
        args
    }
}
type Pending = BTreeMap<String, Position>;
type Reply<'a> = (&'a str, Position, Result<Value, &'static str>);

fn encode(tool: &str, pending: &Pending) -> Value {
    if pending.is_empty() {
        return Value::Null;
    }
    json!(URL_SAFE_NO_PAD.encode(json!([tool, pending]).to_string()))
}

pub fn plan<'a>(
    tool: &str,
    args: &Value,
    owners: impl IntoIterator<Item = &'a str>,
) -> Result<Vec<(usize, Position)>, &'static str> {
    let owners = owners.into_iter().enumerate();
    if args["cursor"].is_null() {
        return Ok(owners.map(|(i, _)| (i, Position::default())).collect());
    }
    let invalid = "invalid_cursor";
    let bytes = URL_SAFE_NO_PAD
        .decode(args["cursor"].as_str().ok_or(invalid)?)
        .map_err(|_| invalid)?;
    let (name, mut pending): (String, Pending) =
        serde_json::from_slice(&bytes).map_err(|_| invalid)?;
    if name != tool || pending.is_empty() || pending.values().any(|p| p.0.as_deref() == Some("")) {
        return Err(invalid);
    }
    let targets = owners
        .filter_map(|(i, id)| pending.remove(id).map(|p| (i, p)))
        .collect();
    if !pending.is_empty() {
        return Err(invalid);
    }
    Ok(targets)
}

/// Use one row index across parallel arrays.
/// Retry a smaller prefix if the actual JSON envelope including cursors does not fit.
pub fn bounded(tool: &str, mut replies: Vec<Reply<'_>>) -> Result<Value, &'static str> {
    let mut limit = usize::MAX;
    loop {
        let mut pending = Pending::new();
        let mut used = 0;
        let mut first_row = None;
        let mut parts = Vec::new();
        for (id, position, reply) in &replies {
            let Ok(Value::Object(fields)) = reply else {
                parts.push((*id, reply.clone()));
                continue;
            };
            let mut page = serde_json::Map::new();
            let mut count = 0;
            for (key, value) in fields {
                if key == "sources" || key == "next_cursor" {
                    continue;
                }
                let value = if let Value::Array(rows) = value {
                    count = count.max(rows.len());
                    Value::Array(
                        rows.iter()
                            .skip(position.1)
                            .take(limit - used)
                            .cloned()
                            .collect(),
                    )
                } else {
                    value.clone()
                };
                page.insert(key.clone(), value);
            }
            if position.1 > 0 && position.1 >= count {
                return Err("invalid_cursor");
            }
            let take = (count - position.1).min(limit - used);
            if take > 0 && used == 0 {
                first_row = Some(parts.len());
            }
            used += take;
            let end = position.1 + take;
            if end < count {
                pending.insert(id.to_string(), Position(position.0.clone(), end));
            } else if let Some(cursor) = fields.get("next_cursor").filter(|c| !c.is_null()) {
                let native = cursor
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("invalid_cursor")?;
                pending.insert(id.to_string(), Position(Some(native.into()), 0));
            }
            if pending.contains_key(*id) {
                page.insert("complete".into(), json!(false));
            }
            parts.push((*id, Ok(Value::Object(page))));
        }
        let mut result = merge(parts);
        result["next_cursor"] = encode(tool, &pending);
        if super::wire::success_bytes(&result).len() <= super::wire::LIMIT {
            return Ok(result);
        }
        // Drop optional metadata before reducing rows; retain every source status.
        if let Some(sources) = result["sources"].as_array_mut() {
            for source in sources {
                if let Some(fields) = source.as_object_mut() {
                    let metadata = fields.remove("result");
                    // The callback collector binds its rows to this named
                    // owner's explicit scope. Preserve that tiny proof when
                    // optional metadata exceeds the wire limit, never invent
                    // a scope or a process-coverage assertion.
                    if tool == "session_list"
                        && let Some(data) = metadata
                        && data["scope"] == "authorized_callback_waits"
                    {
                        let mut proof = json!({"scope":"authorized_callback_waits"});
                        if data["process_waits_complete"].is_boolean() {
                            proof["process_waits_complete"] =
                                data["process_waits_complete"].clone();
                        }
                        fields.insert("result".into(), proof);
                    }
                }
            }
        }
        if super::wire::success_bytes(&result).len() <= super::wire::LIMIT {
            return Ok(result);
        }
        if used <= 1 {
            // A single indivisible row cannot be paginated. Keep other owners usable.
            let index = first_row.ok_or("fleet_reply_too_large")?;
            replies[index].2 = Err("owner_row_too_large");
            limit = usize::MAX;
            continue;
        }
        limit = used / 2;
    }
}

pub fn merge<'a>(
    replies: impl IntoIterator<Item = (&'a str, Result<Value, &'static str>)>,
) -> Value {
    let mut arrays = std::collections::BTreeMap::<String, Vec<Value>>::new();
    let mut sources = Vec::new();
    for (id, reply) in replies {
        let mut source = json!({"instance_ref":id,"ok":false,"complete":false});
        match reply {
            Err(code) => source["error"] = json!(code),
            Ok(Value::Object(mut metadata)) => {
                let mut available = metadata.get("error").is_none_or(Value::is_null);
                // Model observations carry an error on failure, no explicit completion flag.
                if metadata.get("models").is_some_and(Value::is_array) {
                    metadata.entry("complete").or_insert(json!(available));
                }
                let hits = metadata.get("hits").is_some_and(Value::is_array);
                metadata.retain(|name, value| {
                    if let Value::Array(items) = value
                        && name != "sources"
                    {
                        if name == "instances"
                            && items.iter().any(|row| row["availability"] == "unavailable")
                        {
                            available = false;
                        }
                        merge_rows(arrays.entry(name.clone()).or_default(), items);
                    }
                    !value.is_array()
                });
                let data = Value::Object(metadata);
                source["ok"] = json!(available);
                source["complete"] = json!(
                    source_complete(&data, available, hits)
                        && data["next_cursor"].is_null()
                        && data["complete"] != false
                );
                if !available {
                    source["error"] = data
                        .get("error")
                        .cloned()
                        .unwrap_or(json!("owner_adapter_unavailable"));
                }
                source["result"] = data;
            }
            Ok(_) => source["error"] = json!("fleet_invalid_response"),
        }
        sources.push(source);
    }
    let mut result = Value::Object(
        arrays
            .into_iter()
            .map(|(k, v)| (k, Value::Array(v)))
            .collect(),
    );
    result["scope"] = json!("configured_owner_instances");
    result["complete"] =
        json!(!sources.is_empty() && sources.iter().all(|s| s["complete"] == true));
    result["sources"] = Value::Array(sources);
    result
}

#[cfg(test)]
#[path = "fanout_tests.rs"]
mod tests;
