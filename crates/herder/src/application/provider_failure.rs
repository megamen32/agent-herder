//! Project a provider's terminal error without retaining arbitrary payloads or headers.
use regex::Regex;
use serde_json::{Value, json};
use std::sync::LazyLock;

static HTTP: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:HTTP(?:/\d(?:\.\d)?)?|status(?: code)?)[: =]+(\d{3})\b|^\s*(\d{3})\b")
        .unwrap()
});
static MODEL: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)\b(?:gpt|glm|claude|minimax|o[134]|gemini|llama|mistral)[-./][a-z0-9][\w.-]*")
        .unwrap()
});
static PRIVATE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r#"(?ix)
    https?://\S+ | (?:bearer|basic)\s+\S+ |
    ["']?(?:authorization|proxy-authorization|cookie|set-cookie|password|secret|credential|(?:x-)?api[-_\s]?key|(?:access[-_]?|refresh[-_]?)?token)["']?(?:\s*[:=]\s*|\s+(?:provided|is|was)\b).*$ |
    \b(?:sk-|gh[pousr]_|github_pat_|AKIA|eyJ)[a-z0-9._/+\-=]+ |
    \b[a-z0-9_+/=-]{24,}\b
"#).unwrap()
});
static CLASS: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"^[a-zA-Z][a-zA-Z0-9_]{0,47}$").unwrap());

#[derive(Clone, Copy, Debug, serde::Serialize)]
#[serde(rename_all = "snake_case")]
enum Cause {
    QuotaExhausted,
    ModelCapacity,
    ModelUnavailable,
    ProviderUnreachable,
    Auth,
    NoAnswer,
    Other,
}

pub fn describe(error: &Value) -> Value {
    let info = error
        .get("codex_error_info")
        .or_else(|| error.get("codexErrorInfo"));
    let tagged = info
        .and_then(Value::as_object)
        .and_then(|obj| obj.iter().next());
    let class = tagged
        .map(|(k, _)| k.as_str())
        .or_else(|| info.and_then(Value::as_str))
        .or_else(|| {
            ["type", "code", "name"]
                .iter()
                .find_map(|k| error[*k].as_str())
        });
    let details = tagged.map(|(_, v)| v).unwrap_or(error);
    let message = error
        .as_str()
        .or_else(|| error["message"].as_str())
        .or_else(|| error["data"]["message"].as_str())
        .unwrap_or("");
    let line = message.lines().next().unwrap_or("").trim();
    let status = [
        "http_status_code",
        "httpStatusCode",
        "status_code",
        "status",
        "statusCode",
    ]
    .iter()
    .find_map(|k| details[*k].as_u64().or_else(|| error[*k].as_u64()))
    .or_else(|| {
        HTTP.captures(line)
            .and_then(|c| c.get(1).or_else(|| c.get(2)))
            .and_then(|m| m.as_str().parse().ok())
    });
    let evidence = format!("{} {}", class.unwrap_or(""), line).to_ascii_lowercase();
    let cause = match status {
        Some(401 | 403) => Cause::Auth,
        Some(429) => Cause::QuotaExhausted,
        Some(503)
            if MODEL.is_match(line)
                || details["model"].is_string()
                || error["model"].is_string() =>
        {
            Cause::ModelUnavailable
        }
        Some(502) => Cause::ProviderUnreachable,
        _ if evidence.contains("serveroverloaded")
            || evidence.contains("selected model is at capacity") =>
        {
            Cause::ModelCapacity
        }
        _ if matches!(
            class,
            Some("usage_limit" | "UsageLimitReached" | "UsageLimitExceeded")
        ) || details["limit_reached"] == true
            || error["limit_reached"] == true
            || [
                "usage_limit_reached",
                "usage limit reached",
                "usage limit exceeded",
                "usage_limit_exceeded",
                "quota_exhausted",
                "insufficient_quota",
                "usagelimitexceeded",
                "limit exhausted",
            ]
            .iter()
            .any(|s| evidence.contains(s)) =>
        {
            Cause::QuotaExhausted
        }
        _ if [
            "connection refused",
            "connection reset",
            "connect error",
            "dns error",
            "econnrefused",
            "enotfound",
            "failed to connect",
        ]
        .iter()
        .any(|s| evidence.contains(s)) =>
        {
            Cause::ProviderUnreachable
        }
        _ if ["unauthorized", "authentication failed", "invalid_api_key"]
            .iter()
            .any(|s| evidence.contains(s)) =>
        {
            Cause::Auth
        }
        _ if class == Some("no_answer") => Cause::NoAnswer,
        _ => Cause::Other,
    };
    let safe = PRIVATE.replace_all(line, "[redacted]");
    let safe: String = safe.chars().filter(|c| !c.is_control()).collect();
    let class = class.filter(|c| CLASS.is_match(c) && !PRIVATE.is_match(c));
    json!({"class":class,"cause":cause,"httpStatus":status,"message":super::scoped_stop::watchlist::excerpt(&safe,256)})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn terminal_failure_evidence() {
        for (error, expected) in [
            (
                json!({"codex_error_info":{"http_connection_failed":{"http_status_code":503}},"message":"503 Service Unavailable: gpt-6.1-terra failed (unavailable). Provider fallback is off globally"}),
                "model_unavailable",
            ),
            (json!("HTTP 429 usage limit reached"), "quota_exhausted"),
            (json!({"limit_reached":true}), "quota_exhausted"),
            (json!({"code":"UNKNOWN_ERROR","message":"[1310][Weekly/Monthly Limit Exhausted. Your limit will reset at 2026-10-24 02:06:22]"}), "quota_exhausted"),
            (json!("Context limit exceeded"), "other"),
            (json!("HTTP 502 bad gateway"), "provider_unreachable"),
            (json!("connection refused"), "provider_unreachable"),
            (json!({"codex_error_info":"usage_limit"}), "quota_exhausted"),
            (json!("HTTP 401 unauthorized"), "auth"),
            (json!("provider_unavailable"), "other"),
            (json!("request id 429"), "other"),
            (json!("503 Service Unavailable"), "other"),
        ] {
            assert_eq!(describe(&error)["cause"], expected);
        }
    }
    #[test]
    fn only_redacted_first_line_is_exposed() {
        let value = describe(
            &json!({"message":"HTTP 401 Bearer pretend-secret at https://host/?key=more api_key=another\nprivate detail"}),
        );
        let msg = value["message"].as_str().unwrap();
        assert!(msg.contains("401"));
        for fragment in ["pretend", "host", "another", "private", "more"] {
            assert!(!msg.contains(fragment));
        }
    }
}
