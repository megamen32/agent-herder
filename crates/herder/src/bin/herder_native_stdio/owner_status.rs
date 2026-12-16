use herder::adapters::ahap::ReadFailure;
use herder::application::scoped_stop::watchlist::excerpt;
use serde_json::{Value, json};

pub(super) async fn with_quota(mut value: Value) -> Value {
    let model = value["model"].as_str().unwrap_or("");
    let (provider, model) = value["provider"]
        .as_str()
        .map(|p| (p, model))
        .or_else(|| model.split_once('/'))
        .unwrap_or(("", model));
    value["interfaceQuota"] =
        herder::application::interface_quota::snapshot(provider, model, None, None).await;
    value
}

pub(super) fn snapshot(
    provider: &str,
    owner: &str,
    id: &str,
    read: Result<Value, ReadFailure>,
) -> Value {
    let value = match read {
        Ok(value) if value["id"] == id => value,
        Ok(_) => return ReadFailure::Identity.diagnostic(owner),
        Err(reason) => return reason.diagnostic(owner),
    };
    let Some(status @ ("running" | "idle" | "unknown")) = value["status"].as_str() else {
        return ReadFailure::Protocol.diagnostic(owner);
    };
    let assistant = value["assistant"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(|s| excerpt(s, 160));
    json!({"status":status, "runtimeStatus":status, "assistant":assistant,
        "provider":provider, "source":"page_cache", "complete":false,
        "limitations":["Page cache only; provider failure history is unavailable."]})
}

#[test]
fn only_matching_cached_activity_is_a_status() {
    for status in ["idle", "running", "unknown"] {
        let r = snapshot("web", "a", "x", Ok(json!({"id":"x","status":status})));
        assert_eq!(r["status"], status);
        assert_eq!(r["complete"], false);
    }
    for read in [
        Ok(json!({"id":"y","status":"idle","assistant":"private"})),
        Ok(json!({"id":"x","status":"completed"})),
        Err(ReadFailure::RpcTimeout),
    ] {
        let r = snapshot("web", "a", "x", read);
        assert_eq!(r["owner"], "a");
        assert!(r.get("status").is_none());
        assert!(!r.to_string().contains("private"));
    }
}
