//! Adapter rows for the web UI, projected from the capabilities each adapter declares in its
//! AHAP initialize response. Pure: instance rows in, JSON out. The core never branches on
//! harness names; a harness gets a capability only when its own declaration says so.

use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// Control keys the UI reads (`HarnessCapabilities` in `src/types/common.ts`).
const CONTROL_KEYS: &[&str] = &[
    "stableInputIdRequired",
    "imageInput",
    "fileInput",
    "steer",
    "serviceTier",
    "queueProcessing",
    "continueByMessage",
    "composerGoal",
    "autopilot",
    "pollHistory",
    "attachmentCaptionRequired",
    "indexedSearch",
    "cancelTurn",
    "detach",
    "resume",
    "terminate",
    "recover",
    "fork",
    "modelSwitch",
    "subagents",
    "events",
    "projects",
];

/// Only the boolean declarations the UI can act on; anything else is dropped, never inferred.
pub(super) fn control_capabilities(declared: &Value) -> Option<Value> {
    let control = declared.get("controlCapabilities").and_then(Value::as_object);
    let stop_hook = declared.pointer("/stopHook/ingressId").and_then(Value::as_str)
        .is_some_and(|id| !id.trim().is_empty());
    if control.is_none() && !stop_hook {
        return None;
    }
    let mut picked: Map<String, Value> = CONTROL_KEYS
        .iter()
        .filter_map(|key| {
            control
                .and_then(|object| object.get(*key))
                .and_then(Value::as_bool)
                .map(|flag| ((*key).to_owned(), json!(flag)))
        })
        .collect();
    if stop_hook {
        picked.entry("autopilot").or_insert(json!(true));
    }
    Some(Value::Object(picked))
}

/// `browserFeatures.chatCreation` decides whether the create-chat picker lists the harness.
pub(super) fn browser_features(declared: &Value) -> Option<Value> {
    let chat_creation = declared
        .pointer("/browserFeatures/chatCreation")
        .and_then(Value::as_bool)?;
    Some(json!({ "chatCreation": chat_creation }))
}

/// One UI row. A harness is listed only when its owner answered discovery, so it
/// is active and ready: the UI loads model catalogs only for active adapters.
/// `capabilities` stays null when the owner did not declare any, which the UI
/// reads as "unknown" and hides capability-gated controls for.
pub(super) fn adapter_row(harness: &str, declared: Option<&Value>) -> Value {
    let mut row = json!({
        "id": harness,
        "name": harness,
        "status": "active",
        "enabled": true,
        "active": true,
        "ready": true,
        "capabilities": declared.and_then(control_capabilities),
    });
    if let Some(features) = declared.and_then(browser_features) {
        row["browserFeatures"] = features;
    }
    row
}

/// Per harness, the first instance row that carries a declared capabilities object wins.
/// Rows without a harness are skipped.
pub(super) fn harness_declarations(instances: &[Value]) -> BTreeMap<&str, Option<&Value>> {
    instances
        .iter()
        .filter_map(|instance| {
            let harness = instance["harness"].as_str()?;
            let declared = instance.get("capabilities").filter(|value| value.is_object());
            Some((harness, declared))
        })
        .fold(BTreeMap::new(), |mut acc, (harness, declared)| {
            let slot: &mut Option<&Value> = acc.entry(harness).or_default();
            *slot = slot.or(declared);
            acc
        })
}

