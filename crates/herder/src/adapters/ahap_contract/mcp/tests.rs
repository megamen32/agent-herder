use super::*;
use crate::adapters::ahap_contract::{
    contract_document, EventBatch, EventKind, HarnessEvent, METHODS,
};
use std::collections::BTreeSet;

const DOC: &str = include_str!("../../../../../../docs/external-adapter-protocol.md");

#[test]
fn every_method_has_a_documented_discoverable_mcp_tool() {
    let contract = contract_document();
    let mut names = BTreeSet::from([DESCRIBE]);
    for method in METHODS {
        assert!(names.insert(method.tool), "{}", method.name);
        let definition = tool(method);
        let entry = &contract["methods"][method.name];
        assert_eq!(definition["name"], entry["tool"]);
        assert_eq!(definition["inputSchema"], entry["params"]);
        assert_eq!(definition["inputSchema"]["type"], "object");
        assert_eq!(definition["outputSchema"], entry["result"]);
        let request = Wire::Mcp.request(8, method.name, &json!({})).unwrap();
        assert_eq!(request["method"], "tools/call");
        assert_eq!(request["params"]["name"], definition["name"]);
        assert!(
            DOC.lines()
                .any(|line| line.starts_with(&format!("| `{}` |", method.name))
                    && line.ends_with(&format!("| `{}` |", method.tool))),
            "{}",
            method.name
        );
    }
    assert_eq!(describe_tool()["name"], DESCRIBE);
    assert_eq!(
        Wire::Mcp.request(1, "initialize", &json!({})).unwrap()["params"]["name"],
        DESCRIBE
    );
    assert!(Wire::Mcp.request(1, "nonexistent", &json!({})).is_none());
    assert_eq!(Wire::from_setting(None), Some(Wire::Legacy));
    assert_eq!(Wire::from_setting(Some("mcp")), Some(Wire::Mcp));
    assert!(Wire::from_setting(Some("invalid")).is_none());
}

#[test]
fn every_contract_event_round_trips_in_the_mcp_poll_tool() {
    let schema = crate::adapters::ahap_contract::schema::<EventKind>();
    let kinds = schema["enum"]
        .as_array()
        .expect("EventKind must enumerate its wire names");
    assert!(!kinds.is_empty());
    let definition = tool(by_name("pollEvents").unwrap());
    assert_eq!(definition["name"], "ahap_poll_events");
    let mut events = Vec::new();
    for kind in kinds {
        let name = kind.as_str().unwrap();
        assert!(
            DOC.lines()
                .any(|line| line.starts_with(&format!("| `{name}` |"))
                    && line.ends_with("| `ahap_poll_events` |")),
            "{name}"
        );
        let event: HarnessEvent = serde_json::from_value(json!({"kind":kind,"harness":"opencode",
            "sessionId":"ses_test","data":{"inputId":"input"}}))
        .unwrap();
        events.push(event);
    }
    let batch = EventBatch { events, dropped: 3 };
    let value = serde_json::to_value(&batch).unwrap();
    assert!(jsonschema::is_valid(&definition["outputSchema"], &value));
    let frame = Wire::Mcp
        .reply(json!({"jsonrpc":"2.0","id":9,"result":complete(value)}))
        .unwrap();
    assert_eq!(
        serde_json::from_value::<EventBatch>(frame["result"].clone()).unwrap(),
        batch
    );
}

#[test]
fn tool_receipts_round_trip_without_guessing_at_errors() {
    for value in [
        Value::Null,
        json!(true),
        json!([]),
        json!({"ok":false,"notSubmitted":true}),
    ] {
        let frame = json!({"jsonrpc":"2.0","id":1,"result":complete(value.clone())});
        assert_eq!(Wire::Mcp.reply(frame.clone()).unwrap()["result"], value);
        assert_eq!(Wire::Legacy.reply(frame.clone()), Some(frame));
    }
    for (code, data) in [
        (
            -32000,
            json!({"admitted":true,"nonRetryable":true,"reason":"terminated"}),
        ),
        (-32001, json!({"outcome":"unknown","retryable":false})),
        (-32602, json!({"outcome":"not_submitted"})),
        (-32603, Value::Null),
    ] {
        let error = json!({"code":code,"message":"operation failed","data":data});
        let frame = json!({"jsonrpc":"2.0","id":1,"result":execution_error(error.clone())});
        assert_eq!(Wire::Mcp.reply(frame).unwrap()["error"], error);
    }
    let protocol = json!({"jsonrpc":"2.0","id":1,
        "error":{"code":-32602,"message":"invalid","data":{"notSubmitted":true}}});
    assert!(Wire::Mcp.reply(protocol).unwrap()["error"]
        .get("data")
        .is_none());
    assert!(Wire::Mcp
        .reply(json!({"id":1,"result":{"resultType":"complete","content":[]}}))
        .is_none());
    assert!(Wire::Mcp
        .reply(json!({"id":1,"result":{"resultType":"complete","content":[],"isError":true}}))
        .is_none());
}
