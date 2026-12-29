use super::*;
use crate::adapters::{claude::{channels::address, own_limit::{self, OwnLimit}}, limit_resets::claude_reset_ms};
use crate::application::coordination::mailbox_choice::cut;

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

#[cfg(test)]
pub(crate) fn observation(page: &Value, now: i64) -> Value { observe(page, now, None) }

fn observe(page: &Value, now: i64, own: Option<OwnLimit>) -> Value {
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
    let held = own.filter(|_| status != "limited")
        .and_then(|own| own_limit::reached(own, &own_limit::of_event(&event["payload"]), now));
    if let Some((window, used, reset)) = held {
        return json!({"status":"limited","window":window,"resets_at_ms":reset,"seen_at":said_at(event),"own":true,"used_percent":used});
    }
    json!({"status":status,"window":window,"resets_at_ms":reset,"seen_at":said_at(event)})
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
        let mut limit = observe(&page, now, own_limit::read(now));
        if limit["status"] == "unknown" { limit["warning"] = json!("No usable Claude limit observation"); }
        row["meta"]["limit"] = limit;
        use crate::application::coordination::{channel_store::ChannelStore, mailbox_choice::live, mailbox_cold};
        let section = mailbox_cold::settings().unwrap_or_default();
        let cfg = &section["hand_over"];
        let store = ChannelStore::from_env().filter(|_| web_id(id) && matches!(cfg["share"].as_u64(), Some(1..=100)));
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

#[test]
fn an_own_limit_reads_like_a_refusal_until_it_is_raised() {
    let page = json!({"data":[{"created_at":"2026-12-29T07:00:00Z","payload":{"type":"rate_limit_event","rate_limit_info":{
        "status":"allowed","rateLimitType":"five_hour","resetsAt":10,"unifiedWindows":{
            "five_hour":{"status":"allowed","utilization":0.5,"resetsAt":10},"seven_day":{"status":"allowed","utilization":0.71,"resetsAt":50}}}}}]});
    for (own, status, window, reset) in [
        (None, "ok", "five_hour", 10000), (Some(own_limit::of(51.0, 100.0)), "ok", "five_hour", 10000),
        (Some(own_limit::of(50.0, 100.0)), "limited", "five_hour", 10000), (Some(own_limit::of(50.0, 70.0)), "limited", "seven_day", 50000),
    ] {
        let seen = observe(&page, 1, own);
        assert_eq!((&seen["status"], &seen["window"], &seen["resets_at_ms"]), (&json!(status), &json!(window), &json!(reset)));
        assert_eq!(seen["seen_at"], "2026-12-29T07:00:00Z");
    }
}