/// Body of `GET /api/adapters`. Event sources are not ported: the Rust owner has no
/// supervisor to report them, so the answer says so explicitly.
pub(super) fn listing(instances: &[Value]) -> Value {
    let rows: Vec<Value> = harness_declarations(instances)
        .into_iter()
        .map(|(harness, declared)| adapter_row(harness, declared))
        .collect();
    json!({
        "adapters": rows,
        "eventSources": [],
        "eventSourcesAvailable": false,
        "complete": false,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn control_capabilities_keeps_only_declared_booleans() {
        let cases = [
            (json!({}), None),
            (json!({"controlCapabilities": null}), None),
            (json!({"controlCapabilities": []}), None),
            (json!({"stopHook":{"ingressId":"test-hook"}}), Some(json!({"autopilot":true}))),
            (json!({"stopHook":{"ingressId":"test-hook"},"controlCapabilities":{"autopilot":false}}), Some(json!({"autopilot":false}))),
            (json!({"controlCapabilities": {}}), Some(json!({}))),
            (
                json!({"controlCapabilities": {"imageInput": true, "fileInput": false, "steer": "yes"}}),
                Some(json!({"imageInput": true, "fileInput": false})),
            ),
            (
                json!({"controlCapabilities": {"unknownFlag": true, "modelSwitch": true}}),
                Some(json!({"modelSwitch": true})),
            ),
        ];
        for (declared, expected) in cases {
            assert_eq!(control_capabilities(&declared), expected, "{declared}");
        }
    }

    #[test]
    fn browser_features_needs_a_boolean_chat_creation() {
        let cases = [
            (json!({}), None),
            (json!({"browserFeatures": {}}), None),
            (json!({"browserFeatures": {"chatCreation": "true"}}), None),
            (
                json!({"browserFeatures": {"chatCreation": false}}),
                Some(json!({"chatCreation": false})),
            ),
            (
                json!({"browserFeatures": {"chatCreation": true}}),
                Some(json!({"chatCreation": true})),
            ),
        ];
        for (declared, expected) in cases {
            assert_eq!(browser_features(&declared), expected, "{declared}");
        }
    }

    #[test]
    fn undeclared_adapter_row_reports_null_capabilities() {
        let row = adapter_row("codex", None);
        assert_eq!(row["id"], "codex");
        assert_eq!(row["capabilities"], Value::Null);
        assert!(row.get("browserFeatures").is_none());
    }

    #[test]
    fn declared_adapter_row_carries_ui_fields() {
        let declared = json!({
            "controlCapabilities": {"imageInput": true, "fileInput": true, "steer": false},
            "browserFeatures": {"chatCreation": false}
        });
        let row = adapter_row("fixture", Some(&declared));
        assert_eq!(
            row["capabilities"],
            json!({"imageInput": true, "fileInput": true, "steer": false})
        );
        assert_eq!(row["browserFeatures"], json!({"chatCreation": false}));
    }

    #[test]
    fn harness_declarations_takes_first_declared_instance_per_harness() {
        let declared = json!({"controlCapabilities": {"imageInput": true}});
        let instances = vec![
            json!({"harness": "b", "capabilities": null}),
            json!({"harness": "a"}),
            json!({"harness": "b", "capabilities": declared}),
            json!({"harness": "b", "capabilities": {"controlCapabilities": {"steer": true}}}),
            json!({"capabilities": {"controlCapabilities": {"steer": true}}}),
            json!({"harness": "c", "capabilities": "not-an-object"}),
        ];
        let found = harness_declarations(&instances);
        let keys: Vec<&str> = found.keys().copied().collect();
        assert_eq!(keys, vec!["a", "b", "c"]);
        assert_eq!(found["a"], None);
        assert_eq!(found["b"], Some(&declared));
        assert_eq!(found["c"], None);
    }

    #[test]
    fn listing_builds_sorted_rows_and_reports_no_event_sources() {
        assert_eq!(
            listing(&[]),
            json!({"adapters": [], "eventSources": [], "eventSourcesAvailable": false, "complete": false})
        );
        let instances = vec![
            json!({"harness": "zeta", "capabilities": {"controlCapabilities": {"fileInput": true}}}),
            json!({"harness": "alpha"}),
        ];
        let value = listing(&instances);
        assert_eq!(value["adapters"][0]["id"], "alpha");
        assert_eq!(value["adapters"][0]["capabilities"], Value::Null);
        assert_eq!(value["adapters"][1]["id"], "zeta");
        assert_eq!(
            value["adapters"][1]["capabilities"],
            json!({"fileInput": true})
        );
        assert_eq!(value["eventSourcesAvailable"], false);
    }

    #[test]
    fn discovered_harnesses_are_active_so_the_ui_loads_their_models() {
        let row = adapter_row("opencode", None);
        assert_eq!((row["active"].clone(), row["ready"].clone(), row["status"].clone()), (json!(true), json!(true), json!("active")));
    }
}
