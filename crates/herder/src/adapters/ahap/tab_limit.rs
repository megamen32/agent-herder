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

/// Fail open: nothing was sent and the owner decides instead of a refusal.
const ASK_PREFIX: &str = "ChatGPT tab limit reached before draft creation; ask=";
const STATES: [&str; 10] = ["anchor", "reserved", "leased", "read", "answering_leased", "unread",
    "home_leased", "home", "manual_leased", "manual"];
const MAX_DETAILS: usize = 4096;

pub(crate) fn ask(details: &Value) -> Value {
    json!({"code": -32000, "message": "ChatGPT tab limit reached",
        "data": {"outcome": "not_submitted", "reason": "chatgpt_tab_limit", "ask": true, "details": details}})
}

fn blocker(value: &Value) -> bool {
    value.as_object().is_some_and(|o| o.len() == 4)
        && value["tab_id"].as_u64().is_some_and(|id| id > 0)
        && value["state"].as_str().is_some_and(|s| STATES.contains(&s))
        && value["title"].as_str().is_some_and(|s| s.chars().count() <= 120 && !s.chars().any(char::is_control))
        && value["route"].as_str().is_some_and(|r| r.starts_with('/') && r.len() <= 128
            && r.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-')))
}

fn details(value: &Value) -> bool {
    value.as_object().is_some_and(|o| o.len() == 6)
        && value["limit"] == 8
        && value["open"].as_u64().is_some_and(|n| n <= 64)
        && value["manual_tabs"].as_u64().is_some_and(|n| n <= 64)
        && value["waited_seconds"].as_u64().is_some_and(|n| n <= 3600)
        && (value["oldest"].is_null() || blocker(&value["oldest"]))
        && value["blockers"].as_array().is_some_and(|a| a.len() <= 16 && a.iter().all(blocker))
}

fn ask_reason(error: &Value) -> Option<String> {
    let data = &error["data"];
    (error["code"] == -32000
        && error["message"] == "ChatGPT tab limit reached"
        && data["outcome"] == "not_submitted"
        && data["reason"] == "chatgpt_tab_limit"
        && data["ask"] == true
        && data["details"].to_string().len() <= MAX_DETAILS
        && details(&data["details"]))
        .then(|| format!("{ASK_PREFIX}{}", data["details"]))
}

/// The stored ask reason back to its bounded details.
pub(crate) fn ask_details(reason: &str) -> Option<Value> {
    let raw = reason.strip_prefix(ASK_PREFIX)?;
    let value: Value = serde_json::from_str(raw).ok()?;
    (raw.len() <= MAX_DETAILS && details(&value) && value.to_string() == raw).then_some(value)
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
    if let Some(reason) = ask_reason(value) {
        return Some(reason);
    }
    let ids: Vec<u32> =
        serde_json::from_value(value["data"]["leased_idle_candidates"].clone()).ok()?;
    (valid(&ids) && value == &error(&ids)).then(|| format!("{REASON}; leased={}", json!(ids)))
}

#[test]
fn tab_ask_is_recognized_only_as_an_exact_bounded_create_refusal() {
    let blocker = json!({"tab_id": 7, "title": "Ревью PR", "route": "/c/abc", "state": "leased"});
    let details = json!({"limit": 8, "open": 8, "waited_seconds": 60, "manual_tabs": 1,
        "oldest": blocker, "blockers": [blocker]});
    let mut frame = json!({"jsonrpc":"2.0", "id":1, "error":ask(&details)});
    let recognize = |frame: &Map<String, Value>| rejected("chatgpt", "createSession", frame);
    let reason = recognize(frame.as_object().unwrap()).unwrap();
    assert_eq!(ask_details(&reason), Some(details.clone()));
    for bad in [
        json!({"tab_id": 0, "title": "t", "route": "/c/abc", "state": "leased"}),
        json!({"tab_id": 7, "title": "t", "route": "/c/abc", "state": "owned"}),
        json!({"tab_id": 7, "title": "a\nb", "route": "/c/abc", "state": "leased"}),
        json!({"tab_id": 7, "title": "t", "route": "https://x", "state": "leased"}),
        json!({"tab_id": 7, "title": "t", "route": "/c/abc", "state": "leased", "extra": 1}),
    ] {
        let mut changed = details.clone();
        changed["oldest"] = bad.clone();
        frame["error"] = ask(&changed);
        assert!(recognize(frame.as_object().unwrap()).is_none(), "{bad}");
    }
    for changed in [
        json!({"limit": 8, "open": 8, "waited_seconds": 60, "manual_tabs": 0, "oldest": null, "blockers": []}),
        details.clone(),
    ] {
        frame["error"] = ask(&changed);
        assert_eq!(ask_details(&recognize(frame.as_object().unwrap()).unwrap()), Some(changed));
    }
    frame["error"] = ask(&Value::Null);
    assert!(recognize(frame.as_object().unwrap()).is_none());
    frame["error"] = ask(&details);
    frame["error"]["data"]["outcome"] = json!("unknown");
    assert!(recognize(frame.as_object().unwrap()).is_none());
    frame["error"] = ask(&details);
    for (harness, method, expected) in [("chatgpt", "createSession", true), ("chatgpt", "sendMessage", false), ("codex", "createSession", false)] {
        assert_eq!(rejected(harness, method, frame.as_object().unwrap()).is_some(), expected);
    }
    for reason in [REASON.to_owned(), format!("{REASON}; leased=[7]"), format!("{ASK_PREFIX}not json"), format!("{ASK_PREFIX}{{}}")] {
        assert!(ask_details(&reason).is_none(), "{reason}");
    }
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
