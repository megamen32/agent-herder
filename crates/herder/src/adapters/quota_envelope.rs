//! Pure readers for the coding-plan quota envelopes. The endpoints and the
//! MiniMax row choice follow OpenChamber's quota providers
//! (https://github.com/btriapitsyn/openchamber, MIT, (c) 2025 Bohdan Triapitsyn),
//! rewritten here; no code is copied.
use serde_json::Value;

/// Why a 2xx answer that carries a non-success code is not a quota reading.
/// Z.AI answers HTTP 200 with `{"code":500,"msg":"...coding plan","success":false}`
/// for a key without a plan; MiniMax puts its reason in `base_resp.status_code`.
pub fn classify(provider: &str, code: Option<&str>, msg: Option<&str>) -> &'static str {
    let msg = msg.unwrap_or_default().to_ascii_lowercase();
    match (provider, code.unwrap_or_default()) {
        ("glm", _) if msg.contains("coding plan") => "no_active_plan",
        ("glm", "401" | "1000" | "1001" | "1002" | "1003" | "1004") => "auth",
        ("minimax", "1004" | "2049") => "auth",
        ("minimax", "1008") => "insufficient_balance",
        ("minimax", "1002" | "1039") => "rate_limited",
        _ if msg.contains("api key") || msg.contains("token") && msg.contains("invalid") => "auth",
        _ => "provider_error",
    }
}

/// The message that accompanies a provider's own error code, if any.
pub fn message(body: &Value) -> Option<&str> {
    ["/base_resp/status_msg", "/error/message", "/msg", "/message"]
        .into_iter()
        .find_map(|p| body.pointer(p).and_then(Value::as_str))
}

/// MiniMax rows that describe the chat plan. Known names first; otherwise
/// the first `MiniMax-M*` row with a positive interval allowance, then a
/// general/chat/text row.
pub fn minimax_rows(rows: &[Value]) -> Vec<&Value> {
    let name = |r: &Value| {
        r["model_name"]
            .as_str()
            .or_else(|| r["model"].as_str())
            .unwrap_or_default()
            .to_owned()
    };
    let known: Vec<&Value> = rows
        .iter()
        .filter(|r| matches!(name(r).as_str(), "general" | "MiniMax-M3.1-Flash"))
        .collect();
    if !known.is_empty() {
        return known;
    }
    let chat = rows.iter().find(|r| {
        name(r).to_ascii_lowercase().starts_with("minimax-m")
            && r["current_interval_total_count"]
                .as_f64()
                .is_some_and(|n| n > 0.)
    });
    chat.or_else(|| {
        rows.iter()
            .find(|r| matches!(name(r).to_ascii_lowercase().as_str(), "chat" | "text"))
    })
    .into_iter()
    .collect()
}

/// MiniMax marks a plan without a weekly cap with weekly status 3.
pub fn minimax_weekly_applies(row: &Value) -> bool {
    row["current_weekly_status"].as_i64() != Some(3)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn envelope_codes_name_their_reason() {
        for (provider, code, msg, want) in [
            ("glm", Some("500"), Some("当前用户不存在coding plan"), "no_active_plan"),
            ("glm", Some("1002"), None, "auth"),
            ("glm", Some("500"), Some("internal"), "provider_error"),
            ("minimax", Some("1004"), Some("cookie is missing, log in again"), "auth"),
            ("minimax", Some("2049"), Some("invalid api key"), "auth"),
            ("minimax", Some("1008"), Some("insufficient balance"), "insufficient_balance"),
            ("minimax", Some("1002"), None, "rate_limited"),
            ("minimax", Some("9999"), None, "provider_error"),
            ("codex", Some("x"), Some("Invalid token"), "auth"),
        ] {
            assert_eq!(classify(provider, code, msg), want, "{provider} {code:?} {msg:?}");
        }
    }

    #[test]
    fn message_reads_each_envelope_shape() {
        assert_eq!(message(&json!({"base_resp":{"status_msg":"a"}})), Some("a"));
        assert_eq!(message(&json!({"msg":"b","success":false})), Some("b"));
        assert_eq!(message(&json!({"error":{"message":"c"}})), Some("c"));
        assert_eq!(message(&json!({})), None);
    }

    #[test]
    fn minimax_rows_prefer_known_then_chat_models() {
        let known = json!([{"model_name":"speech"},{"model_name":"general"}]);
        assert_eq!(minimax_rows(known.as_array().unwrap())[0]["model_name"], "general");
        let m = json!([{"model_name":"MiniMax-M4","current_interval_total_count":0},
                       {"model_name":"MiniMax-M4.1","current_interval_total_count":1500},
                       {"model_name":"chat"}]);
        let picked = minimax_rows(m.as_array().unwrap());
        assert_eq!((picked.len(), picked[0]["model_name"].as_str()), (1, Some("MiniMax-M4.1")));
        let chat = json!([{"model_name":"video"},{"model_name":"Chat"}]);
        assert_eq!(minimax_rows(chat.as_array().unwrap())[0]["model_name"], "Chat");
        assert!(minimax_rows(json!([{"model_name":"video"}]).as_array().unwrap()).is_empty());
    }

    #[test]
    fn weekly_status_three_has_no_weekly_cap() {
        assert!(!minimax_weekly_applies(&json!({"current_weekly_status":3})));
        assert!(minimax_weekly_applies(&json!({"current_weekly_status":1})));
        assert!(minimax_weekly_applies(&json!({})));
    }
}
