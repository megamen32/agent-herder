use serde_json::{Map, Value, json};

pub(crate) const REASON: &str = "ChatGPT tab limit reached before draft creation";

pub(crate) fn error() -> Value {
    json!({"code": -32000, "message": "ChatGPT tab limit reached",
        "data": {"outcome": "not_submitted", "reason": "chatgpt_tab_limit"}})
}

// Only createSession checks the cap before reserving a draft. Never infer a send outcome.
pub(super) fn rejected(harness: &str, method: &str, frame: &Map<String, Value>) -> bool {
    harness == "chatgpt"
        && method == "createSession"
        && frame.len() == 3
        && frame.get("error") == Some(&error())
}

#[test]
fn tab_limit_requires_exact_create_refusal() {
    let mut frame = json!({"jsonrpc":"2.0", "id":1, "error":error()});
    for (harness, method, expected) in [
        ("chatgpt", "createSession", true),
        ("chatgpt", "sendMessage", false),
        ("codex", "createSession", false),
    ] {
        assert_eq!(
            rejected(harness, method, frame.as_object().unwrap()),
            expected
        );
    }
    frame["error"]["data"]["outcome"] = json!("unknown");
    assert!(!rejected(
        "chatgpt",
        "createSession",
        frame.as_object().unwrap()
    ));
    frame["error"] = error();
    frame["result"] = json!({});
    assert!(!rejected(
        "chatgpt",
        "createSession",
        frame.as_object().unwrap()
    ));
}
