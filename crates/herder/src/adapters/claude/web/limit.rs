use super::*;
use crate::adapters::{claude::channels::address, limit_resets::claude_reset_ms};
use crate::application::coordination::{channel_store::ChannelStore, mailbox_choice::cut};

#[test]
fn newest_usage_only() {
    let events = json!([{"payload":{"type":"user"}},
        {"payload":{"type":"assistant","message":{"usage":{"input_tokens":4,"cache_creation_input_tokens":7,"cache_read_input_tokens":11}}}},
        {"payload":{"type":"assistant","message":{"usage":{"input_tokens":99}}}}]);
    let rows = events.as_array().unwrap();
    assert_eq!(context_tokens(rows), Some(22));
    assert_eq!(context_tokens(&rows[2..]), None);
}

fn context_tokens(events: &[Value]) -> Option<u64> {
    let latest = events.iter().find(|e| e["payload"]["type"] == "assistant")?;
    let usage = &latest["payload"]["message"]["usage"];
    usage["input_tokens"].as_u64()?.checked_add(usage["cache_creation_input_tokens"].as_u64()?)?
        .checked_add(usage["cache_read_input_tokens"].as_u64()?)
}

pub(crate) fn observation(page: &Value, now: i64) -> Value {
    let event = page["data"].as_array().into_iter().flatten()
        .find(|e| e["payload"]["type"] == "rate_limit_event").unwrap_or(&Value::Null);
    let info = &event["payload"]["rate_limit_info"];
    let window = info["rateLimitType"].as_str();
    let reset = claude_reset_ms(info).or_else(|| claude_reset_ms(&info["unifiedWindows"][window?]));
    let status = match (info["status"].as_str(), reset) {
        (Some("rejected"), Some(t)) if t > now => "limited",
        (Some("rejected"), Some(_)) | (Some("allowed" | "allowed_warning"), _) => "ok",
        _ => "unknown",
    };
    json!({"status":status,"window":window,"resets_at_ms":reset,"seen_at":said_at(event)})
}

// Transcript sharing needs the Unix-proven channel-store root and private
// observation writer. Ordinary quota observations remain portable.
#[cfg(unix)]
fn observation_store(id: &str, cfg: &Value) -> Option<ChannelStore> {
    ChannelStore::from_env().filter(|_| web_id(id) && matches!(cfg["share"].as_u64(), Some(1..=100)))
}

#[cfg(not(unix))]
fn observation_store(_id: &str, _cfg: &Value) -> Option<ChannelStore> {
    None
}

#[cfg(all(test, not(unix)))]
#[test]
fn transcript_sharing_requires_a_verified_native_store() {
    assert!(observation_store("session_fixture", &json!({"share":100})).is_none());
}

impl Web {
    pub(super) async fn with_limit(&self, call: &Call, id: &str, now: &str) -> Result<Value, Fault> {
        let mut row = match address(id) {
            Some(at) => self.channel_call(at, call).await?,
            None => session(&self.get(id).await?, now).ok_or(ERROR)?,
        };
        let current = row["meta"]["sessionId"].as_str().unwrap_or(id);
        let mut page = if web_id(current) {
            let path = format!("../code/sessions/{}/events", current.replacen("session_", "cse_", 1));
            self.fetch(&path, &[("limit", "100"), ("sort_order", "desc")], false).await.unwrap_or_default()
        } else { Value::Null };
        let now = chrono::DateTime::parse_from_rfc3339(now).map_err(|_| ERROR)?.timestamp_millis();
        let mut limit = observation(&page, now);
        if limit["status"] == "unknown" { limit["warning"] = json!("No usable Claude limit observation"); }
        row["meta"]["limit"] = limit;
        use crate::application::coordination::{mailbox_choice::live, mailbox_cold};
        let section = mailbox_cold::settings().unwrap_or_default();
        let cfg = &section["hand_over"];
        let store = observation_store(id, cfg);
        let session = format!("claude-web:{id}");
        let mut seen = json!({});
        if let Some(events) = page.get_mut("data").and_then(Value::as_array_mut) {
            row["meta"]["turnTimes"] = json!(events.iter().take(100)
                .filter(|e| matches!(e["payload"]["type"].as_str(), Some("result" | "assistant")))
                .map(|e| &e["created_at"]).collect::<Vec<_>>());
            let Some(tokens) = context_tokens(events) else {
                if let Some(store) = store { let _ = live::remember(&store, cfg, &session, &seen); }
                return Ok(row);
            };
            row["meta"]["contextTokens"] = json!(tokens);
            if let Some(last) = events.iter().find(|e| e["payload"]["type"] == "assistant") {
                if !row["model"].is_string() { row["model"] = last["payload"]["message"]["model"].clone(); }
            }
            events.reverse();
            let summary = cut(events);
            row["meta"]["cutChars"] = json!(summary.chars().count());
            if store.is_some() {
                seen = json!({"status":row["status"],"model":row["model"],"lastActivityAt":row["lastActivity"],
                    "meta":{"contextTokens":tokens,"cut":summary}});
            }
        }
        if let Some(store) = store { let _ = live::remember(&store, cfg, &session, &seen); }
        Ok(row)
    }
}

#[test]
fn only_the_latest_explicit_refusal_before_reset_counts() {
    let event = |status: &str| json!({"payload":{"type":"rate_limit_event","rate_limit_info":{
        "status":status,"resetsAt":10,"utilization":0.99}}});
    let hit = event("rejected");
    for (data, now, expected) in [
        (json!([hit]), 9999, "limited"), (json!([hit]), 10000, "ok"),
        (json!([event("allowed"), hit]), 1, "ok"), (json!([event("allowed_warning")]), 1, "ok"),
        (json!([]), 1, "unknown"), (json!([{"payload":{"type":"result","api_error_status":429}}]), 1, "unknown"),
    ] { assert_eq!(observation(&json!({"data":data}), now)["status"], expected); }
}
