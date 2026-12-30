//! Account telemetry from the same three read-only endpoints as the TypeScript quota lens.
use reqwest::{Client, redirect::Policy};
use serde_json::{Value, json};
use std::{
    env, fs,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

/// One provider read must not stall the whole lens. Measured from this host:
/// the TLS handshake to chatgpt.com alone takes 0.4-1.8 s and the usage
/// response arrives in 1.5-3.4 s, so a shorter budget drops healthy reads.
pub(crate) const READ_BUDGET: Duration = Duration::from_millis(4000);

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
        "glm" | "z-ai" => "glm",
        alias if super::opencode_auth::aliases("glm").contains(&alias) => "glm",
        "minimax" | "minimax-coding-plan" => "minimax",
        _ => "unknown",
    }
}

#[derive(Debug, PartialEq, Eq)]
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
/// Z.ai names a window's length as a unit (3 hours, 6 weeks) and a count.
fn glm_window_seconds(row: &Value) -> Option<u64> {
    let unit = match row["unit"].as_u64()? {
        3 => 3600,
        6 => 604_800,
        _ => return None,
    };
    row["number"].as_u64()?.checked_mul(unit)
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
    let failed = body["success"] == false
        || code
            .as_deref()
            .is_some_and(|c| c != "0" && !(provider == "glm" && c == "200"));
    if failed {
        let reason = super::quota_envelope::classify(
            provider,
            code.as_deref(),
            super::quota_envelope::message(body),
        );
        return unavailable(provider, reason);
    }
    result["plan_type"] = ["plan_type", "level", "planName", "plan_name", "current_plan_title", "plan"]
        .into_iter().find_map(|k| data[k].as_str().or_else(||body[k].as_str()))
        .map_or(Value::Null, |name| json!(name));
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
                if let Some(seconds) = glm_window_seconds(row) {
                    observed["limit_window_seconds"] = json!(seconds);
                }
                for key in ["number", "currentValue", "usage"] {
                    if row[key].is_number() {
                        observed[key] = row[key].clone();
                    }
                }
                windows.push(observed);
            }
        }
        "minimax" => {
            let rows = data["model_remains"].as_array().map(Vec::as_slice);
            for row in super::quota_envelope::minimax_rows(rows.unwrap_or_default()) {
                for (kind, remaining, deadline) in [
                    ("interval", "current_interval_remaining_percent", "end_time"),
                    (
                        "weekly",
                        "current_weekly_remaining_percent",
                        "weekly_end_time",
                    ),
                ] {
                    if kind == "weekly" && !super::quota_envelope::minimax_weekly_applies(row) {
                        continue;
                    }
                    let rem = pct(&row[remaining]);
                    let reset = row[deadline].as_i64();
                    complete &= rem.is_some() && reset.is_none_or(|ms| ms > now_ms);
                    limited |= rem == Some(0.) && reset.is_none_or(|ms| ms > now_ms);
                    let mut observed =
                        window(kind, rem.map(|p| 100. - p), reset.map(|ms| ms / 1000));
                    for suffix in ["total_count", "usage_count"] {
                        let field = format!("current_{kind}_{suffix}");
                        if let Some(value) = row[&field].as_u64() {
                            observed[&field] = json!(value);
                        }
                    }
                    observed["model"] = row
                        .get("model_name")
                        .or_else(|| row.get("model"))
                        .cloned()
                        .unwrap_or(Value::Null);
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
pub(crate) fn credential_file(path: &std::path::Path) -> Option<Vec<u8>> {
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
pub(crate) async fn fetch(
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
pub(crate) fn client() -> Option<Client> {
    // Measured: the TLS handshake alone costs 0.4-1.8 s and the usage response
    // arrives within 3.4 s, so 900 ms cut off a healthy provider read.
    Client::builder()
        .redirect(Policy::none())
        .timeout(Duration::from_millis(3500))
        .user_agent("agent-herder-quota-lens/1.0")
        .build()
        .ok()
}

pub(crate) fn endpoint(provider: &str) -> Option<&'static str> {
    match provider {
        "glm" => Some("https://api.z.ai/api/monitor/usage/quota/limit"),
        "minimax" => Some("https://www.minimax.io/v1/token_plan/remains"),
        "codex" => Some("https://chatgpt.com/backend-api/wham/usage"),
        _ => None,
    }
}

/// The key herder itself reads a plan with: its own, else OpenCode's.
pub(super) fn own_key(provider: &str) -> Option<String> {
    match provider {
        "glm" => crate::application::plan_credentials::herder_glm_key(),
        _ => setting("MINIMAX_API_KEY").or_else(|| super::opencode_auth::read(provider, credential_file)),
    }
}

pub async fn read_provider(provider: &str, home: Option<&std::path::Path>) -> Value {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let Some(client) = client() else {
        return unavailable(provider, "adapter_error");
    };
    let credentials = match provider {
        "glm" | "minimax" => own_key(provider).map(|t| (t, None)),
        "codex" => crate::application::plan_credentials::codex_cli_entry(home)
            .map(|e| (e.token.unwrap_or_default(), e.account)),
        _ => return unavailable(provider, "unsupported_provider"),
    };
    let Some(endpoint) = endpoint(provider) else {
        return unavailable(provider, "unsupported_provider");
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
/// The Codex plan pool includes OpenCodex's ChatGPT accounts (plan_pool::read).
pub fn model_plan(model: &str) -> &'static str {
    let provider = model.split('/').next().unwrap_or_default().split("-herder-").next().unwrap_or_default();
    if matches!(provider, "claude" | "anthropic" | "opus" | "sonnet" | "haiku") || model.starts_with("claude-") {
        return "claude";
    }
    match adapter(provider, None) {
        "ocx" => "codex",
        plan => plan,
    }
}

async fn pool(provider: &'static str, budget: Duration) -> Option<Value> {
    crate::application::interface_quota::bounded_with(budget, move || async move {
        Ok(crate::application::plan_accounts::read(provider).await)
    })
    .await
    .ok()
    .flatten()
}

pub async fn read_plans(budget: Duration) -> Value {
    use crate::application::interface_quota::bounded_with;
    // Every reader runs in parallel under its own bounded budget, so a slow or
    // unreachable provider answers with a named reason instead of stalling.
    // Each reads every account the local stores hold.
    let one = |provider: &'static str| async move {
        bounded_with(budget, move || async move {
            Ok(super::plan_pool::read(provider, None).await)
        })
        .await
        .unwrap_or_else(|reason| unavailable(provider, reason))
    };
    // The router's per-account windows join each plan reading; an absent
    // router store adds nothing.
    let ((glm, glm_pool), (minimax, minimax_pool), codex, claude) = tokio::join!(
        async { tokio::join!(one("glm"), pool("glm", budget)) },
        async { tokio::join!(one("minimax"), pool("minimax", budget)) },
        one("codex"),
        pool("claude", budget),
    );
    let joined = |mut direct: Value, pool: Option<Value>, provider: &str| {
        if let (Some(rows), Some(others)) = (direct["accounts"].as_array(), pool.as_ref().and_then(|p| p["accounts"].as_array())) {
            direct["accounts"] = json!(crate::application::account_names::linked(rows, others));
        }
        let mut row = crate::application::plan_accounts::merge(direct, pool);
        row["call_count_exhausted"] = json!(exhausted(provider, &row));
        row
    };
    let glm = joined(glm, glm_pool, "glm");
    let minimax = joined(minimax, minimax_pool, "minimax");
    let mut plans = vec![glm, minimax, codex];
    plans.extend(super::claude::worker::cached_plan(claude));
    // Accounts herder cannot read itself arrive as small files (docs/limit-readings.md).
    super::limit_files::apply(&mut plans);
    Value::Array(plans)
}

async fn read_uncached() -> Value {
    use crate::application::interface_quota::bounded_with;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let ocx = || async move {
        bounded_with(READ_BUDGET, move || async move {
            Ok(crate::application::router_quota::ocx_capacity().await)
        })
        .await
        .unwrap_or_else(|reason| {
            json!({"provider":"opencodex","state":"unknown","error_class":reason,"model_windows":"unavailable","windows":[]})
        })
    };
    let openrouter = || async move {
        bounded_with(READ_BUDGET, move || async move {
            Ok(super::openrouter_credits::read().await)
        })
        .await
        .unwrap_or_else(
            |reason| json!({"provider":"openrouter","state":"unknown","error_class":reason}),
        )
    };
    let (providers, opencodex, (or_direct, or_pool, or_live)) = tokio::join!(
        read_plans(READ_BUDGET),
        ocx(),
        async {
            tokio::join!(openrouter(), pool("openrouter", READ_BUDGET), async {
                bounded_with(READ_BUDGET, || async {
                    Ok(super::omniroute_credits::read().await)
                })
                .await
                .ok()
                .flatten()
            })
        },
    );
    let mut openrouter = or_direct;
    if let Some(mut pool) = or_pool {
        openrouter["accounts"] = pool["accounts"].take();
        openrouter["windows"] = pool["windows"].take();
    }
    let openrouter = super::omniroute_credits::merge(openrouter, or_live);
    let mut providers = providers;
    crate::domain::limit_period::annotate_plans(&mut providers, now / 1000);
    // `providers` keeps its published three-plan contract; the account-pool
    // facts and the dollar-balance provider are sibling fields.
    json!({"checkedAt":chrono::DateTime::from_timestamp_millis(now).map(|t|t.to_rfc3339()),"providers":providers,"opencodex":opencodex,"openrouter":openrouter,
        "limit_resets":crate::application::limit_resets::reading()})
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
        for (provider, expected) in [
            ("ocx", Source::Router("ocx")),
            ("omniroute", Source::Router("omniroute")),
            ("codex", Source::Plan("codex")),
            ("zai", Source::Plan("glm")),
            ("minimax", Source::Plan("minimax")),
            ("other", Source::Unknown),
        ] {
            assert_eq!(source(provider, None).1, expected);
        }
    }
    #[test]
    fn quota_windows_follow_official_fields() {
        for (provider, body, expected) in [
            ("codex",json!({"plan_type":"pro"}),"pro"),
            ("glm",json!({"data":{"level":"max"}}),"max"),
            ("glm",json!({"data":{"planName":"pro"}}),"pro"),
            ("minimax",json!({"current_plan_title":"Explore"}),"Explore"),
        ] {assert_eq!(normalize(provider,200,&body,0)["plan_type"],expected);}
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
    fn glm_windows_say_how_long_they_are() {
        let body = json!({"data":{"limits":[
            {"type":"CREDIT_LIMIT","unit":3,"number":5,"percentage":17},
            {"type":"CREDIT_LIMIT","unit":6,"number":1,"percentage":43},
            {"type":"TOKENS_LIMIT","percentage":1}]}});
        let windows = normalize("glm", 200, &body, 0)["windows"].clone();
        let seconds: Vec<_> = windows.as_array().unwrap().iter().map(|w| w["limit_window_seconds"].as_u64()).collect();
        assert_eq!(seconds, [Some(18000), Some(604800), None]);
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
            (
                "minimax",
                200,
                json!({"model_remains":[{"model_name":"general","end_time":1,"current_interval_remaining_percent":0,"current_weekly_remaining_percent":20}]}),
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
    fn a_failed_envelope_names_its_reason() {
        let g = json!({"code":500,"msg":"当前用户不存在coding plan","success":false});
        assert_eq!(
            normalize("glm", 200, &g, 0)["error_class"],
            "no_active_plan"
        );
        let m = json!({"base_resp":{"status_code":1008,"status_msg":"insufficient balance"}});
        assert_eq!(
            normalize("minimax", 200, &m, 0)["error_class"],
            "insufficient_balance"
        );
        assert_eq!(normalize("minimax", 200, &m, 0)["state"], "unknown");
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
