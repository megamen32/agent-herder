use super::*;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CallbackRoute {
    pub host: String,
    pub harness: String,
}

pub(super) static CALLBACK_ROUTES: std::sync::RwLock<Vec<CallbackRoute>> =
    std::sync::RwLock::new(Vec::new());
pub(super) static CALLBACK_PREFIX: std::sync::RwLock<Option<String>> = std::sync::RwLock::new(None);

/// The composition registers its bindings and the owner's message prefix
/// once, so create can say whether a named parent can be served.
pub fn configure_callback_delivery(routes: Vec<CallbackRoute>, message_prefix: Option<String>) {
    *CALLBACK_ROUTES.write().expect("callback routes lock") = routes;
    *CALLBACK_PREFIX.write().expect("callback prefix lock") = message_prefix;
}

/// Adds the routes of owners started later. The message prefix and the routes
/// already registered stay as they are; `configure_callback_delivery` would
/// replace both.
pub fn extend_callback_delivery(routes: Vec<CallbackRoute>) {
    let mut current = CALLBACK_ROUTES.write().expect("callback routes lock");
    *current = merge_routes(&current, routes);
}

/// Pure: the existing routes, then each new route that is not yet present.
fn merge_routes(current: &[CallbackRoute], added: Vec<CallbackRoute>) -> Vec<CallbackRoute> {
    let mut merged = current.to_vec();
    for route in added {
        if !merged.contains(&route) {
            merged.push(route);
        }
    }
    merged
}

#[cfg(test)]
mod merge_tests {
    use super::*;

    fn route(host: &str, harness: &str) -> CallbackRoute {
        CallbackRoute {
            host: host.into(),
            harness: harness.into(),
        }
    }

    #[test]
    fn merge_keeps_order_and_skips_duplicates() {
        let cases = [
            (vec![], vec![route("a", "x")], vec![route("a", "x")]),
            (
                vec![route("a", "x")],
                vec![route("a", "x"), route("b", "y")],
                vec![route("a", "x"), route("b", "y")],
            ),
            (
                vec![route("a", "x"), route("b", "y")],
                vec![],
                vec![route("a", "x"), route("b", "y")],
            ),
        ];
        for (current, added, want) in cases {
            assert_eq!(merge_routes(&current, added), want);
        }
    }
}

/// The owners' own check of a named parent, as delivery will run it, without
/// adapter calls. Installed by the composition; absent in plain library use.
pub type ParentProbe =
    std::sync::Arc<dyn Fn(&crate::mcp::catalog::DeliveryPeer) -> Result<(), String> + Send + Sync>;
static PARENT_PROBE: std::sync::RwLock<Option<ParentProbe>> = std::sync::RwLock::new(None);

pub fn configure_parent_probe(probe: ParentProbe) {
    *PARENT_PROBE.write().expect("parent probe lock") = Some(probe);
}

/// What create says once the store lock is released: an enrolled callback the
/// owners refuse to route is not promised. Run it outside the store gate: the
/// owners' check reads the store through the gate.
pub fn owner_checked(value: Value) -> Value {
    let probe = PARENT_PROBE.read().expect("parent probe lock").clone();
    let parent = serde_json::from_value::<crate::mcp::catalog::DeliveryPeer>(value["parent"].clone()).ok();
    let checked = match (&probe, parent) {
        (Some(probe), Some(parent)) if value["state"] == "enrolled" => Some(probe(&parent)),
        _ => None,
    };
    promised(value, checked)
}

/// Pure: an enrolled callback stays enrolled unless the owners' check refused
/// its parent; then it says why.
pub(super) fn promised(mut value: Value, checked: Option<Result<(), String>>) -> Value {
    if let Some(Err(reason)) = checked {
        value["state"] = json!("unsupported");
        value["reason"] = json!(reason);
        if let Some(object) = value.as_object_mut() {
            object.remove("transport");
        }
    }
    value
}

#[cfg(test)]
mod promise_tests {
    use super::*;

    #[test]
    fn create_promises_a_callback_only_when_the_owners_can_route_it() {
        let parent = json!({"hostId":"h","harness":"chatgpt","nativeSessionId":"chatgpt::draft%3Aabc"});
        let enrolled = || json!({"state":"enrolled","transport":"chatgpt","parent":parent,"key":"k"});
        let refused = "chatgpt-a: parent_profile_mismatch";
        let cases: Vec<(Value, Option<Result<(), String>>, &str, &str)> = vec![
            (enrolled(), None, "enrolled", ""),
            (enrolled(), Some(Ok(())), "enrolled", ""),
            (enrolled(), Some(Err(refused.into())), "unsupported", refused),
            (json!({"state":"unsupported","reason":"no_callback_route"}), None, "unsupported", "no_callback_route"),
        ];
        for (value, checked, state, reason) in cases {
            let value = promised(value, checked);
            assert_eq!(value["state"], state, "{value}");
            assert_eq!(value["reason"].as_str().unwrap_or(""), reason, "{value}");
            assert_eq!(value.get("transport").is_some(), state == "enrolled", "{value}");
        }
        assert_eq!(promised(enrolled(), Some(Err(refused.into())))["key"], "k");
    }
}

pub fn callback_message_prefix() -> String {
    CALLBACK_PREFIX
        .read()
        .expect("callback prefix lock")
        .clone()
        .unwrap_or_default()
}

pub fn harness_serves(binding_harness: &str, parent_harness: &str) -> bool {
    binding_harness == parent_harness
        || crate::adapters::ahap_dispatch::manifest::caps(binding_harness)
            .callback_alias
            .as_deref()
            == Some(parent_harness)
}

