//! One plan-API read per account the local stores hold, and the provider row
//! that sums the pool. Tokens stay inside `plan_credentials`: rows are
//! published under opaque `backend_id`s, decisions are pure functions, the
//! network happens only in `read`.
use super::quota_providers::{READ_BUDGET, endpoint, fetch, client, read_provider};
use crate::application::account_names;
use crate::application::interface_quota::bounded_with;
use crate::application::plan_credentials::{self, Credential};
use serde_json::{Value, json};
use std::time::{SystemTime, UNIX_EPOCH};

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

fn round(v: f64) -> f64 {
    (v * 10.).round() / 10.
}

/// Pure: a published account row — the normalized fields only, keyed by the
/// opaque backend id. A failed read keeps its named reason.
pub fn account_row(cred: &Credential, reading: &Value) -> Value {
    json!({
        "reset_identity": cred.account.as_ref().map(|account| crate::application::router_quota::backend_id("codex", account)),
        "backend_id": cred.backend_id, "primary": cred.primary,
        "state": reading["state"], "error_class": reading["error_class"],
        "used_percent": reading["used_percent"], "reset_at": reading["reset_at"],
        "limit_reached": reading["limit_reached"], "allowed": reading["allowed"],
        "windows": reading["windows"], "plan_type": reading["plan_type"], "name": cred.label,
    })
}

/// Pure: what the provider's accounts hold together, per window kind. The
/// pool's stock is the sum over accounts (two accounts 90% left hold 180
/// account-percent); the pick is the account with the most left, never an
/// exhausted one. Shape matches the router's snapshot pool in plan_accounts.
pub fn pool_summary(rows: &[Value]) -> Value {
    type Entry = (Vec<(String, f64)>, Option<i64>, usize);
    let mut pool = std::collections::BTreeMap::<String, Entry>::new();
    let mut blocked = std::collections::HashSet::new();
    let mut reported = 0;
    let mut limited = 0;
    let mut classes: Vec<&str> = Vec::new();
    for row in rows {
        let id = row["backend_id"].as_str().unwrap_or_default();
        if row["state"] == "reported" {
            reported += 1;
            let mut hit = false;
            for window in row["windows"].as_array().into_iter().flatten() {
                let Some(used) = window["used_percent"].as_f64() else {
                    continue;
                };
                let name = window["window"].as_str().unwrap_or_default().to_owned();
                let exhausted = window["limit_reached"] == true || used >= 100.;
                hit |= exhausted;
                let entry = pool.entry(name).or_default();
                entry.0.push((id.to_owned(), used));
                entry.1 = match (entry.1, window["reset_at"].as_i64()) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                entry.2 += usize::from(exhausted);
            }
            limited += usize::from(hit);
            if hit {
                blocked.insert(id.to_owned());
            }
        } else if let Some(c) = row["error_class"].as_str() {
            classes.push(c);
        }
    }
    let windows: Vec<Value> = pool
        .iter()
        .map(|(name, (used, reset, exhausted))| {
            let remaining: Vec<_> = used
                .iter()
                .map(|(id, u)| (id.clone(), (100. - u).max(0.)))
                .collect();
            let mean = used.iter().map(|(_, u)| u).sum::<f64>() / used.len() as f64;
            json!({"window": name, "used_percent": round(mean),
                "reset_at": reset, "accounts": used.len(), "exhausted_accounts": exhausted,
                "remaining_sum_percent": round(remaining.iter().map(|(_, v)| v).sum::<f64>()),
                "best_backend_id": plan_accounts_best(&remaining, &blocked)})
        })
        .collect();
    let exhausted: usize = pool.values().map(|e| e.2).sum();
    let mut out = json!({"state": "unknown", "error_class": Value::Null,
        "used_percent": Value::Null, "reset_at": Value::Null,
        "limit_reached": Value::Null, "accounts": rows.len(), "exhausted_accounts": exhausted,
        "remaining_sum_percent": Value::Null, "best_backend_id": Value::Null,
        "windows": windows});
    let lead = windows.first().cloned();
    let any_pick = windows
        .iter()
        .map(|w| w["best_backend_id"].clone())
        .find(|b| !b.is_null());
    if reported == 0 {
        let first = classes.first().copied().unwrap_or("no_account_reported");
        let same = !classes.is_empty() && classes.iter().all(|c| *c == first);
        out["error_class"] = json!(if same { first } else { "no_account_reported" });
        return out;
    }
    out["state"] = json!("reported");
    // An account the plan API cannot read now may still have room; one whose
    // key or balance is gone cannot serve and does not count.
    out["limit_reached"] = if classes.is_empty() {
        json!(limited == reported)
    } else {
        Value::Null
    };
    if let Some(w) = &lead {
        out["used_percent"] = w["used_percent"].clone();
        out["reset_at"] = w["reset_at"].clone();
        out["remaining_sum_percent"] = w["remaining_sum_percent"].clone();
    }
    out["best_backend_id"] = lead
        .as_ref()
        .map(|w| w["best_backend_id"].clone())
        .filter(|b| !b.is_null())
        .or(any_pick)
        .unwrap_or(Value::Null);
    out
}

