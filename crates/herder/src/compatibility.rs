use serde_json::{Value, json};

pub const AHAP: &str = "0.1";
/// The first published 0.x runners check the env and the initialize field for
/// exactly 0.1. Send that floor alongside the actual offer until the next major.
pub fn ahap_wire_floor(version: &str) -> &str {
    if major(version) == Some(0) { "0.1" } else { version }
}

pub const PEER: &str = "1.0";
pub const PEER_CAPABILITY: &str = "agent-herder/peer";
pub const UPDATE_HERDER: &str = "Incompatible AHAP_VERSION: update Herder to match this adapter.";
pub const UPDATE_ADAPTER: &str = "Incompatible AHAP version: update the adapter to match Herder.";

fn major(version: &str) -> Option<u64> {
    fn number(part: &str) -> Option<u64> {
        if part.bytes().all(|b| b.is_ascii_digit()) && (!part.starts_with('0') || part == "0") {
            part.parse().ok()
        } else {
            None
        }
    }
    let (a, b) = version.split_once('.')?;
    number(b)?;
    number(a)
}

pub fn ahap_accepts(remote: Option<&str>) -> bool {
    remote.and_then(major).is_some_and(|v| Some(v) == major(AHAP))
}

/// The RC and third-party 0.1 runners did not send a version in their reply.
pub fn ahap_reply_version(reply: &Value) -> Result<&str, &'static str> {
    let offered = match reply.get("ahapVersion") {
        None => "0.1",
        Some(field) => field.as_str().ok_or(UPDATE_ADAPTER)?,
    };
    ahap_accepts(Some(offered)).then_some(offered).ok_or(UPDATE_ADAPTER)
}

pub fn ahap_request(harness: &str) -> Value {
    json!({"ahapVersion":ahap_wire_floor(AHAP),"supportedAhapVersion":AHAP,"productVersion":crate::VERSION,"harness":harness,
        "capabilities":{"events":true}})
}

pub fn ahap_accepts_request(params: &Value) -> bool {
    ahap_accepts(params.get("supportedAhapVersion").unwrap_or(&params["ahapVersion"]).as_str())
}

pub fn ahap_advertise(mut response: Value) -> Value {
    response["ahapVersion"] = AHAP.into();
    response["productVersion"] = crate::VERSION.into();
    response
}

pub fn peer_advertisement() -> Value {
    json!({"protocolVersion":PEER,"version":crate::VERSION,"capabilities":["discoverInstances"]})
}

pub fn peer_state(peer: &Value) -> &'static str {
    match peer.get("protocolVersion").and_then(Value::as_str).and_then(major) {
        Some(v) if Some(v) == major(PEER) => "compatible",
        Some(v) if Some(v) < major(PEER) => "update_peer",
        Some(_) => "update_local",
        None => "unknown",
    }
}

pub fn peer_capabilities(mut caps: rmcp::model::ServerCapabilities) -> rmcp::model::ServerCapabilities {
    caps.experimental.get_or_insert_with(Default::default).insert(
        PEER_CAPABILITY.into(), peer_advertisement().as_object().cloned().unwrap_or_default()
    );
    caps
}

pub fn peer_mismatch(caps: Option<&rmcp::model::ClientCapabilities>) -> Option<&'static str> {
    let offered = caps?.experimental.as_ref()?.get(PEER_CAPABILITY)?;
    match peer_state(&Value::Object(offered.clone())) {
        "update_peer" => Some("Incompatible peer protocol: update the calling Herder to match this server."),
        "update_local" => Some("Incompatible peer protocol: update this server to match the calling Herder."),
        _ => None,
    }
}

/// Transport-independent advertisement; the relay and meshd forward discovery rows.
pub fn advertise_instances(content: &mut Value) {
    if let Some(rows) = content.get_mut("instances").and_then(Value::as_array_mut) {
        for row in rows.iter_mut().filter_map(Value::as_object_mut) {
            row.insert("herderPeer".into(), peer_advertisement());
        }
    }
}

pub fn print_version() -> bool {
    if std::env::args_os().skip(1).eq([std::ffi::OsString::from("--version")]) {
        println!("{}", crate::VERSION);
        true
    } else {
        false
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn majors_and_legacy_handshakes() {
        for (remote, accepted) in [("0.1",true),("0.27",true),("1.0",false),("00.1",false),
            ("0.01",false),("0.+1",false),("0",false),("0.1.0",false)] {
            assert_eq!(ahap_accepts(Some(remote)),accepted);
        }
        assert!(!ahap_accepts(None));
        assert_eq!(ahap_reply_version(&json!({})), Ok("0.1"));
        assert_eq!(ahap_reply_version(&json!({"ahapVersion":"0.2"})), Ok("0.2"));
        assert_eq!(ahap_reply_version(&json!({"ahapVersion":null})), Err(UPDATE_ADAPTER));
        assert_eq!(ahap_wire_floor("0.12"), "0.1");
        assert_eq!(ahap_wire_floor("1.2"), "1.2");
        assert_eq!(ahap_request("echo")["harness"], "echo");
        assert!(ahap_accepts_request(&json!({"ahapVersion":"0.1","supportedAhapVersion":"0.9"})));
        assert!(!ahap_accepts_request(&json!({"ahapVersion":"0.1","supportedAhapVersion":"1.0"})));
        let reply = ahap_advertise(json!({"harness":"echo","capabilities":{"methods":["init"]}}));
        assert_eq!(reply["productVersion"], crate::VERSION);
        assert_eq!(reply["ahapVersion"], AHAP);
        assert_eq!(reply["capabilities"]["methods"], json!(["init"]));
    }

    #[test]
    fn a_missing_peer_advertisement_does_not_claim_compatibility() {
        assert_eq!(peer_state(&Value::Null), "unknown");
        assert!(peer_capabilities(Default::default()).experimental.unwrap().contains_key(PEER_CAPABILITY));
        let mut client = rmcp::model::ClientCapabilities::default();
        assert_eq!(peer_mismatch(Some(&client)), None);
        client.experimental = Some([(PEER_CAPABILITY.into(), serde_json::from_value(json!({"protocolVersion":"9.0"})).unwrap())].into());
        assert!(peer_mismatch(Some(&client)).unwrap().contains("update this server"));
        let mut response = json!({"instances":[{"node_ref":"test"}]});
        advertise_instances(&mut response);
        assert_eq!(response["instances"][0]["herderPeer"], peer_advertisement());
        assert_eq!(peer_state(&peer_advertisement()), "compatible");
        assert_eq!(peer_state(&json!({"protocolVersion":"1.99"})), "compatible");
        assert_eq!(peer_state(&json!({"protocolVersion":"0.1"})), "update_peer");
        assert_eq!(peer_state(&json!({"protocolVersion":"2.0"})), "update_local");
    }
}