pub fn callback_route(
    parent: &crate::mcp::catalog::DeliveryPeer,
) -> Result<CallbackRoute, &'static str> {
    CALLBACK_ROUTES
        .read()
        .expect("callback routes lock")
        .iter()
        .find(|route| {
            route.host == parent.host_id && harness_serves(&route.harness, &parent.harness)
        })
        .cloned()
        .ok_or("no_callback_route")
}

/// What happens to a child's completion notification, read from the ledger.
pub fn callback_descriptor(
    connection: &rusqlite::Connection,
    child: &str,
    delivery_task: Option<&str>,
) -> Option<Value> {
    use crate::application::scoped_stop::attribution::AttributionRecord;
    use rusqlite::{OptionalExtension, params};
    let setting = |scope: String, key: &str| -> Option<String> {
        connection
            .query_row(
                "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
                params![scope, key],
                |row| row.get(0),
            )
            .optional()
            .ok()
            .flatten()
    };
    let enrolled: Option<String> = connection
        .query_row(
            "SELECT value_json FROM settings WHERE scope=?1 LIMIT 1",
            params![json!(["cloud-completion", child]).to_string()],
            |row| row.get(0),
        )
        .optional()
        .ok()
        .flatten();
    if enrolled.is_some() {
        return Some(json!({"state":"enrolled","transport":"claude_web"}));
    }
    let record: AttributionRecord =
        setting(json!(["attribution", child]).to_string(), "created_by")
            .and_then(|raw| serde_json::from_str(&raw).ok())?;
    if record.callback_disabled {
        return Some(json!({"state":"disabled"}));
    }
    // The explicit sender of create, or the caller session of a stdio owner.
    let Some(parent) = record.created_by_session.or(record.parent_session) else {
        return Some(json!({"state":"unsupported","reason":"no_parent"}));
    };
    let turn = delivery_task.and_then(|task| {
        connection
            .query_row(
                "SELECT json_extract(native_receipt,'$.native_id') FROM intents WHERE task_id=?1 AND state IN ('admitted','confirmed')",
                params![task],
                |row| row.get::<_, Option<String>>(0),
            )
            .optional()
            .ok()
            .flatten()
            .flatten()
            .and_then(|receipt| crate::adapters::ahap_opencode::completion_event_id(&receipt))
    });
    // The key names the stored notification in either state, so the caller
    // can read what happened to it.
    let mut value = match callback_route(&parent) {
        Ok(route) => {
            json!({"state":"enrolled","transport":route.harness,"parent":parent})
        }
        Err(reason) => json!({"state":"unsupported","reason":reason,"parent":parent}),
    };
    if let Some(turn) = turn {
        value["key"] = json!(outbox_key(child, &turn));
    }
    Some(value)
}

/// Unfinished rows whose back-off has elapsed, in storage order.
pub fn pending(connection: &rusqlite::Connection, now: u64) -> Result<Vec<OutboxItem>, OutboxError> {
    Ok(ready_records(connection,now)?.into_iter().map(|record| record.item).collect())
}

pub(super) fn ready_records(
    connection: &rusqlite::Connection,
    now: u64,
) -> Result<Vec<Record>, OutboxError> {
    let mut statement = connection
        .prepare(super::index::READY_ROWS)
        .map_err(|_| OutboxError::StoreUnavailable)?;
    let rows = statement
        .query_map([super::index::time_bound(now)], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?)))
        .map_err(|_| OutboxError::StoreUnavailable)?;
    let mut pending = Vec::new();
    for row in rows {
        let (key,raw)=row.map_err(|_|OutboxError::StoreUnavailable)?;
        // Retain corrupt evidence for the exact status tool. Never send it,
        // and never block unrelated valid pending rows behind it.
        let Ok(record)=decode_record(&key,&raw) else { continue; };
        if !record.finished && now >= record.ready_at {
            pending.push(record);
        }
    }
    Ok(pending)
}

#[cfg(test)]
mod receipt_tests {
    use super::*;

    #[test]
    fn create_callback_descriptor_names_the_native_outbox_event() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        connection.execute_batch(
            "CREATE TABLE settings(scope TEXT, setting_key TEXT, value_json TEXT);
             CREATE TABLE intents(task_id TEXT, state TEXT, native_receipt TEXT);",
        ).unwrap();
        let parent = json!({"created_by_session":{
            "hostId":"fixture-host","harness":"chatgpt","nativeSessionId":"chatgpt::parent"
        }});
        connection.execute("INSERT INTO settings VALUES (?1,'created_by',?2)",
            rusqlite::params![json!(["attribution","child"]).to_string(), parent.to_string()]).unwrap();
        connection.execute("INSERT INTO intents VALUES ('create-prompt-task:t','admitted',NULL)", []).unwrap();
        for (receipt, native) in [
            ("legacy-input", Some("legacy-input")),
            (r#"ahap-receipt:v1:{"kind":"message","native_id":"exact-input"}"#, Some("exact-input")),
            (r#"ahap-receipt:v1:{"kind":"turn","native_id":"exact-turn"}"#, Some("exact-turn")),
            ("ahap-receipt:v1:invalid", None),
        ] {
            connection.execute("UPDATE intents SET native_receipt=?1",
                [json!({"native_id":receipt}).to_string()]).unwrap();
            let descriptor = callback_descriptor(&connection, "child", Some("create-prompt-task:t")).unwrap();
            assert_eq!(descriptor["parent"]["nativeSessionId"], "chatgpt::parent");
            assert_eq!(descriptor.get("key").and_then(Value::as_str),
                native.map(|id| outbox_key("child", id)).as_deref(), "{descriptor}");
        }
    }
}
