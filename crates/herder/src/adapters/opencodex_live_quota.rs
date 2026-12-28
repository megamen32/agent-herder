//! Read the existing OpenCodex management API, without exposing its credential.
use crate::application::plan_accounts::is_insufficient_balance;
use chrono::DateTime;
use reqwest::{Client, redirect::Policy};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashSet},
    io::Read,
    time::Duration,
};

fn timestamp(value: &Value) -> Option<i64> {
    DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()
        .map(|v| v.timestamp_millis())
}

fn auth_error(body: &Value) -> &'static str {
    if body["error"] == "Hub relay credential unavailable" {
        "hub_relay_credential_unavailable"
    } else {
        "management_auth_unavailable"
    }
}

fn window_stock(window: &Value) -> Option<(&str, f64)> {
    let unit = window["unit"].as_str().unwrap_or("");
    if matches!(unit, "requests" | "tokens")
        && let (Some(used), Some(limit)) = (window["used"].as_f64(), window["limit"].as_f64())
        && used.is_finite()
        && limit.is_finite()
        && used >= 0.0
        && limit >= 0.0
    {
        return Some((unit, (limit - used).max(0.0)));
    }
    window["usedPercent"]
        .as_f64()
        .filter(|p| (0.0..=100.0).contains(p))
        .map(|p| ("percent", 100.0 - p))
}

fn account_failure(state: &str) -> Option<&'static str> {
    match state {
        "available" => None,
        "reauth" => Some("auth"),
        "paused" => Some("account_paused"),
        "exhausted" => Some("quota_exhausted"),
        status if is_insufficient_balance(Some(status)) => Some("insufficient_balance"),
        _ => Some("account_unavailable"),
    }
}

fn parse_pool(body: &Value, now: i64) -> Option<Value> {
    if body["schema"] != "ocx.quota-pool/1" {
        return None;
    }
    let provider = body["providers"]
        .as_array()?
        .iter()
        .find(|p| p["provider"] == "openai")?;
    let mut rows = Vec::new();
    let accounts = provider["accounts"].as_array()?;
    let mut partial = accounts.len() > 128;
    for account in accounts.iter().take(128) {
        let Some(id) = account["accountRef"].as_str() else {
            partial = true;
            continue;
        };
        let mut windows = Vec::new();
        let account_windows = account["windows"].as_array();
        if account_windows.is_none_or(|values| values.len() > 32) {
            partial = true;
        }
        for window in account_windows.into_iter().flatten().take(32) {
            let Some((unit, remaining)) = window_stock(window) else {
                continue;
            };
            let used = window["usedPercent"]
                .as_f64()
                .filter(|p| (0.0..=100.0).contains(p));
            let Some(observed) = timestamp(&window["observedAt"]) else {
                continue;
            };
            let age = now
                .checked_sub(observed)
                .filter(|n| *n >= 0)
                .map(|n| n / 1000);
            let reset = timestamp(&window["resetsAt"]);
            let stale = age.is_none_or(|n| n > 300) || reset.is_some_and(|r| r <= now);
            windows.push(json!({"window":window["id"],"used_percent":used,"remaining_percent":used.map(|p| 100.0-p),
                "remaining":remaining,"unit":unit,
                "remaining_per_hour":crate::application::plan_accounts::remaining_percent_per_hour(remaining, reset, now),
                "remaining_percent_per_hour":used.and_then(|p| crate::application::plan_accounts::remaining_percent_per_hour(100.0-p, reset, now)),
                "limit_reached":window["exhausted"] == true || remaining <= 0.0,
                "reset_at":reset.map(|n| n / 1000),"age_seconds":age,"state":if stale {"stale"} else {"reported"}}));
        }
        let state = if windows.iter().any(|w| w["state"] == "reported") {
            "reported"
        } else if windows.is_empty() {
            "unknown"
        } else {
            "stale"
        };
        let age = windows
            .iter()
            .filter_map(|window| window["age_seconds"].as_i64())
            .min();
        rows.push(json!({"backend_id":crate::application::router_quota::backend_id("ocx",id),
            "age_seconds":age,
            "eligible":account["state"] == "available" && !windows.iter().any(|w| w["state"] == "reported" && w["limit_reached"] == true),
            "state":state,"error_class":account_failure(account["state"].as_str().unwrap_or("unknown")).or(if state == "stale" {Some("stale_snapshot")} else if state == "unknown" {Some("window_unavailable")} else {None}),"windows":windows}));
    }
    let blocked: HashSet<String> = rows
        .iter()
        .filter(|r| r["eligible"] != true)
        .filter_map(|r| r["backend_id"].as_str().map(str::to_owned))
        .collect();
    // Balance-blocked accounts retain their fresh window observations, but
    // none of them represents usable pool stock or a headline observation.
    let summary_rows: Vec<_> = rows
        .iter()
        .filter(|row| !is_insufficient_balance(row["error_class"].as_str()))
        .collect();
    let mut groups: BTreeMap<(String, String), Vec<(String, f64)>> = BTreeMap::new();
    for row in &summary_rows {
        let Some(id) = row["backend_id"].as_str() else {
            continue;
        };
        for window in row["windows"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|w| w["state"] == "reported")
        {
            if let (Some(name), Some(unit), Some(remaining)) = (
                window["window"].as_str(),
                window["unit"].as_str(),
                window["remaining"].as_f64(),
            ) {
                groups
                    .entry((name.to_owned(), unit.to_owned()))
                    .or_default()
                    .push((id.to_owned(), remaining));
            }
        }
    }
    let windows: Vec<Value> = groups
        .iter()
        .map(|((name, unit), used)| {
            json!({"window":name,"unit":unit,
        "remaining_sum":crate::application::plan_accounts::remaining_sum(used),
        "remaining_sum_percent":if unit == "percent" {Some(crate::application::plan_accounts::remaining_sum(used))} else {None},"partial":used.len() < rows.len() || partial,
        "best_backend_id":crate::application::plan_accounts::best_account(used, &blocked)})
        })
        .collect();
    let state = if summary_rows.iter().any(|r| r["state"] == "reported") {
        "reported"
    } else if summary_rows.iter().any(|r| r["state"] == "stale") {
        "stale"
    } else {
        "unknown"
    };
    let headline = summary_rows
        .iter()
        .flat_map(|r| r["windows"].as_array().into_iter().flatten())
        .filter(|window| window["state"] == "reported")
        .filter_map(|window| {
            window["used_percent"]
                .as_f64()
                .map(|p| (p, window["reset_at"].as_i64()))
        })
        .max_by(|a, b| a.0.total_cmp(&b.0));
    let error_class = if state != "unknown" {
        None
    } else if !partial && !rows.is_empty() && summary_rows.is_empty() {
        Some("insufficient_balance")
    } else {
        Some("no_fresh_account_snapshot")
    };
    Some(
        json!({"provider":"opencodex","source":"opencodex_api","state":state,"accounts":rows,
        "model_membership":"unreported","model_windows":"unavailable","windows":windows,
        "inventory_partial":partial,
        "used_percent":headline.map(|h| h.0),"reset_at":headline.and_then(|h| h.1),"limit_reached":null,"allowed":null,
        "error_class":error_class}),
    )
}

