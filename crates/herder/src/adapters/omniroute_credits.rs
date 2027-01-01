//! Reuse OmniRoute's local usage endpoint for connected OpenRouter accounts.
use crate::application::plan_accounts::is_insufficient_balance;
use crate::application::read_cache::{self, Memo, sqlite_files};
use reqwest::{Client, redirect::Policy};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    collections::{BTreeSet, HashMap},
    sync::OnceLock,
    time::{Duration, Instant},
};

fn provider_keys(body: &Value) -> HashMap<String, String> {
    body["connections"]
        .as_array()
        .into_iter()
        .flatten()
        .take(64)
        .filter_map(|row| {
            let id = row["id"].as_str()?;
            let key = row["apiKey"].as_str()?;
            (row["provider"] == "openrouter" && key.starts_with("sk-or-") && !key.contains('*'))
                .then(|| (id.to_owned(), key.to_owned()))
        })
        .collect()
}

pub(super) fn settings(text: &str) -> Option<(u16, String)> {
    let mut port = None;
    let mut key = None;
    for line in text.lines().map(str::trim).filter(|s| !s.starts_with('#')) {
        if let Some((name, value)) = line.split_once('=') {
            let value = value.trim().trim_matches(['\'', '"']);
            match name.trim().trim_start_matches("export ") {
                "PORT" => port = value.parse::<u16>().ok().filter(|n| *n > 0),
                "OMNIROUTE_API_KEY" => key = (!value.is_empty()).then(|| value.to_owned()),
                _ => {}
            }
        }
    }
    Some((port?, key?))
}

fn limit_accounts(mut ids: Vec<String>) -> (Vec<String>, bool) {
    // shortcut: pools above 64 accounts are partial; paginate when larger pools are needed.
    let partial = ids.len() > 64;
    ids.truncate(64);
    (ids, partial)
}

fn parse_usage(id: &str, data: &Value) -> Value {
    let credits = &data["quotas"]["credits"];
    let amount = credits["remaining"]
        .as_f64()
        .filter(|v| v.is_finite() && *v >= 0.0)
        .filter(|_| credits["currency"] == "USD" && credits["unlimited"] != true);
    json!({"backend_id":crate::application::router_quota::backend_id("omni",id),
        "state":if amount.is_some() {"reported"} else {"unknown"},
        "error_class":if amount.is_some() {"balance_or_key_limit_ambiguous"} else {"balance_unavailable"},
        "available_usd":amount,"balance_usd":null})
}

pub struct AccountRead {
    pub accounts: Vec<Value>,
    pub partial: bool,
}

