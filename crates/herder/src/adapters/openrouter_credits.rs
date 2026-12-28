//! OpenRouter is paid by a dollar balance, not by a time window. The balance
//! comes from OpenRouter's own API with the key herder is configured with
//! (`OPENROUTER_API_KEY`, else OpenCode's `openrouter` entry); without one
//! the reading says so.
use reqwest::{Client, redirect::Policy};
use serde_json::{Value, json};
use std::time::Duration;

fn raw(v: &Value) -> Option<f64> {
    v.as_f64().filter(|n| n.is_finite())
}
/// Rounded to cents for display only; decisions use the raw amounts.
fn cents(n: f64) -> f64 {
    (n * 100.).round() / 100.
}
fn money(v: &Value) -> Option<f64> {
    raw(v).map(cents)
}

/// Pure: an account balance from `/api/v1/credits`, else the key's own
/// spending cap from `/api/v1/key`.
pub fn parse(credits: Option<&Value>, key: Option<&Value>) -> Value {
    let mut out = json!({"provider":"openrouter","source":"openrouter_api","state":"unknown",
        "error_class":"quota_fields_missing","balance_usd":null,"usage_usd":null,
        "limit_usd":null,"limit_remaining_usd":null,"limit_reached":null});
    if let Some(d) = credits.map(|b| &b["data"])
        && let (Some(total), Some(used)) = (raw(&d["total_credits"]), raw(&d["total_usage"]))
    {
        let left = total - used;
        out["balance_usd"] = json!(cents(left));
        out["usage_usd"] = json!(cents(used));
        out["limit_reached"] = json!(left <= 0.);
        out["state"] = json!("reported");
        out["error_class"] = Value::Null;
    }
    if let Some(d) = key.map(|b| &b["data"]) {
        if out["usage_usd"].is_null() {
            out["usage_usd"] = json!(money(&d["usage"]));
        }
        out["limit_usd"] = json!(money(&d["limit"]));
        out["limit_remaining_usd"] = json!(money(&d["limit_remaining"]));
        if out["state"] != "reported" && d.is_object() {
            let left = raw(&d["limit_remaining"]);
            out["state"] = json!("reported");
            out["error_class"] = Value::Null;
            // A key without a cap spends the account balance, which this key
            // may not read: the cap is then not the limit.
            out["limit_reached"] = json!(left.map(|l| l <= 0.));
        } else if raw(&d["limit"]).is_some_and(|cap| cap >= 0.0)
            && raw(&d["limit_remaining"]).is_some_and(|left| left <= 0.0)
        {
            // A positive account balance cannot make a separately confirmed
            // exhausted spending cap usable. Use raw values; a rounded
            // display zero or a missing cap is not exhaustion evidence.
            out["limit_reached"] = json!(true);
        }
    }
    out
}

fn unavailable(reason: &str) -> Value {
    let mut out = parse(None, None);
    out["error_class"] = json!(reason);
    out
}

async fn get(client: &Client, url: &str, key: &str) -> Result<Value, &'static str> {
    let response = client.get(url).bearer_auth(key).send().await.map_err(|e| {
        if e.is_timeout() {
            "timeout"
        } else {
            "provider_unreachable"
        }
    })?;
    match response.status().as_u16() {
        401 | 403 => Err("auth"),
        s if !(200..300).contains(&s) => Err("provider_http_error"),
        _ => response
            .json()
            .await
            .map_err(|e| body_error(e.is_timeout())),
    }
}

/// A body cut off by the deadline is a timeout, not a malformed answer.
fn body_error(timed_out: bool) -> &'static str {
    if timed_out {
        "timeout"
    } else {
        "quota_fields_missing"
    }
}

pub async fn read() -> Value {
    let Some(key) = std::env::var("OPENROUTER_API_KEY")
        .ok()
        .map(|k| k.trim().to_owned())
        .filter(|k| !k.is_empty())
        .or_else(|| {
            super::opencode_auth::read("openrouter", super::quota_providers::credential_file)
        })
    else {
        return unavailable("credential_unavailable");
    };
    read_key(&key, Duration::from_millis(3500)).await
}

fn combine(credits: Result<Value, &'static str>, key: Result<Value, &'static str>) -> Value {
    match (credits, key) {
        (Err(_), Err(key_error)) => unavailable(key_error),
        (c, k) => parse(c.as_ref().ok(), k.as_ref().ok()),
    }
}