fn plan_accounts_best(
    remaining: &[(String, f64)],
    blocked: &std::collections::HashSet<String>,
) -> Value {
    crate::application::plan_accounts::best_account(remaining, blocked)
        .map(Value::String)
        .unwrap_or(Value::Null)
}

/// Pure: attach the per-account rows and the pool to the provider row. When
/// the primary (herder-own key) answer cannot report but the pool can, the
/// pool takes the headline and the primary's reason is kept beside it.
pub fn join(mut primary: Value, rows: &[Value]) -> Value {
    if rows.is_empty() {
        return primary;
    }
    let pool = pool_summary(rows);
    primary["accounts"] = json!(rows);
    primary["pool"] = pool.clone();
    if pool["state"] == "reported" {
        primary["remaining_sum_percent"] = pool["remaining_sum_percent"].clone();
        primary["best_backend_id"] = pool["best_backend_id"].clone();
        if primary["state"] != "reported" {
            primary["plan_api_error"] = primary["error_class"].clone();
            primary["error_class"] = Value::Null;
            primary["state"] = json!("reported");
            primary["used_percent"] = pool["used_percent"].clone();
            primary["reset_at"] = pool["reset_at"].clone();
            primary["limit_reached"] = pool["limit_reached"].clone();
        }
    }
    primary
}

async fn read_one(provider: &'static str, cred: Credential, endpoint: &'static str, now: i64) -> Value {
    let client = client();
    let outcome = match client {
        Some(client) => {
            let token = cred.token.clone();
            let account = cred.account.clone();
            bounded_with(READ_BUDGET, move || async move {
                Ok(fetch(&client, provider, endpoint, Some((token, account)), now).await)
            })
            .await
        }
        None => Err("adapter_error"),
    };
    let reading = outcome.unwrap_or_else(|reason| json!({"state": "unknown", "error_class": reason}));
    account_row(&cred, &reading)
}

