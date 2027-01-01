//! Fleet protocol metadata, independent of both the product version and MCP's
//! transport revision. Discovery remains available across a major mismatch.
use crate::compatibility::{Compatibility, compare};
use serde_json::{Value, json};

pub const VERSION: &str = "1.1";
pub const LEGACY_VERSION: &str = "1.0";
pub const META: &str = "agent-herder/fleet";
pub const FIELD: &str = "herder";

pub const UPDATE_LOCAL: &str = "fleet_protocol_update_local";
pub const UPDATE_REMOTE: &str = "fleet_protocol_update_peer";

pub fn advertisement() -> Value {
    json!({"version":crate::VERSION,"protocolVersion":VERSION,
        "capabilities":["instance-discovery","long-calls","version-reporting"]})
}

pub fn mcp_metadata(protocol: &str) -> Value {
    json!({
        "io.modelcontextprotocol/protocolVersion":protocol,
        "io.modelcontextprotocol/clientInfo":{"name":"agent-herder-fleet","version":crate::VERSION},
        "io.modelcontextprotocol/clientCapabilities":{},
        (META):advertisement()
    })
}

pub fn describe_instances(reply: &mut Value) {
    if let Some(rows) = reply.get_mut("instances").and_then(Value::as_array_mut) {
        for row in rows.iter_mut().filter(|row| row.is_object()) {
            row[FIELD] = advertisement();
        }
    }
}

pub fn status(offered: Option<&str>) -> Compatibility {
    compare(VERSION, offered, LEGACY_VERSION)
}

/// The code is from the caller's point of view, including on the receiving side.
pub fn incoming_refusal(tool: &str, offered: Option<&str>) -> Option<&'static str> {
    if matches!(tool, "discover_instances" | "meshd_ping") {
        return None;
    }
    match status(offered) {
        Compatibility::UpdateRemote => Some(UPDATE_LOCAL),
        Compatibility::UpdateLocal => Some(UPDATE_REMOTE),
        _ => None,
    }
}

pub fn outgoing_refusal(offered: Option<&str>) -> Option<&'static str> {
    match status(offered) {
        Compatibility::UpdateRemote => Some(UPDATE_REMOTE),
        Compatibility::UpdateLocal => Some(UPDATE_LOCAL),
        _ => None,
    }
}

pub fn message(code: &str) -> Option<&'static str> {
    match code {
        UPDATE_LOCAL => Some("Incompatible fleet protocol: update this Herder."),
        UPDATE_REMOTE => Some("Incompatible fleet protocol: update the other Herder."),
        _ => None,
    }
}

/// Browser status for an individual machine; a legacy answer stays usable.
pub fn display(info: &Value) -> Value {
    let offered = info["protocolVersion"].as_str();
    let compatibility = match status(offered) {
        Compatibility::SameMajor => "compatible",
        Compatibility::Legacy => "legacy",
        Compatibility::Unknown => "unknown",
        Compatibility::UpdateRemote => "update_peer",
        Compatibility::UpdateLocal => "update_local",
    };
    json!({"version":info["version"].as_str(),"protocolVersion":offered,
        "compatibility":compatibility})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versioned_metadata_is_additive() {
        let mut reply = json!({"instances":[{"node_ref":"peer","harness":"zcode"}],"complete":true});
        describe_instances(&mut reply);
        assert_eq!(reply["instances"][0]["harness"], "zcode");
        assert_eq!(reply["complete"], true);
        let info = &reply["instances"][0][FIELD];
        assert_eq!(info["version"], crate::VERSION);
        assert_eq!(mcp_metadata("2026-07-28")[META], *info);
        assert_eq!(display(info)["compatibility"], "compatible");
        assert_eq!(display(&Value::Null)["compatibility"], "legacy");
        assert_eq!(display(&json!({"protocolVersion":"unknown"}))["compatibility"], "unknown");
    }

    #[test]
    fn a_mismatch_has_directions_but_does_not_close_discovery() {
        assert_eq!(incoming_refusal("deliver_message", Some("0.3")), Some(UPDATE_LOCAL));
        assert_eq!(incoming_refusal("deliver_message", Some("2.0")), Some(UPDATE_REMOTE));
        assert_eq!(incoming_refusal("session_list", Some("1.0")), None);
        assert_eq!(incoming_refusal("discover_instances", Some("2.0")), None);
        assert_eq!(outgoing_refusal(Some("2.0")), Some(UPDATE_LOCAL));
        assert_eq!(outgoing_refusal(Some("0.3")), Some(UPDATE_REMOTE));
        assert_eq!(outgoing_refusal(None), None);
        assert!(message(UPDATE_LOCAL).unwrap().contains("update this"));
        assert!(message(UPDATE_REMOTE).unwrap().contains("update the other"));
        assert_eq!(message("not a protocol error"), None);
    }
}