pub(super) async fn read_key(key: &str, budget: Duration) -> Value {
    let Ok(client) = Client::builder()
        .redirect(Policy::none())
        .timeout(budget)
        .user_agent("agent-herder-quota-lens/1.0")
        .build()
    else {
        return unavailable("adapter_error");
    };
    read_key_at(&client, key, "https://openrouter.ai").await
}

// Keep the production origin fixed above; the private transport seam lets
// loopback regression tests exercise the same independent requests.
async fn read_key_at(client: &Client, key: &str, origin: &str) -> Value {
    let credits_url = format!("{origin}/api/v1/credits");
    let key_url = format!("{origin}/api/v1/key");
    let (credits, key_info) =
        tokio::join!(get(client, &credits_url, key), get(client, &key_url, key));
    combine(credits, key_info)
}

#[cfg(test)]
#[path = "openrouter_credits_http_tests.rs"]
mod http_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_endpoint_answers_are_preserved() {
        for (credits, key, state, balance, limit) in [
            (
                Err("timeout"),
                Ok(json!({"data":{"limit_remaining":3}})),
                "reported",
                None,
                Some(3.0),
            ),
            (
                Ok(json!({"data":{"total_credits":4,"total_usage":1}})),
                Err("timeout"),
                "reported",
                Some(3.0),
                None,
            ),
            (Err("timeout"), Err("auth"), "unknown", None, None),
        ] {
            let result = combine(credits, key);
            assert_eq!(result["state"], state);
            assert_eq!(result["balance_usd"].as_f64(), balance);
            assert_eq!(result["limit_remaining_usd"].as_f64(), limit);
        }
    }

    #[test]
    fn balance_is_credits_minus_usage() {
        let v = parse(
            Some(&json!({"data":{"total_credits":20.0,"total_usage":7.456}})),
            None,
        );
        assert_eq!(
            (v["state"].as_str(), v["balance_usd"].as_f64()),
            (Some("reported"), Some(12.54))
        );
        assert_eq!(v["limit_reached"], false);
        let spent = parse(
            Some(&json!({"data":{"total_credits":5,"total_usage":5}})),
            None,
        );
        assert_eq!(spent["limit_reached"], true);
        // A fraction of a cent left is not exhaustion, though it displays as 0.
        let tiny = parse(
            Some(&json!({"data":{"total_credits":20,"total_usage":19.996}})),
            None,
        );
        assert_eq!(
            (
                tiny["balance_usd"].as_f64(),
                tiny["limit_reached"].as_bool()
            ),
            (Some(0.0), Some(false))
        );
        let key_tiny = parse(
            None,
            Some(&json!({"data":{"usage":1,"limit":1,"limit_remaining":0.004}})),
        );
        assert_eq!(key_tiny["limit_reached"], false);
    }

    #[test]
    fn a_slow_body_is_a_timeout_and_a_bad_one_is_missing_fields() {
        assert_eq!(body_error(true), "timeout");
        assert_eq!(body_error(false), "quota_fields_missing");
    }

    #[test]
    fn a_key_cap_reports_when_the_balance_is_not_readable() {
        let v = parse(
            None,
            Some(&json!({"data":{"usage":1.5,"limit":10,"limit_remaining":8.5}})),
        );
        assert_eq!(
            (v["state"].as_str(), v["limit_remaining_usd"].as_f64()),
            (Some("reported"), Some(8.5))
        );
        assert!(v["balance_usd"].is_null());
        let uncapped = parse(
            None,
            Some(&json!({"data":{"usage":1.5,"limit":null,"limit_remaining":null}})),
        );
        assert!(uncapped["limit_reached"].is_null());
        let both = parse(
            Some(&json!({"data":{"total_credits":3,"total_usage":1}})),
            Some(&json!({"data":{"usage":0.5,"limit":2,"limit_remaining":1.5}})),
        );
        assert_eq!(
            (both["balance_usd"].as_f64(), both["usage_usd"].as_f64()),
            (Some(2.0), Some(1.0))
        );
        assert_eq!(both["limit_usd"], 2.0);
    }

    #[test]
    fn nothing_readable_is_unknown() {
        assert_eq!(parse(None, None)["state"], "unknown");
        assert_eq!(parse(Some(&json!({"data":{}})), None)["state"], "unknown");
        assert_eq!(unavailable("auth")["error_class"], "auth");
    }
}
