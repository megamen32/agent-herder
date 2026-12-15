//! Account telemetry from the same three read-only endpoints as the TypeScript quota lens.
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use reqwest::{Client, redirect::Policy};
use serde_json::{Value, json};
use std::{
    env, fs,
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// One provider read must not stall the whole lens. Measured from this host:
/// the TLS handshake to chatgpt.com alone takes 0.4-1.8 s and the usage
/// response arrives in 1.5-3.4 s, so a shorter budget drops healthy reads.
const READ_BUDGET: Duration = Duration::from_millis(4000);

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Glm,
    MiniMax,
    Codex,
}

pub fn model_provider(model: &str) -> Option<Provider> {
    let model = model.to_ascii_lowercase();
    if model.starts_with("codex/") || model.starts_with("gpt-") {
        return Some(Provider::Codex);
    }
    let route = model
        .strip_prefix("account:")
        .or_else(|| model.strip_prefix("omniroute/"))
        .unwrap_or(&model);
    match route.split_once('/')?.0 {
        "glm" | "zai" | "z-ai" | "zai-individual-coding-plan" | "zai-coding-plan" => {
            Some(Provider::Glm)
        }
        "minimax-coding-plan" => Some(Provider::MiniMax),
        _ => None,
    }
}

pub fn adapter(provider: &str, base_url: Option<&str>) -> &'static str {
    let host = base_url
        .and_then(|s| reqwest::Url::parse(s).ok())
        .and_then(|u| u.host_str().map(str::to_owned))
        .unwrap_or_default();
    if host.split('.').any(|p| p == "ocx" || p == "opencodex") {
        return "ocx";
    }
    if host.split('.').any(|p| p == "omniroute") {
        return "omniroute";
    }
    match provider.to_ascii_lowercase().as_str() {
        "ocx" | "opencodex" => "ocx",
        "omniroute" => "omniroute",
        "openai" | "codex"
            if base_url.is_none() || matches!(host.as_str(), "api.openai.com" | "chatgpt.com") =>
        {
            "codex"
        }
        "zai" | "glm" | "z-ai" => "glm",
        "minimax" | "minimax-coding-plan" => "minimax",
        _ => "unknown",
    }
}