pub fn merge(mut direct: Value, reading: Option<AccountRead>) -> Value {
    if let Some(windows) = direct["windows"].as_array_mut() {
        windows.retain(|window| window["window"] != "credits");
    }
    if let Some(accounts) = direct["accounts"].as_array_mut() {
        for account in accounts {
            if let Some(windows) = account["windows"].as_array_mut() {
                windows.retain(|window| window["window"] != "credits");
            }
        }
    }
    if let Some(AccountRead {
        mut accounts,
        partial,
    }) = reading
    {
        if direct["state"] != "reported" && accounts.iter().any(|a| a["state"] == "reported") {
            direct["state"] = json!("reported");
            direct["error_class"] = if accounts.iter().any(|a| a["balance_usd"].is_number()) {
                Value::Null
            } else {
                json!("balance_or_key_limit_ambiguous")
            };
            direct["source"] = json!("omniroute_usage_api");
        }
        let mut recovered_windows = BTreeSet::new();
        if let Some(previous) = direct["accounts"].as_array() {
            for account in &mut accounts {
                if let Some(old) = previous
                    .iter()
                    .find(|old| old["backend_id"] == account["backend_id"])
                {
                    account["windows"] = old["windows"].clone();
                    let previous_class = old["error_class"].as_str();
                    // A successful key-only read cannot disprove a prior
                    // account-balance refusal. The balance is recovered only
                    // by a live account balance with the provider's raw
                    // not-exhausted decision (the displayed USD is rounded).
                    let balance_recovered = account["state"] == "reported"
                        && account["balance_usd"].is_number()
                        && account["limit_reached"] == false;
                    if is_insufficient_balance(previous_class) {
                        if balance_recovered {
                            // The router excluded this account from its pool,
                            // so its fresh windows may have no aggregate yet.
                            recovered_windows.extend(
                                account["windows"]
                                    .as_array()
                                    .into_iter()
                                    .flatten()
                                    .filter_map(|window| window["window"].as_str())
                                    .filter(|name| *name != "credits")
                                    .map(str::to_owned),
                            );
                        } else {
                            account["balance_error_class"] = account["error_class"].clone();
                            account["error_class"] = json!("insufficient_balance");
                        }
                    } else if previous_class == Some("auth") && account["state"] != "reported" {
                        account["balance_error_class"] = account["error_class"].clone();
                        account["error_class"] = old["error_class"].clone();
                    }
                }
            }
        }
        let blocked: std::collections::HashSet<&str> = accounts
            .iter()
            .filter(|account| {
                account["windows"].as_array().is_some_and(|windows| {
                    windows.iter().any(|window| {
                        window["limit_reached"] == true
                            || window["remaining_percent"]
                                .as_f64()
                                .is_some_and(|left| left <= 0.0)
                    })
                })
            })
            .filter_map(|account| account["backend_id"].as_str())
            .collect();
        if let Some(windows) = direct["windows"].as_array_mut() {
            for name in recovered_windows {
                if !windows.iter().any(|window| window["window"] == name) {
                    windows.push(json!({"window": name}));
                }
            }
            for window in windows {
                let candidates: Vec<(String, f64, Option<i64>)> = accounts
                    .iter()
                    .filter(|account| {
                        account["error_class"] != "auth"
                            && !is_insufficient_balance(account["error_class"].as_str())
                    })
                    .filter_map(|account| {
                        let id = account["backend_id"].as_str()?;
                        let item = account["windows"]
                            .as_array()?
                            .iter()
                            .find(|item| item["window"] == window["window"])?;
                        let left = item["remaining_percent"]
                            .as_f64()
                            .filter(|p| (0.0..=100.0).contains(p))?;
                        let left = if item["limit_reached"] == true {
                            0.0
                        } else {
                            left
                        };
                        Some((id.to_owned(), left, item["reset_at"].as_i64()))
                    })
                    .collect();
                window["accounts"] = json!(candidates.len());
                window["partial"] = json!(partial || candidates.len() < accounts.len());
                window["exhausted_accounts"] = json!(
                    candidates
                        .iter()
                        .filter(|(_, left, _)| *left <= 0.0)
                        .count()
                );
                let total = candidates.iter().map(|(_, left, _)| left).sum::<f64>();
                window["remaining_sum_percent"] = if candidates.is_empty() {
                    Value::Null
                } else {
                    json!(total)
                };
                window["used_percent"] = if candidates.is_empty() {
                    Value::Null
                } else {
                    json!(100.0 - total / candidates.len() as f64)
                };
                window["reset_at"] =
                    json!(candidates.iter().filter_map(|(_, _, reset)| *reset).min());
                window["best_backend_id"] = json!(
                    candidates
                        .iter()
                        .filter(|(id, left, _)| *left > 0.0 && !blocked.contains(id.as_str()))
                        .max_by(|a, b| a.1.total_cmp(&b.1))
                        .map(|(id, _, _)| id)
                );
            }
        }
        direct["accounts"] = json!(accounts);
        direct["accounts_partial"] = json!(partial);
    }
    direct
}

