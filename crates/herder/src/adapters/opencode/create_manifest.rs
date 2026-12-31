//! Capabilities owned by the OpenCode AHAP runner and its local native port.
use serde_json::{Value, json};

pub fn declared_capabilities() -> Value {
    json!({"create":true,"modelAtCreate":true,"noticeHold":true,"callbackAlias":"openchamber",
        "idleContinuation":true,"idleSessionCosts":true,"projectModelRestrictions":true,
        "controlCapabilities":{"indexedSearch":true,"composerGoal":true,"autopilot":true},
        "extensions":{
            "mcp":{"scopes":["global","project"],"transports":["stdio","http"],"actions":["list","add","remove","enable","disable"]},
            "skill":{"scopes":["global","project"],"actions":["list","add","remove","enable","disable","project_only"]}}})
}

#[test]
fn create_manifest_contains_catalog_and_extension_controls() {
    let caps = declared_capabilities();
    assert_eq!(caps["modelAtCreate"], true);
    assert_eq!(caps["controlCapabilities"]["indexedSearch"], true);
    assert!(caps["extensions"]["mcp"].is_object());
    assert!(caps["extensions"]["skill"]["actions"].as_array().unwrap().contains(&json!("project_only")));
}