pub enum Source {
    Router(&'static str),
    Plan(&'static str),
    Unknown,
}

pub fn source(provider: &str, base_url: Option<&str>) -> (&'static str, Source) {
    let kind = adapter(provider, base_url);
    let source = match kind {
        "ocx" | "omniroute" => Source::Router(kind),
        "unknown" => Source::Unknown,
        _ => Source::Plan(kind),
    };
    (kind, source)
}

pub fn exhausted(kind: &str, result: &Value) -> bool {
    result["state"] == "reported"
        && result["limit_reached"] == true
        && (kind != "codex" || result["allowed"] == false)
}

fn unknown(provider: &str) -> Value {
    json!({"provider":provider,"state":"unknown","error_class":"quota_fields_missing","used_percent":null,"reset_at":null,"limit_reached":null,"allowed":null,"windows":[]})
}
fn pct(v: &Value) -> Option<f64> {
    v.as_f64().filter(|p| (0.0..=100.0).contains(p))
}
fn window(kind: &str, used: Option<f64>, reset: Option<i64>) -> Value {
    json!({"window":kind,"used_percent":used,"reset_at":reset})
}
fn normalize(provider: &str, status: u16, body: &Value, now_ms: i64) -> Value {
    let mut result = unknown(provider);
    let data = body.get("data").unwrap_or(body);
    let code = body
        .pointer("/error/code")
        .or_else(|| body.pointer("/base_resp/status_code"))
        .or_else(|| data.get("code"))
        .or_else(|| body.get("code"));
    let code = code.map(|v| {
        v.as_str()
            .map(str::to_owned)
            .unwrap_or_else(|| v.to_string())
    });
    if provider == "minimax"
        && !matches!(status, 401 | 403)
        && matches!(code.as_deref(), Some("2056" | "4292056"))
    {
        result["error_class"] = Value::Null;
        result["state"] = json!("reported");
        result["limit_reached"] = json!(true);
        return result;
    }
    if status == 401 || status == 403 {
        return unavailable(provider, "auth");
    }
    if !(200..300).contains(&status) {
        return unavailable(provider, "provider_http_error");
    }
    if code
        .as_deref()
        .is_some_and(|c| c != "0" && !(provider == "glm" && c == "200"))
    {
        return result;
    }
    let mut windows = Vec::new();
    let mut limited = false;
    let mut complete = true;
    let mut allowed = None;
    match provider {
        "codex" => {
            let rl = &body["rate_limit"];
            allowed = rl["allowed"].as_bool();
            for key in ["primary_window", "secondary_window"] {
                if let Some(w) = rl[key].as_object() {
                    let used = w.get("used_percent").and_then(pct);
                    limited |= used == Some(100.);
                    complete &= used.is_some();
                    let mut observed = window(key, used, w.get("reset_at").and_then(Value::as_i64));
                    observed["limit_window_seconds"] =
                        json!(w.get("limit_window_seconds").and_then(Value::as_u64));
                    observed["reset_after_seconds"] =
                        json!(w.get("reset_after_seconds").and_then(Value::as_u64));
                    windows.push(observed);
                }
            }
            limited |= rl["limit_reached"] == true;
            complete &= allowed != Some(false);
            result["limit_reached"] = json!(rl["limit_reached"].as_bool());
        }
        "glm" => {
            for row in data["limits"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|r| matches!(r["type"].as_str(), Some("CREDIT_LIMIT" | "TOKENS_LIMIT")))
            {
                let used = pct(&row["percentage"]);
                let remaining =
                    ["remaining", "remaining_quota", "quota_remaining"].map(|k| row[k].as_f64());
                limited |= remaining.iter().flatten().any(|v| *v <= 0.)
                    || row["percentage"].as_f64().is_some_and(|v| v >= 100.);
                complete &= used.is_some() || remaining.iter().any(Option::is_some);
                let mut observed = window(
                    row["type"].as_str().unwrap(),
                    used,
                    row["nextResetTime"].as_i64().map(|ms| ms / 1000),
                );
                observed["remaining"] = json!(remaining.into_iter().flatten().next());
                for key in ["number", "currentValue", "usage"] {
                    if row[key].is_number() {
                        observed[key] = row[key].clone();
                    }
                }
                windows.push(observed);
            }
        }
        "minimax" => {
            for row in data["model_remains"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|r| {
                    matches!(
                        r["model_name"].as_str(),
                        Some("general" | "MiniMax-M3.1-Flash")
                    ) || r["model"] == "MiniMax-M3.1-Flash"
                })
            {
                for (kind, remaining, deadline) in [
                    ("interval", "current_interval_remaining_percent", "end_time"),
                    (
                        "weekly",
                        "current_weekly_remaining_percent",
                        "weekly_end_time",
                    ),
                ] {
                    let rem = pct(&row[remaining]);
                    let reset = row[deadline].as_i64();
                    complete &= rem.is_some() && reset.is_none_or(|ms| ms > now_ms);
                    limited |= rem == Some(0.);
                    let mut observed =
                        window(kind, rem.map(|p| 100. - p), reset.map(|ms| ms / 1000));
                    for suffix in ["total_count", "usage_count"] {
                        let field = format!("current_{kind}_{suffix}");
                        if let Some(value) = row[&field].as_u64() {
                            observed[&field] = json!(value);
                        }
                    }
                    observed["model"] = json!(if row["model_name"] == "general" {
                        "general"
                    } else {
                        "MiniMax-M3.1-Flash"
                    });
                    windows.push(observed);
                }
            }
        }
        _ => return result,
    }
    let reported = limited || (complete && !windows.is_empty());
    if reported {
        result["error_class"] = Value::Null;
        result["state"] = json!("reported");
        if limited || provider != "codex" {
            result["limit_reached"] = json!(limited);
        }
        // Codex primary is the short window displayed by the TS quota lens.
        if let Some(w) = windows
            .iter()
            .find(|w| provider != "codex" || w["window"] == "primary_window")
        {
            result["used_percent"] = w["used_percent"].clone();
            result["reset_at"] = w["reset_at"].clone();
        }
    }
    result["allowed"] = json!(allowed);
    result["windows"] = json!(windows);
    result
}
fn unavailable(provider: &str, reason: &str) -> Value {
    let mut row = unknown(provider);
    row["error_class"] = json!(reason);
    row
}
fn setting(name: &str) -> Option<String> {
    env::var(name).ok().filter(|s| !s.trim().is_empty())
}
// Quota display must not stall on a FIFO, device or unbounded credential file.
fn credential_file(path: &std::path::Path) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(libc::O_NONBLOCK);
    }
    let file = opts.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > 128 * 1024 {
        return None;
    }
    let mut bytes = Vec::new();
    file.take(128 * 1024 + 1).read_to_end(&mut bytes).ok()?;
    (bytes.len() <= 128 * 1024).then_some(bytes)
}
fn codex_credentials(home: Option<&std::path::Path>) -> Option<(String, Option<String>)> {
    let path = home
        .map(|p| p.join("auth.json"))
        .or_else(|| setting("QUOTA_LENS_CODEX_AUTH").map(PathBuf::from))
        .or_else(|| Some(PathBuf::from(env::var_os("HOME")?).join(".codex/auth.json")))?;
    let data: Value = serde_json::from_slice(&credential_file(&path)?).ok()?;
    let token = data.pointer("/tokens/access_token")?.as_str()?.to_owned();
    let account = data
        .pointer("/tokens/account_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            let decoded = URL_SAFE_NO_PAD.decode(token.split('.').nth(1)?).ok()?;
            let claims: Value = serde_json::from_slice(&decoded).ok()?;
            claims["https://api.openai.com/auth"]["chatgpt_account_id"]
                .as_str()
                .map(str::to_owned)
        });
    Some((token, account))
}
async fn fetch(
    client: &Client,
    provider: &str,
    endpoint: &str,
    credentials: Option<(String, Option<String>)>,
    now: i64,
) -> Value {
    let Some((token, account)) = credentials else {
        return unavailable(provider, "credential_unavailable");
    };
    let mut request = client.get(endpoint).header("Accept", "application/json");
    request = if provider == "glm" {
        request
            .header("Authorization", token.trim())
            .header("Accept-Language", "en-US,en")
    } else {
        request.bearer_auth(token.trim())
    };
    if let Some(account) = account {
        request = request.header("chatgpt-account-id", account)
    }
    let mut response = match request.send().await {
        Ok(r) => r,
        Err(e) => {
            return unavailable(
                provider,
                if e.is_timeout() {
                    "timeout"
                } else {
                    "provider_unreachable"
                },
            );
        }
    };
    let status = response.status().as_u16();
    let mut bytes = Vec::new();
    loop {
        match response.chunk().await {
            Ok(Some(chunk)) if bytes.len() + chunk.len() <= 256 * 1024 => {
                bytes.extend_from_slice(&chunk)
            }
            Ok(None) => break,
            _ => return unknown(provider),
        }
    }
    serde_json::from_slice(&bytes)
        .map(|body| normalize(provider, status, &body, now))
        .unwrap_or_else(|_| unparsed(provider, status))
}
/// A body that is not JSON (an edge block answers 403 with an HTML page):
/// the HTTP status is still a fact and must not degrade into "fields missing".
fn unparsed(provider: &str, status: u16) -> Value {
    if status == 401 || status == 403 {
        unavailable(provider, "auth")
    } else if !(200..300).contains(&status) {
        unavailable(provider, "provider_http_error")
    } else {
        unknown(provider)
    }
}
pub async fn read_provider(provider: &str, home: Option<&std::path::Path>) -> Value {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    // Measured: the TLS handshake alone costs 0.4-1.8 s and the usage response
    // arrives within 3.4 s, so 900 ms cut off a healthy provider read.
    let Ok(client) = Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_millis(3500))
        .user_agent("agent-herder-quota-lens/1.0")
        .build()
    else {
        return unavailable(provider, "adapter_error");
    };
    let (endpoint, credentials) = match provider {
        "glm" => (
            "https://api.z.ai/api/monitor/usage/quota/limit",
            ["ANTHROPIC_AUTH_TOKEN", "ZAI_API_KEY", "GLM_API_KEY"]
                .into_iter()
                .find_map(setting)
                .or_else(|| {
                    String::from_utf8(credential_file(std::path::Path::new(&setting(
                        "AGENT_HERDER_GLM_TOKEN_FILE",
                    )?))?)
                    .ok()
                })
                .filter(|t| !t.trim().is_empty())
                .map(|t| (t, None)),
        ),
        "minimax" => (
            "https://www.minimax.io/v1/token_plan/remains",
            setting("MINIMAX_API_KEY").map(|t| (t, None)),
        ),
        "codex" => (
            "https://chatgpt.com/backend-api/wham/usage",
            codex_credentials(home),
        ),
        _ => return unavailable(provider, "unsupported_provider"),
    };
    let mut result = fetch(&client, provider, endpoint, credentials, now).await;
    result["call_count_exhausted"] = json!(exhausted(provider, &result));
    result
}
/// One lens reading is reused for ten seconds, like an interface snapshot, so
/// a slow provider is not paid for by every `discover` and `watch status`.
pub async fn read() -> Value {
    use std::sync::{Arc, LazyLock, Mutex};
    type Slot = (std::time::Instant, Arc<tokio::sync::OnceCell<Value>>);
    static RECENT: LazyLock<Mutex<Option<Slot>>> = LazyLock::new(|| Mutex::new(None));
    let slot = {
        let mut recent = RECENT.lock().unwrap_or_else(|e| e.into_inner());
        let fresh = recent
            .as_ref()
            .is_some_and(|(created, _)| created.elapsed() < Duration::from_secs(10));
        if !fresh {
            *recent = Some((std::time::Instant::now(), Arc::default()));
        }
        recent.as_ref().map(|(_, slot)| slot.clone()).unwrap()
    };
    slot.get_or_init(read_uncached).await.clone()
}
async fn read_uncached() -> Value {
    use crate::application::interface_quota::bounded_with;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    // Every reader runs in parallel under its own bounded budget, so a slow or
    // unreachable provider answers with a named reason instead of stalling.
    let one = |provider: &'static str| async move {
        bounded_with(READ_BUDGET, move || async move {
            Ok(read_provider(provider, None).await)
        })
        .await
        .unwrap_or_else(|reason| unavailable(provider, reason))
    };
    let ocx = || async move {
        bounded_with(READ_BUDGET, move || async move {
            Ok(crate::application::router_quota::ocx_capacity().await)
        })
        .await
        .unwrap_or_else(|reason| {
            json!({"provider":"opencodex","state":"unknown","error_class":reason,"model_windows":"unavailable","windows":[]})
        })
    };
    let (glm, minimax, codex, opencodex) =
        tokio::join!(one("glm"), one("minimax"), one("codex"), ocx());
    // `providers` keeps its published three-plan contract; the account-pool
    // facts are a sibling field.
    json!({"checkedAt":chrono::DateTime::from_timestamp_millis(now).map(|t|t.to_rfc3339()),"providers":[glm,minimax,codex],"opencodex":opencodex})
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn routing_and_exhaustion_are_provider_specific() {
        for (provider, url, expected) in [
            ("codex", None, "codex"),
            ("openai", Some("https://other.example"), "unknown"),
            ("zai", None, "glm"),
            ("minimax", None, "minimax"),
        ] {
            assert_eq!(adapter(provider, url), expected);
        }
        let v = json!({"state":"reported","limit_reached":true,"allowed":true});
        assert!(!exhausted("codex", &v));
        assert!(exhausted("glm", &v));
    }
    #[test]
    fn quota_windows_follow_official_fields() {
        let c = normalize(
            "codex",
            200,
            &json!({"rate_limit":{"primary_window":{"used_percent":3,"reset_at":123},"secondary_window":{"used_percent":45},"allowed":true,"limit_reached":false}}),
            0,
        );
        assert_eq!(c["used_percent"], 3.);
        assert_eq!(c["reset_at"], 123);
        assert_eq!(c["limit_reached"], false);
        assert_eq!(c["windows"][1]["used_percent"], 45.);
        let g = normalize(
            "glm",
            200,
            &json!({"data":{"limits":[{"type":"TOKENS_LIMIT","percentage":100,"nextResetTime":123000}]}}),
            0,
        );
        assert_eq!(g["limit_reached"], true);
        assert_eq!(g["reset_at"], 123);
        let m = normalize(
            "minimax",
            200,
            &json!({"model_remains":[{"model_name":"general","current_interval_remaining_percent":54,"current_weekly_remaining_percent":0}]}),
            0,
        );
        assert_eq!(m["used_percent"], 46.);
        assert_eq!(m["limit_reached"], true);
    }
    #[test]
    fn absent_or_stale_telemetry_cannot_establish_allowance() {
        for (provider, status, body) in [
            ("glm", 200, json!({"limits":[]})),
            ("minimax", 401, json!({"code":2056})),
            (
                "minimax",
                200,
                json!({"model_remains":[{"model_name":"general","end_time":1,"current_interval_remaining_percent":40,"current_weekly_remaining_percent":20}]}),
            ),
            ("codex", 503, json!({})),
            ("codex", 200, json!({"rate_limit":{"allowed":true}})),
        ] {
            let result = normalize(provider, status, &body, 1000);
            assert_eq!(result["state"], "unknown");
            assert!(result["used_percent"].is_null());
        }
    }
    #[test]
    fn non_json_body_keeps_the_http_status_as_the_reason() {
        // An edge block answers 403 with an HTML page, not with quota fields.
        assert_eq!(unparsed("codex", 403)["error_class"], "auth");
        assert_eq!(unparsed("codex", 401)["error_class"], "auth");
        assert_eq!(unparsed("glm", 503)["error_class"], "provider_http_error");
        assert_eq!(
            unparsed("minimax", 429)["error_class"],
            "provider_http_error"
        );
        // A 2xx whose body is not JSON really is missing quota fields.
        assert_eq!(
            unparsed("codex", 200)["error_class"],
            "quota_fields_missing"
        );
        for status in [403, 503, 200] {
            let result = unparsed("codex", status);
            assert_eq!(result["state"], "unknown");
            assert!(result["used_percent"].is_null());
        }
    }
}