fn merge_direct(mut account: Value, direct: &Value) -> Value {
    for field in [
        "balance_usd",
        "usage_usd",
        "limit_usd",
        "limit_remaining_usd",
        "limit_reached",
    ] {
        account[field] = direct[field].clone();
    }
    if direct["state"] == "reported" {
        account["state"] = direct["state"].clone();
        account["error_class"] = if direct["balance_usd"].is_null() {
            json!("balance_unavailable")
        } else {
            direct["error_class"].clone()
        };
    } else if direct["error_class"] == "auth" {
        account["state"] = json!("unknown");
        account["error_class"] = json!("auth");
        account["available_usd"] = Value::Null;
    } else if direct["error_class"].is_string() {
        account["error_class"] = direct["error_class"].clone();
    }
    account
}

fn ids_memo() -> &'static Memo<Vec<String>> {
    static MEMO: OnceLock<Memo<Vec<String>>> = OnceLock::new();
    MEMO.get_or_init(|| Memo::new("omniroute credits connections"))
}

fn load() -> Option<(u16, String, Vec<String>, bool)> {
    let file = crate::application::router_quota::path("OMNIROUTE_HOME", ".omniroute", ".env")?;
    let text = super::opencodex_live_quota::read_small(&file, 256 * 1024)?;
    let (port, key) = settings(&text)?;
    let database = file.with_file_name("storage.sqlite");
    let ids = ids_memo()
        .get(
            "openrouter",
            &sqlite_files(&database),
            read_cache::settings_period("omnirouteStore", "reconcileSeconds", 1800, 60, 86400),
            Instant::now(),
            || {
                let db = Connection::open_with_flags(&database, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .map_err(|_| ())?;
                db.busy_timeout(Duration::from_millis(150)).map_err(|_| ())?;
                let mut stmt = db.prepare("SELECT id FROM provider_connections WHERE provider='openrouter' AND is_active=1 ORDER BY priority,id LIMIT 65").map_err(|_| ())?;
                stmt.query_map([], |r| r.get(0))
                    .map_err(|_| ())?
                    .collect::<Result<Vec<String>, _>>()
                    .map_err(|_| ())
            },
        )
        .ok()?;
    let (ids, partial) = limit_accounts(ids);
    Some((port, key, ids, partial))
}

pub async fn read() -> Option<AccountRead> {
    let (port, key, ids, partial) = tokio::task::spawn_blocking(load).await.ok()??;
    let client = Client::builder()
        .no_proxy()
        .redirect(Policy::none())
        .timeout(Duration::from_millis(1000))
        .build()
        .ok()?;
    let endpoint = format!("http://127.0.0.1:{port}/api/providers?provider=openrouter&limit=64");
    let keys = match client.get(endpoint).bearer_auth(&key).send().await {
        Ok(response) if response.status().is_success() => {
            super::opencodex_live_quota::response_json(response)
                .await
                .ok()
                .map(|v| provider_keys(&v))
                .unwrap_or_default()
        }
        _ => HashMap::new(),
    };
    let futures = ids.into_iter().map(|id| {
        let client = client.clone();
        let key = key.clone();
        let upstream = keys.get(&id).cloned();
        async move {
            let read = async {
                let mut url =
                    reqwest::Url::parse(&format!("http://127.0.0.1:{port}/api/usage/")).ok()?;
                url.path_segments_mut().ok()?.push(&id);
                let response = client.get(url).bearer_auth(key).send().await.ok()?;
                if !response.status().is_success() {
                    return None;
                }
                super::opencodex_live_quota::response_json(response)
                    .await
                    .ok()
            };
            let direct = async {
                match upstream {
                    Some(key) => Some(
                        super::openrouter_credits::read_key(&key, Duration::from_millis(2200))
                            .await,
                    ),
                    None => None,
                }
            };
            let (read, direct) = tokio::join!(read, direct);
            let result = parse_usage(&id, read.as_ref().unwrap_or(&Value::Null));
            match direct {
                Some(value) => merge_direct(result, &value),
                None => result,
            }
        }
    });
    Some(AccountRead {
        accounts: futures_util::future::join_all(futures).await,
        partial,
    })
}

#[cfg(test)]
#[path = "omniroute_credits_tests.rs"]
mod tests;