pub(super) fn read_small(path: &std::path::Path, limit: u64) -> Option<String> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    let file = options.open(path).ok()?;
    let meta = file.metadata().ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    let mut text = String::new();
    file.take(limit + 1).read_to_string(&mut text).ok()?;
    (text.len() as u64 <= limit).then_some(text)
}

pub(super) async fn response_json(mut response: reqwest::Response) -> Result<Value, &'static str> {
    const LIMIT: usize = 4 * 1024 * 1024;
    if response.content_length().is_some_and(|n| n > LIMIT as u64) {
        return Err("invalid_router_response");
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| "provider_unreachable")? {
        if bytes.len().saturating_add(chunk.len()) > LIMIT {
            return Err("invalid_router_response");
        }
        bytes.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&bytes).map_err(|_| "invalid_router_response")
}

pub async fn read() -> Result<Value, &'static str> {
    let config_path =
        crate::application::router_quota::path("OPENCODEX_HOME", ".opencodex", "config.json")
            .ok_or("router_cache_unavailable")?;
    let config: Value = serde_json::from_str(
        &read_small(&config_path, 4 * 1024 * 1024).ok_or("router_config_unavailable")?,
    )
    .map_err(|_| "router_config_unavailable")?;
    let port = config["port"]
        .as_u64()
        .filter(|p| (1..=65535).contains(p))
        .ok_or("router_config_unavailable")?;
    let token_path = config_path.with_file_name("admin-api-token");
    let token = std::env::var("OPENCODEX_ADMIN_AUTH_TOKEN")
        .ok()
        .filter(|value| !value.trim().is_empty() && value.len() <= 512)
        .or_else(|| read_small(&token_path, 512))
        .ok_or("management_credential_unavailable")?;
    let token = token.trim();
    if !token.starts_with("ocx_admin_")
        || !token
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || c == b'_' || c == b'-')
    {
        return Err("management_credential_unavailable");
    }
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_millis(2500))
        .build()
        .map_err(|_| "adapter_error")?;
    let response = client
        .get(format!("http://127.0.0.1:{port}/api/quota-pool"))
        .bearer_auth(token)
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                "timeout"
            } else {
                "provider_unreachable"
            }
        })?;
    if response.status().as_u16() == 401 || response.status().as_u16() == 403 {
        let body = response_json(response).await.unwrap_or(Value::Null);
        return Err(auth_error(&body));
    }
    if !response.status().is_success() {
        return Err("provider_http_error");
    }
    let body = response_json(response).await?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    parse_pool(&body, now).ok_or("quota_fields_missing")
}

#[cfg(test)]
#[path = "opencodex_live_quota_tests.rs"]
mod tests;
