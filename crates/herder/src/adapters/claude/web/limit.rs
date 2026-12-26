use super::*;
use crate::adapters::{claude::channels::address, limit_resets::claude_reset_ms};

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

impl Web {
    pub(super) async fn with_limit(&self, call: &Call, id: &str, now: &str) -> Result<Value, Fault> {
        let mut row = match address(id) {
            Some(at) => self.channel_call(at, call).await?,
            None => session(&self.get(id).await?, now).ok_or(ERROR)?,
        };
        let current = row["meta"]["sessionId"].as_str().unwrap_or(id);
        let page = if web_id(current) {
            let path = format!("../code/sessions/{}/events", current.replacen("session_", "cse_", 1));
            self.fetch(&path, &[("limit", "100"), ("sort_order", "desc")], false).await.unwrap_or_default()
        } else { Value::Null };
        let now = chrono::DateTime::parse_from_rfc3339(now).map_err(|_| ERROR)?.timestamp_millis();
        let mut limit = observation(&page, now);
        if limit["status"] == "unknown" { limit["warning"] = json!("No usable Claude limit observation"); }
        row["meta"]["limit"] = limit;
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
