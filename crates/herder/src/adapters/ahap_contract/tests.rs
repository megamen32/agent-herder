use super::*;
#[test]
fn portable_contract_has_standalone_schemas() {
    let doc = contract_document();
    assert_eq!(doc["ahapVersion"], "0.1");
    assert_eq!(doc["methods"].as_object().unwrap().len(), METHODS.len());
    assert_eq!(doc["methods"]["sendMessage"]["effect"], "once");
    assert_eq!(doc["methods"]["getSession"]["required"], true);
    assert_eq!(doc["methods"]["pollEvents"]["retryable"], false);
    for names in [json!(["init", "init"]), json!([""])] {
        assert!(serde_json::from_value::<Capabilities>(json!({"methods":names})).is_err());
    }
    assert!(jsonschema::is_valid(
        &doc["initialize"]["result"],
        &json!({"harness":"x","capabilities":{"methods":["init"]}})
    ));
    assert!(!jsonschema::is_valid(
        &doc["initialize"]["result"],
        &json!({"harness":"x","capabilities":{"methods":["init","init"]}})
    ));
    assert!(!jsonschema::is_valid(
        &doc["event"],
        &json!({"kind":"turn.started","harness":"x","status":"bogus"})
    ));
    for queue in [true, false] {
        let params =
            json!({"id":"s","options":{"message":"hi","inputId":"k","queue":queue,"steer":true}});
        assert_eq!(
            serde_json::from_value::<Active>(params.clone()).is_ok(),
            !queue
        );
        assert_eq!(
            jsonschema::is_valid(&doc["methods"]["sendActiveMessage"]["params"], &params),
            !queue
        );
    }
}
use serde_json::json;
#[test]
fn schemas_cover_both_sides_and_reject_bad_payloads() {
    for spec in METHODS {
        for schema in [spec.params_schema(), spec.result_schema()] {
            jsonschema::validator_for(&schema).unwrap();
        }
    }
    for (name, good, bad) in [
        (
            "getSession",
            json!({"id":"s"}),
            json!({"id":"s","options":null}),
        ),
        (
            "sendActiveMessage",
            json!({"id":"s","options":{"message":"m","inputId":"k"}}),
            json!({"id":"s","options":{"message":"m"}}),
        ),
        (
            "respondPermission",
            json!({"id":"s","permissionId":"p","response":"deny"}),
            json!({"id":"s","permissionId":"p","response":"yes"}),
        ),
        (
            "observeTurn",
            json!({"id":"s","turnId":"t","lastMessageId":"a"}),
            json!({"id":"s","turnId":42}),
        ),
        (
            "getCodexHistoryPage",
            json!({"id":"s","limit":1}),
            json!({"id":"s"}),
        ),
    ] {
        let schema = by_name(name).unwrap().params_schema();
        assert!(jsonschema::is_valid(&schema, &good));
        assert!(!jsonschema::is_valid(&schema, &bad));
    }
    let result = by_name("getSession").unwrap().result_schema();
    assert!(jsonschema::is_valid(&result, &Value::Null));
    assert!(!jsonschema::is_valid(&result, &json!({"id":"s"})));
    let caps = json!({"methods":["init"],"deliveryModes":["start"],"controlCapabilities":{"resume":false},"future":42});
    assert_eq!(
        serde_json::to_value(serde_json::from_value::<Capabilities>(caps.clone()).unwrap())
            .unwrap(),
        caps
    );
    let minor = json!({"ahapVersion":"0.2","harness":"x"});
    assert!(serde_json::from_value::<InitializeParams>(minor.clone()).is_ok());
    assert!(jsonschema::is_valid(
        &contract_document()["initialize"]["params"],
        &minor
    ));
}
use std::collections::HashSet;
#[test]
fn table_matches_spec_and_is_unique() {
    let doc = include_str!("../../../../../docs/external-adapter-protocol.md");
    let table = doc
        .split("## Methods (HarnessAdapter)")
        .nth(1)
        .unwrap()
        .split("## Events")
        .next()
        .unwrap();
    let names: HashSet<_> = table
        .lines()
        .filter_map(|l| l.strip_prefix("| `")?.split('`').next())
        .collect();
    assert_eq!(names.len(), METHODS.len());
    assert_eq!(
        METHODS.iter().map(|m| m.name).collect::<HashSet<_>>(),
        names
    );
    assert_eq!(
        METHODS.iter().map(|m| m.tool).collect::<HashSet<_>>().len(),
        METHODS.len()
    );
    for m in METHODS {
        assert_eq!(by_name(m.name), Some(m));
        assert_eq!(by_tool(m.tool), Some(m));
        assert_eq!(may_retry(m.name), m.effect == Effect::Read);
    }
    assert!(!may_retry("unknown"));
}
#[test]
fn event_roundtrip() {
    let value = serde_json::json!({"kind":"permission.requested","harness":"codex","sessionId":"s","permissionId":"p"});
    let parsed: HarnessEvent = serde_json::from_value(value.clone()).unwrap();
    assert_eq!(parsed.kind, EventKind::PermissionRequested);
    assert_eq!(serde_json::to_value(parsed).unwrap(), value);
    assert!(serde_json::from_value::<HarnessEvent>(
        serde_json::json!({"kind":"bad","harness":"codex"})
    )
    .is_err());
}
#[test]
fn params_and_results_roundtrip() {
    let wire = serde_json::json!({"id":"s","permissionId":"p","response":"allow","remember":false});
    let params: Params = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(params).unwrap(), wire);
    assert!(serde_json::from_value::<Params>(serde_json::json!({"response":"maybe"})).is_err());
    let wire = serde_json::json!({"ok":false,"nonRetryable":true});
    let result: ControlResult = serde_json::from_value(wire.clone()).unwrap();
    assert_eq!(serde_json::to_value(result).unwrap(), wire);
}

