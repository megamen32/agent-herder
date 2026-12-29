use super::*;
use crate::mcp::catalog::DeliveryPeer;

#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AttributionRecord {
    #[serde(default)]
    pub callback_disabled: bool,
    pub created_by_session: Option<DeliveryPeer>,
    pub parent_session: Option<DeliveryPeer>,
    pub first_delivered_by_session: Option<DeliveryPeer>,
    /// Fallback for a trusted, non-session caller such as an authenticated client.
    pub created_by_label: Option<String>,
}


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
            .filter(|turn| !turn.is_empty())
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
        .prepare("SELECT setting_key,value_json FROM settings WHERE scope=?1")
        .map_err(|_| OutboxError::StoreUnavailable)?;
    let rows = statement
        .query_map([SCOPE], |row| Ok((row.get::<_,String>(0)?,row.get::<_,String>(1)?)))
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
#[test]
fn attribution_descriptor_wire_record_stays_strict_and_compatible() {
    let record: AttributionRecord = serde_json::from_value(json!({
        "created_by_session":null,"parent_session":null,"first_delivered_by_session":null,"created_by_label":"fixture"
    })).unwrap();
    assert!(!record.callback_disabled);
    assert_eq!(record.created_by_label.as_deref(),Some("fixture"));
    assert!(serde_json::from_value::<AttributionRecord>(json!({"unexpected_field":true})).is_err());
}
