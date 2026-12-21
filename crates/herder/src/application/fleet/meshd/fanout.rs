//! Routing and fleet listing assembly, independent of the transport and adapters.
use crate::mcp::catalog::FLAT;
use serde_json::{json, Value};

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
            || tool == "discover_models"
            || (tool == "discover" && args["action"] == "models"))
    {
        args["instance_ref"] = json!(instance);
        if inventory && args["node_ref"].is_null() {
            args["node_ref"] = json!(node);
        }
    }
    args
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

#[derive(Clone, Default)]
pub struct Pages {
    data: Value,
    seen: std::collections::BTreeSet<String>,
}

pub enum Page {
    Next(Pages, String),
    Done(Result<Value, &'static str>),
}

impl Pages {
    /// The final page decides completeness. A failed continuation keeps prior rows.
    pub fn accept(mut self, reply: Result<Value, &'static str>) -> Page {
        let partial = |mut data: Value, code: &'static str| {
            if data.is_null() {
                return Page::Done(Err(code));
            }
            data["complete"] = json!(false);
            data["error"] = json!(code);
            Page::Done(Ok(data))
        };
        let mut page = match reply {
            Ok(Value::Object(page)) => page,
            Ok(_) => return partial(self.data, "fleet_invalid_response"),
            Err(code) => return partial(self.data, code),
        };
        let cursor = page.remove("next_cursor").unwrap_or_default();
        if let Value::Object(previous) = &mut self.data {
            if !previous
                .iter()
                .any(|(key, value)| value.is_array() && page.get(key).is_some_and(Value::is_array))
            {
                return partial(self.data, "fleet_invalid_response");
            }
            for (key, value) in page {
                match (previous.get_mut(&key), value) {
                    (Some(Value::Array(rows)), Value::Array(items)) => merge_rows(rows, &items),
                    (_, value) => {
                        previous.insert(key, value);
                    }
                }
            }
        } else {
            self.data = Value::Object(page);
        }
        match cursor {
            Value::Null => Page::Done(Ok(self.data)),
            Value::String(id) if !id.is_empty() && self.seen.insert(id.clone()) => {
                Page::Next(self, id)
            }
            _ => partial(self.data, "invalid_cursor"),
        }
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