#[test]
fn attachment_metadata_opt_in_is_typed_and_preserves_the_normal_session_contract() {
    let spec = by_name("getSession").unwrap();
    let params = json!({"id":"chatgpt::fixture","options":{"attachmentDeliveryOnly":true}});
    assert_eq!(
        serde_json::to_value(serde_json::from_value::<GetSession>(params.clone()).unwrap())
            .unwrap(),
        params
    );
    assert!(jsonschema::is_valid(&spec.params_schema(), &params));
    assert!(!jsonschema::is_valid(
        &spec.params_schema(),
        &json!({"id":"fixture","options":{"attachmentDeliveryOnly":"true"}})
    ));
    let result = spec.result_schema();
    let ordinary = json!({"id":"fixture","harness":"chatgpt","status":"idle","title":"fixture","cwd":"/fixture","hostId":"fixture-host","lastActivity":"2026-01-01T00:00:00Z","needsPermission":false});
    assert!(jsonschema::is_valid(&result, &ordinary));
    let metadata = json!({"id":"fixture","meta":{"attachmentDelivery":{"imageInput":true,"fileInput":true,"maxFiles":16,"maxTotalBytes":2097152}}});
    assert!(jsonschema::is_valid(&result, &metadata));
    for bad in [
        json!({"id":"fixture"}),
        json!({"id":"fixture","meta":{"attachmentDelivery":{}}}),
        json!({"id":"fixture","meta":{"attachmentDelivery":{"imageInput":"true","fileInput":true,"maxFiles":16,"maxTotalBytes":2097152}}}),
        json!({"id":"fixture","meta":{"attachmentDelivery":{"imageInput":true,"fileInput":true,"maxFiles":0,"maxTotalBytes":2097152}}}),
    ] {
        assert!(!jsonschema::is_valid(&result, &bad));
    }
    assert!(jsonschema::is_valid(&result, &Value::Null));
}
