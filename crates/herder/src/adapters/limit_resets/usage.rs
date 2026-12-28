//! How much of its limits an account has used. The parsers are pure; asking the
//! Claude CLI is the only effect.
use crate::application::limit_resets::{
    Failure,
    usage::{Meter, Usage},
};
use serde_json::Value;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::process::Command;

const CLI_LIMIT: Duration = Duration::from_secs(100);

/// Pure: ChatGPT names its windows by length, not by place.
pub fn codex(body: &Value) -> Result<Usage, Failure> {
    let mut usage = Usage::default();
    for key in ["primary_window", "secondary_window"] {
        let window = &body["rate_limit"][key];
        let Some(used) = window["used_percent"].as_f64() else { continue };
        let meter = Some(Meter { used, resets_at_ms: window["reset_at"].as_i64().map(|at| at * 1000) });
        match window["limit_window_seconds"].as_i64() {
            Some(seconds) if seconds > 86_400 => usage.weekly = meter,
            _ => usage.session = meter,
        }
    }
    some(usage)
}

/// Pure: unit 3 counts hours and unit 6 weeks. An unused window has no refill
/// time.
pub fn zai(body: &Value, now: i64) -> Result<Usage, Failure> {
    let mut usage = Usage::default();
    for row in body["data"]["limits"].as_array().into_iter().flatten() {
        let Some(used) = row["percentage"].as_f64() else { continue };
        let meter = Some(Meter { used, resets_at_ms: row["nextResetTime"].as_i64().filter(|at| *at > now) });
        match (row["type"].as_str(), row["unit"].as_i64()) {
            (Some("CREDIT_LIMIT" | "TOKENS_LIMIT"), Some(3)) => usage.session = meter,
            (Some("CREDIT_LIMIT" | "TOKENS_LIMIT"), Some(6)) => usage.weekly = meter,
            _ => {}
        }
    }
    some(usage)
}

pub(in crate::adapters) fn claude_reset_ms(info: &Value) -> Option<i64> {
    info["resetsAt"].as_i64()?.checked_mul(1000)
}

/// Pure: the limits in the output of one CLI turn. A turn refused at the limit
/// names only the window it hit.
pub fn claude(output: &str) -> Result<Usage, Failure> {
    let info = output
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .rfind(|event| event["type"] == "rate_limit_event")
        .map(|event| event["rate_limit_info"].clone())
        .unwrap_or_default();
    let window = |name: &str| {
        let window = info["unifiedWindows"].get(name).unwrap_or_else(|| {
            if info["rateLimitType"] == name { &info } else { &Value::Null }
        });
        let used = window["utilization"].as_f64().map(|share| share * 100.0);
        let hit = window["status"] == "rejected" || (info["status"] == "rejected" && info["rateLimitType"] == name);
        let resets_at_ms = claude_reset_ms(window).or_else(|| claude_reset_ms(&info).filter(|_| hit));
        if hit { Some(Meter { used: 100.0, resets_at_ms }) } else { Some(Meter { used: used?, resets_at_ms }) }
    };
    some(Usage { session: window("five_hour"), weekly: window("seven_day") })
}

fn some(usage: Usage) -> Result<Usage, Failure> {
    if usage == Usage::default() { Err(Failure::new("invalid_answer")) } else { Ok(usage) }
}

/// One turn of the smallest model; its answer carries the account's limits.
pub async fn ask_claude(dir: &Path) -> Result<Usage, Failure> {
    let mut command = Command::new(super::logins::claude_cli());
    crate::child_env::strip_owner_credentials(command.as_std_mut());
    let child = command
        .args(["-p", "Reply with: ok", "--model", "haiku", "--output-format", "stream-json", "--verbose"])
        .args(["--strict-mcp-config", "--tools", "", "--no-session-persistence"])
        .current_dir(std::env::temp_dir())
        .env("CLAUDE_CONFIG_DIR", dir)
        .env_remove("ANTHROPIC_BASE_URL")
        .env_remove("ANTHROPIC_AUTH_TOKEN")
        .env_remove("ANTHROPIC_API_KEY")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    match tokio::time::timeout(CLI_LIMIT, child).await {
        Ok(Ok(output)) => claude(&String::from_utf8_lossy(&output.stdout)),
        Ok(Err(_)) => Err(Failure::new("claude_cli_unavailable")),
        Err(_) => Err(Failure::new("no_answer")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn meter(used: f64, at: Option<i64>) -> Option<Meter> {
        Some(Meter { used, resets_at_ms: at })
    }

    /// Recorded on server-100 on 25.12.2026.
    #[test]
    fn claude_cli_turn() {
        let line = json!({"type": "rate_limit_event", "rate_limit_info": {"status": "allowed", "resetsAt": 1798188000,
            "rateLimitType": "five_hour", "isUsingOverage": false, "unifiedWindows": {
                "five_hour": {"utilization": 0.25, "resetsAt": 1798188000, "status": "allowed"},
                "seven_day": {"utilization": 1, "resetsAt": 1798578000, "status": "allowed"}}}});
        let usage = claude(&format!("junk\n{line}\n{{\"type\":\"result\"}}\n")).unwrap();
        assert_eq!(usage.session, meter(25.0, Some(1_798_188_000_000)));
        assert_eq!(usage.weekly, meter(100.0, Some(1_798_578_000_000)));
        assert_eq!(claude("{}"), Err(Failure::new("invalid_answer")));
    }

    #[test]
    fn a_refused_claude_turn_means_a_used_up_limit() {
        let line = json!({"type": "rate_limit_event", "rate_limit_info": {"status": "rejected", "resetsAt": 1798578000,
            "rateLimitType": "seven_day"}});
        let usage = claude(&line.to_string()).unwrap();
        assert_eq!((usage.session, usage.weekly), (None, meter(100.0, Some(1_798_578_000_000))));
    }

    #[test]
    fn codex_windows_are_told_apart_by_length() {
        let body = json!({"rate_limit": {"allowed": true, "secondary_window": null, "primary_window":
            {"used_percent": 41, "limit_window_seconds": 604800, "reset_at": 1798322444}}});
        let usage = codex(&body).unwrap();
        assert_eq!((usage.session, usage.weekly), (None, meter(41.0, Some(1_798_322_444_000))));
    }

    #[test]
    fn zai_windows_are_told_apart_by_unit() {
        let body = json!({"data": {"limits": [
            {"type": "CREDIT_LIMIT", "unit": 3, "number": 5, "percentage": 0},
            {"type": "CREDIT_LIMIT", "unit": 6, "number": 1, "percentage": 100, "nextResetTime": 1798301816983_i64},
            {"type": "TIME_LIMIT", "unit": 5, "number": 1, "percentage": 3}]}});
        let usage = zai(&body, 0).unwrap();
        assert_eq!(usage.session, meter(0.0, None));
        assert_eq!(usage.weekly, meter(100.0, Some(1_798_301_816_983)));
        assert!(zai(&json!({"code": 1000, "success": false}), 0).is_err());
    }
}
