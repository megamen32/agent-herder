//! Browser projections of registered sessions returned by protected owner profiles.
pub mod owner_http;
pub mod relay;

pub const LEGACY_TOOL_REQUIRED: &str = "legacy_tool_required";

fn is_unknown_tool_rpc_error(value: &serde_json::Value) -> bool {
    if value.get("result").is_some() {
        return false;
    }
    let error = &value["error"];
    match error["code"].as_i64() {
        Some(-32601) => true,
        // Both Herder transports emit these exact errors before application dispatch.
        Some(-32602) => matches!(
            error["message"].as_str(),
            Some("unknown tool" | "unknown tool or invalid arguments")
        ),
        _ => false,
    }
}

fn is_unknown_tool_result(result: &serde_json::Value) -> bool {
    result["isError"] == true
        && result["structuredContent"]["effect"] == "none"
        && matches!(
            result["structuredContent"]["code"].as_str(),
            Some("unknown_tool" | "invalid_tool" | "invalid_tool_name")
        )
}

#[cfg(test)]
mod unknown_tool_tests {
    use super::{is_unknown_tool_result, is_unknown_tool_rpc_error};
    use serde_json::json;

    #[test]
    fn only_pre_dispatch_rejections_request_a_legacy_retry() {
        assert!(is_unknown_tool_rpc_error(
            &json!({"error":{"code":-32602,"message":"unknown tool"}})
        ));
        assert!(!is_unknown_tool_rpc_error(
            &json!({"error":{"code":-32602,"message":"handler reported an unknown tool"}})
        ));
        let result = |effect| json!({"isError":true,"structuredContent":{"code":"unknown_tool","effect":effect}});
        assert!(is_unknown_tool_result(&result("none")));
        assert!(!is_unknown_tool_result(&result("unknown")));
    }
}
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

pub fn browser_scope(profile: &str, principal: &str) -> String {
    Sha256::digest(json!([profile, principal]).to_string())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub fn unavailable_page(host: &str, reason: &str) -> Value {
    json!({"hostId":host,"sessions":[],"nextCursor":null,"observedAt":null,
        "warming":false,"partial":true,"total":0,"reason":reason})
}

pub fn session_page(
    host: &str,
    sessions: &BTreeMap<(String, String), Value>,
    cursor: Option<&str>,
    limit: usize,
    observed: &str,
    mut partial: bool,
) -> Result<Value, &'static str> {
    if !(1..=100).contains(&limit) {
        return Err("inventory_page_limit");
    }
    let after = match cursor {
        Some(input) => {
            if input.len() > 2048 {
                return Err("inventory_cursor_invalid");
            }
            let bytes = URL_SAFE_NO_PAD
                .decode(input)
                .map_err(|_| "inventory_cursor_invalid")?;
            let (scope, last, previous): (String, String, Option<String>) =
                serde_json::from_slice(&bytes).map_err(|_| "inventory_cursor_invalid")?;
            if scope != host {
                return Err("inventory_cursor_invalid");
            }
            let (harness, native) = last.split_once(':').ok_or("inventory_cursor_invalid")?;
            partial |= previous.as_deref() != Some(observed);
            Some((harness.to_owned(), native.to_owned()))
        }
        None => None,
    };
    let mut remaining = sessions
        .iter()
        .filter(|(key, _)| after.as_ref().is_none_or(|a| *key > a));
    let page: Vec<_> = remaining.by_ref().take(limit).collect();
    let next = if remaining.next().is_some() {
        page.last().map(|((h, id), _)| {
            URL_SAFE_NO_PAD.encode(json!([host, format!("{h}:{id}"), observed]).to_string())
        })
    } else {
        None
    };
    Ok(
        json!({"hostId":host,"sessions":page.iter().map(|(_,v)|v).collect::<Vec<_>>(),
        "total":sessions.len(),"nextCursor":next,"partial":partial,"warming":false,"observedAt":observed}),
    )
}

pub fn project_session(
    host: &str,
    instance: &str,
    harness: &str,
    row: &Value,
) -> Option<(String, Value)> {
    // Compact rows come from sessions.list bound to one verified owner instance.
    let id = if let Some(address) = row.get("address") {
        if address.pointer("/instance/node")?.as_str()? != host
            || address.pointer("/instance/instance_id")?.as_str()? != instance
        {
            return None;
        }
        address["native_session_id"].as_str()?
    } else {
        row["session_ref"].as_str()?;
        row["id"].as_str()?
    };
    if id.is_empty() {
        return None;
    }
    let native = &row["native"];
    let activity = match row["lastActivity"].as_i64() {
        Some(ms) => chrono::DateTime::from_timestamp_millis(ms).map(|v| v.to_rfc3339()),
        None => row["lastActivity"].as_str().map(str::to_owned),
    };
    let mut session = json!({"address":{"hostId":host,"harness":harness,"nativeSessionId":id},
        "project":{"launchCwd":native["cwd"],"currentCwd":row["workspace"]["path"],
            "source":if row["workspace"]["path"].is_string(){"session_declaration"}else{"unverified"}},
        "status":row["status"].as_str().unwrap_or("unknown"),"title":row["title"].as_str().unwrap_or(id),
        "lastActivity":activity.unwrap_or_default()});
    if let Some(node) = row["workspace"]["node_ref"].as_str() {
        session["project"]["hostId"] = json!(node);
    }
    if let Some(model) = row["model"].as_str() {
        session["model"] = json!(model);
    }
    Some((id.to_owned(), session))
}

pub fn observed_at(ms: u64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .unwrap_or_default()
        .to_rfc3339()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nested_workspaces_and_host_scoped_paging() {
        let mut rows = BTreeMap::new();
        for (id, cwd) in [("first", "/repo/A"), ("second", "/repo/A/B")] {
            let native = json!({"address":{"instance":{"instance_id":"opencode-a","node":"peer-a"},"native_session_id":id},
                "workspace":{"node_ref":"peer-a","path":cwd},"native":{"cwd":"/launch"}});
            let (_, row) = project_session("peer-a", "opencode-a", "opencode", &native).unwrap();
            assert_eq!(row["project"]["currentCwd"], cwd);
            assert_eq!(row["project"]["launchCwd"], "/launch");
            assert!(row.get("parentAddress").is_none());
            assert!(project_session("peer-b", "opencode-a", "opencode", &native).is_none());
            rows.insert(("opencode".to_owned(), id.to_owned()), row);
        }
        let first = session_page("peer-a", &rows, None, 1, "t1", false).unwrap();
        let cursor = first["nextCursor"].as_str();
        assert!(cursor.is_some());
        let next = session_page("peer-a", &rows, cursor, 1, "t2", false).unwrap();
        assert_eq!(next["partial"], true);
        assert_eq!(next["sessions"][0]["address"]["nativeSessionId"], "second");
        assert!(next["nextCursor"].is_null());
        assert_eq!(
            session_page("peer-b", &rows, cursor, 1, "t1", false).unwrap_err(),
            "inventory_cursor_invalid"
        );
    }
}
