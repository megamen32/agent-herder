use serde_json::{Map, Value, json};

pub(crate) const REASON: &str = "ChatGPT tab limit reached before draft creation";

pub(crate) fn params(harness: &str, options: Value) -> Value {
    let mut params = json!({"options":options});
    if harness == "chatgpt" {
        params["tabLimitHints"] = json!(true);
    }
    params
}

pub(crate) fn hints(method: &str, params: &Value) -> bool {
    method == "createSession" && params["tabLimitHints"] == true
}

#[test]
fn legacy_clients_keep_the_exact_refusal() {
    assert!(!hints("createSession", &json!({"options":{}})));
    let request = params("chatgpt", json!({}));
    assert!(hints("createSession", &request));
    assert!(!hints("sendMessage", &request));
    assert_eq!(params("codex", json!({})), json!({"options":{}}));
}

pub(crate) fn error(ids: &[u32]) -> Value {
    let mut value = json!({"code": -32000, "message": "ChatGPT tab limit reached",
        "data": {"outcome": "not_submitted", "reason": "chatgpt_tab_limit"}});
    if !ids.is_empty() {
        value["data"]["leased_idle_candidates"] = json!(ids);
    }
    value
}

fn valid(ids: &[u32]) -> bool {
    (1..=8).contains(&ids.len())
        && ids
            .iter()
            .enumerate()
            .all(|(i, id)| *id > 0 && !ids[..i].contains(id))
}

pub(crate) fn candidates(reason: &str) -> Option<Vec<u32>> {
    if reason == REASON {
        return Some(vec![]);
    }
    let raw = reason.strip_prefix(REASON)?.strip_prefix("; leased=")?;
    let ids: Vec<u32> = serde_json::from_str(raw).ok()?;
    (valid(&ids) && json!(ids).to_string() == raw).then_some(ids)
}

// Only createSession checks the cap before reserving a draft. Never infer a send outcome.
pub(super) fn rejected(harness: &str, method: &str, frame: &Map<String, Value>) -> Option<String> {
    if harness != "chatgpt" || method != "createSession" || frame.len() != 3 {
        return None;
    }
    let value = frame.get("error")?;
    if value == &error(&[]) {
        return Some(REASON.into());
    }
    let ids: Vec<u32> =
        serde_json::from_value(value["data"]["leased_idle_candidates"].clone()).ok()?;
    (valid(&ids) && value == &error(&ids)).then(|| format!("{REASON}; leased={}", json!(ids)))
}

#[test]
fn tab_limit_requires_exact_create_refusal() {
    let mut frame = json!({"jsonrpc":"2.0", "id":1, "error":error(&[7,8])});
    let reason = rejected("chatgpt", "createSession", frame.as_object().unwrap()).unwrap();
    assert_eq!(candidates(&reason), Some(vec![7, 8]));
    for bad in [vec![0], vec![7, 7], (1..=9).collect()] {
        frame["error"] = error(&bad);
        assert!(rejected("chatgpt", "createSession", frame.as_object().unwrap()).is_none());
    }
    frame["error"] = error(&[]);
    for (harness, method, expected) in [
        ("chatgpt", "createSession", true),
        ("chatgpt", "sendMessage", false),
        ("codex", "createSession", false),
    ] {
        assert_eq!(
            rejected(harness, method, frame.as_object().unwrap()).is_some(),
            expected
        );
    }
    frame["error"]["data"]["outcome"] = json!("unknown");
    assert!(rejected("chatgpt", "createSession", frame.as_object().unwrap()).is_none());
    frame["error"] = error(&[]);
    frame["result"] = json!({});
    assert!(rejected("chatgpt", "createSession", frame.as_object().unwrap()).is_none());
}