/// The provider row with every store account read live. Fail open: a store
/// that answers nothing leaves today's single-key row unchanged.
pub async fn read(provider: &'static str, home: Option<&std::path::Path>) -> Value {
    let mut primary = read_provider(provider, home).await;
    // Adapter identity dispatch stays at the adapter edge; plan_credentials
    // only assembles what the stores answered.
    let creds = match provider {
        "glm" | "minimax" => plan_credentials::collect_keys(
            super::quota_providers::own_key(provider),
            &super::opencode_auth::accounts(provider, super::quota_providers::credential_file),
            plan_credentials::omniroute_entries(provider).await,
        ),
        "codex" => {
            let (omni, ocx) = tokio::join!(
                plan_credentials::omniroute_entries("codex"),
                plan_credentials::opencodex_entries(),
            );
            plan_credentials::with_chatgpt_accounts(plan_credentials::collect_codex(
                plan_credentials::codex_cli_entry(home),
                omni,
                ocx,
            ))
        }
        _ => Vec::new(),
    };
    let mails = creds.iter().filter_map(|c| Some((format!("{provider}:{}", c.backend_id), c.email.clone()?)));
    account_names::remember(&format!("{provider}/direct"), mails.collect());
    let extras: Vec<Credential> = creds.iter().filter(|c| !c.primary).cloned().collect();
    let mut rows: Vec<Value> = Vec::new();
    if let Some(cred) = creds.iter().find(|c| c.primary) {
        rows.push(account_row(cred, &primary));
    }
    if extras.is_empty() {
        if let Some(row) = rows.first() {
            primary["backend_id"] = row["backend_id"].clone();
            primary["reset_identity"] = row["reset_identity"].clone();
        }
        return primary;
    }
    let Some(endpoint) = endpoint(provider) else {
        return primary;
    };
    let now = now_ms();
    let mut set = tokio::task::JoinSet::new();
    for cred in extras {
        set.spawn(read_one(provider, cred, endpoint, now));
    }
    while let Some(joined) = set.join_next().await {
        if let Ok(row) = joined {
            rows.push(row);
        }
    }
    join(std::mem::take(&mut primary), &rows)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cred(id: &str, primary: bool) -> Credential {
        Credential {
            backend_id: id.into(),
            token: format!("tok-{id}"),
            account: None,
            primary,
            label: None,
            email: Some("private@mail.example".into()),
        }
    }

    fn reported(id: &str, used: f64, limit_reached: bool) -> Value {
        json!({"backend_id": id, "state": "reported", "error_class": null,
            "used_percent": used, "reset_at": 123, "limit_reached": limit_reached,
            "allowed": true, "windows": [{"window": "session", "used_percent": used,
            "reset_at": 123, "limit_reached": limit_reached}]})
    }

    #[test]
    fn account_rows_publish_no_token_fields() {
        let cred = cred("a", true);
        let row = account_row(&cred, &reported("a", 10., false));
        let dump = serde_json::to_string(&row).unwrap();
        assert!(!dump.contains("tok-a") && !dump.contains('@'));
        assert_eq!(row["backend_id"], "a");
        assert_eq!(row["used_percent"], 10.);
        let failed = account_row(&cred, &json!({"state": "unknown", "error_class": "auth"}));
        assert_eq!(failed["error_class"], "auth");
        assert!(failed["used_percent"].is_null());
    }

    #[test]
    fn pool_summary_sums_remaining_and_picks_the_best_account() {
        let rows = [
            reported("a", 10., false),
            reported("b", 100., true),
            reported("c", 40., false),
            json!({"backend_id": "d", "state": "unknown", "error_class": "auth"}),
        ];
        let pool = pool_summary(&rows);
        assert_eq!(pool["state"], "reported");
        assert_eq!(pool["accounts"], 4);
        assert_eq!(pool["exhausted_accounts"], 1);
        assert_eq!(pool["remaining_sum_percent"], 150.);
        assert_eq!(pool["windows"][0]["used_percent"], 50.);
        assert_eq!(pool["windows"][0]["exhausted_accounts"], 1);
        // a holds 90 left against c's 60; b is blocked at 0.
        assert_eq!(pool["best_backend_id"], "a");
        // One dead key must not claim the whole pool is spent.
        assert!(pool["limit_reached"].is_null());
    }

    #[test]
    fn exhausted_short_window_blocks_account_in_every_pool_window() {
        for used in [100., 105.] {
            let mut a = reported("a", used, false);
            let mut b = reported("b", 40., false);
            a["windows"].as_array_mut().unwrap().push(json!({"window":"weekly", "used_percent":5.}));
            b["windows"].as_array_mut().unwrap().push(json!({"window":"weekly", "used_percent":50.}));
            let pool = pool_summary(&[a, b]);
            assert_eq!(pool["best_backend_id"], "b");
            for w in pool["windows"].as_array().unwrap() {
                assert_eq!(w["best_backend_id"], "b");
                assert_eq!(w["accounts"], 2);
                if w["window"] == "weekly" {
                    assert_eq!(w["used_percent"], 27.5);
                    assert_eq!(w["remaining_sum_percent"], 145.);
                } else {
                    assert_eq!(w["used_percent"], (used + 40.) / 2.);
                    assert_eq!(w["remaining_sum_percent"], 60.);
                }
            }
        }
    }

    #[test]
    fn a_fully_exhausted_pool_reports_limited() {
        let rows = [reported("a", 100., true), reported("b", 100., true)];
        let pool = pool_summary(&rows);
        assert_eq!(pool["limit_reached"], true);
        assert_eq!(pool["remaining_sum_percent"], 0.);
        assert!(pool["best_backend_id"].is_null());
    }

    #[test]
    fn a_pool_with_no_reported_account_names_the_shared_reason() {
        let rows = [
            json!({"backend_id": "a", "state": "unknown", "error_class": "auth"}),
            json!({"backend_id": "b", "state": "unknown", "error_class": "auth"}),
        ];
        let pool = pool_summary(&rows);
        assert_eq!((pool["state"].as_str(), pool["error_class"].as_str()), (Some("unknown"), Some("auth")));
        let mixed = [rows[0].clone(), json!({"backend_id": "c", "state": "unknown", "error_class": "timeout"})];
        assert_eq!(pool_summary(&mixed)["error_class"], "no_account_reported");
    }

    #[test]
    fn join_promotes_the_pool_when_the_primary_key_cannot_report() {
        let primary = json!({"provider": "glm", "state": "unknown", "error_class": "auth",
            "used_percent": null, "reset_at": null, "limit_reached": null, "windows": []});
        let rows = [reported("a", 20., false), reported("b", 60., false)];
        let joined = join(primary, &rows);
        assert_eq!(joined["state"], "reported");
        assert_eq!(joined["plan_api_error"], "auth");
        assert!(joined["error_class"].is_null());
        // The headline is the pool window's mean use, like the router's pool.
        assert_eq!(joined["used_percent"], 40.);
        assert_eq!(joined["remaining_sum_percent"], 120.);
        assert_eq!(joined["accounts"].as_array().unwrap().len(), 2);
        assert_eq!(joined["pool"]["state"], "reported");
        // A reporting primary keeps its own headline; the pool rides beside.
        let primary = reported("own", 5., false);
        let joined = join(primary, &[reported("a", 20., false)]);
        assert_eq!(joined["used_percent"], 5.);
        assert_eq!(joined["remaining_sum_percent"], 80.);
        assert_eq!(joined["plan_api_error"], serde_json::Value::Null);
    }

    #[test]
    fn join_without_rows_is_a_no_op() {
        let primary = json!({"provider": "minimax", "state": "unknown"});
        assert_eq!(join(primary.clone(), &[]), primary);
    }

    #[tokio::test]
    #[ignore = "live: reads this host's stores and the providers' plan APIs"]
    async fn live_lens_reports_store_accounts_without_a_herder_token() {
        let lens = crate::application::model_quotas::read().await;
        for provider in ["glm", "codex"] {
            let row = lens["providers"]
                .as_array()
                .and_then(|p| p.iter().find(|p| p["provider"] == provider))
                .unwrap_or_else(|| panic!("{provider}: provider row missing"));
            assert!(
                row["accounts"].as_array().is_some_and(|a| !a.is_empty()),
                "{provider}: no store account visible"
            );
            let dump = serde_json::to_string(&row).unwrap();
            assert!(!dump.contains("accessToken"), "{provider}: token leaked");
            assert!(!dump.contains("api_key"), "{provider}: key leaked");
        }
    }
}
