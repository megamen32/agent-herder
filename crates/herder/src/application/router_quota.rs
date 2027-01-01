//! Router-local read-only telemetry. A cache entry does not prove membership of a model route.
use super::interface_quota::{BackendQuota, Mode};
use super::read_cache::{self, Memo, sqlite_files};
use chrono::DateTime;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    env,
    io::Read,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant},
};

pub struct Pool {
    pub mode: Mode,
    pub accounts: Vec<BackendQuota>,
    /// The inventory itself could not be read (store missing, unreadable, too large).
    pub inventory_error: Option<&'static str>,
    /// Whether the store says which accounts serve the requested model.
    pub membership: &'static str,
}
impl Pool {
    pub fn known(mode: Mode, accounts: Vec<BackendQuota>) -> Self {
        Self {
            mode,
            accounts,
            inventory_error: None,
            membership: "reported",
        }
    }
    pub fn unknown(reason: &'static str) -> Self {
        Self {
            mode: Mode::Sum,
            accounts: Vec::new(),
            inventory_error: Some(reason),
            membership: "unknown",
        }
    }
}
const MAX_ACCOUNTS: usize = 128;
pub(crate) fn backend_id(kind: &str, key: &str) -> String {
    // Cache keys can be account labels. Publish a stable opaque identifier.
    let hash = Sha256::digest(key.as_bytes());
    format!(
        "{kind}-{}",
        hash[..8]
            .iter()
            .map(|n| format!("{n:02x}"))
            .collect::<String>()
    )
}
pub(crate) fn path(setting: &str, default: &str, file: &str) -> Option<PathBuf> {
    env::var_os(setting)
        .map(PathBuf::from)
        .or_else(|| env::var_os("HOME").map(|h| PathBuf::from(h).join(default)))
        .filter(|p| p.is_absolute())
        .map(|p| p.join(file))
}
fn ocx(cache: &Path, now: i64) -> Result<Pool, &'static str> {
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let f = options
        .open(cache)
        .map_err(|_| "router_cache_unavailable")?;
    if !f
        .metadata()
        .is_ok_and(|m| m.is_file() && m.len() <= 4 * 1024 * 1024)
    {
        return Err("invalid_router_cache");
    }
    let mut bytes = vec![];
    f.take(4 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| "router_cache_unavailable")?;
    if bytes.len() > 4 * 1024 * 1024 {
        return Err("invalid_router_cache");
    }
    let data: Value = serde_json::from_slice(&bytes).map_err(|_| "invalid_router_cache")?;
    let accounts = data["quotas"].as_object().ok_or("invalid_router_cache")?;
    if accounts.len() > MAX_ACCOUNTS {
        return Err("inventory_too_large");
    }
    let rows = accounts
        .iter()
        .map(|(id, data)| {
            let mut row = BackendQuota::unknown("ocx", "window_unavailable");
            row.backend_id = backend_id("ocx", id);
            let Some(updated) = data["updatedAt"].as_i64() else {
                return row;
            };
            row.age_seconds = (now >= updated).then(|| now.saturating_sub(updated) / 1000);
            if !(0..=300_000).contains(&now.saturating_sub(updated)) {
                if now >= updated {
                    row.state = "stale".into();
                }
                // An old snapshot does not establish whether a collector exists.
                row.error_class = Some(
                    if now.saturating_sub(updated) > 86_400_000 {
                        "snapshot_collector_stale"
                    } else {
                        "stale_snapshot"
                    }
                    .into(),
                );
                return row;
            }
            // Report the highest observed usage window once per cached account.
            for (field, reset) in [
                ("shortPercent", "shortResetAt"),
                ("weeklyPercent", "weeklyResetAt"),
                ("monthlyPercent", "monthlyResetAt"),
            ] {
                let Some(pct) = data[field].as_f64().filter(|p| (0.0..=100.0).contains(p)) else {
                    continue;
                };
                let deadline = data[reset].as_i64().map(|ts| {
                    if ts >= 1_000_000_000_000 {
                        ts / 1000
                    } else {
                        ts
                    }
                });
                if deadline.is_some_and(|ts| ts <= now / 1000)
                    || row.used_percent.is_some_and(|p| p >= pct)
                {
                    continue;
                }
                row.used_percent = Some(pct);
                row.reset_at = deadline;
                row.state = "reported".into();
                row.error_class = Some("call_count_unreported".into());
            }
            row
        })
        .collect();
    // The cache was read; it just never says which accounts serve a model.
    // That is a property of the data, not a failed inventory read.
    Ok(Pool {
        mode: Mode::Sum,
        accounts: rows,
        inventory_error: None,
        membership: "unreported",
    })
}
#[derive(Clone, PartialEq)]
struct OmniSnapshot {
    remaining: Option<f64>,
    reset: Option<String>,
    stamp: String,
}

#[derive(Clone, PartialEq)]
struct OmniRaw {
    mode: Mode,
    rows: Vec<(String, Vec<OmniSnapshot>)>,
}

fn omni_memo() -> &'static Memo<OmniRaw> {
    static MEMO: OnceLock<Memo<OmniRaw>> = OnceLock::new();
    MEMO.get_or_init(|| Memo::new("omniroute router quota"))
}

fn omni_raw(db: &Connection, model: &str) -> Result<OmniRaw, &'static str> {
    // Only an exact named combo with explicit connection IDs establishes membership.
    let combo:Option<(Option<String>,String)>=db.query_row("SELECT json_extract(data,'$.strategy'), json_extract(data,'$.models') FROM combos WHERE name=?1",[model],|r|Ok((r.get(0)?,r.get(1)?))).optional().map_err(|_|"router_schema_unavailable")?;
    let (strategy, models) = combo.ok_or("model_pool_membership_unreported")?;
    let mode = match strategy.as_deref() {
        Some("round-robin" | "weighted-round-robin") => Mode::Sum,
        Some("fallback" | "priority" | "first-available") => Mode::FirstAvailable,
        _ => return Err("routing_mode_unreported"),
    };
    let steps: Vec<Value> =
        serde_json::from_str(&models).map_err(|_| "router_schema_unavailable")?;
    let mut ids = Vec::new();
    let mut seen = HashSet::new();
    for step in steps {
        if step["kind"] != "model" {
            return Err("model_pool_membership_unreported");
        }
        let ids_for_step = if let Some(id) = step["connectionId"].as_str() {
            vec![id]
        } else if let Some(allowed) = step["allowedConnectionIds"].as_array() {
            allowed
                .iter()
                .map(|v| v.as_str().ok_or("model_pool_membership_unreported"))
                .collect::<Result<Vec<_>, _>>()?
        } else {
            return Err("model_pool_membership_unreported");
        };
        if ids_for_step.is_empty() {
            return Err("model_pool_membership_unreported");
        }
        for id in ids_for_step {
            if seen.insert(id.to_string()) {
                ids.push(id.to_string());
            }
            if ids.len() > MAX_ACCOUNTS {
                return Err("inventory_too_large");
            }
        }
    }
    if ids.is_empty() {
        return Err("model_pool_membership_unreported");
    }
    let mut stmt=db.prepare("SELECT remaining_percentage,next_reset_at,created_at FROM quota_snapshots WHERE connection_id=?1 AND id IN (SELECT max(id) FROM quota_snapshots WHERE connection_id=?1 GROUP BY window_key) LIMIT 32").map_err(|_|"router_schema_unavailable")?;
    let mut rows = Vec::new();
    for id in ids {
        let records = stmt
            .query_map([&id], |r| {
                Ok(OmniSnapshot {
                    remaining: r.get(0)?,
                    reset: r.get(1)?,
                    stamp: r.get(2)?,
                })
            })
            .map_err(|_| "router_cache_unavailable")?;
        let mut items = Vec::new();
        for record in records {
            items.push(record.map_err(|_| "invalid_router_cache")?);
        }
        rows.push((id, items));
    }
    Ok(OmniRaw { mode, rows })
}

fn omni_pool(raw: &OmniRaw, now: i64) -> Pool {
    let mut accounts = Vec::new();
    for (id, records) in &raw.rows {
        let mut row = BackendQuota::unknown("omniroute", "window_unavailable");
        row.backend_id = backend_id("omni", id);
        for record in records {
            let Some(left) = record.remaining else {
                continue;
            };
            let fresh = DateTime::parse_from_rfc3339(&record.stamp)
                .ok()
                .is_some_and(|t| (0..=300_000).contains(&now.saturating_sub(t.timestamp_millis())));
            let reset = record
                .reset
                .as_deref()
                .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                .map(|t| t.timestamp());
            if !fresh || reset.is_some_and(|s| s <= now / 1000) || !(0.0..=100.0).contains(&left) {
                continue;
            }
            let used = 100. - left;
            if row.used_percent.is_none_or(|p| p < used) {
                row.used_percent = Some(used);
                row.reset_at = reset;
                row.state = "reported".into();
                row.error_class = Some("call_count_unreported".into());
            }
        }
        accounts.push(row);
    }
    Pool::known(raw.mode, accounts)
}

#[cfg(test)]
fn omni(db: &Connection, model: &str, now: i64) -> Result<Pool, &'static str> {
    Ok(omni_pool(&omni_raw(db, model)?, now))
}

pub async fn router_backends(router: &'static str, model: String) -> Pool {
    tokio::task::spawn_blocking(move || {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let sample = (|| match router {
            "ocx" => ocx(
                &path("OPENCODEX_HOME", ".opencodex", "codex-quota-cache.json")
                    .ok_or("router_cache_unavailable")?,
                now,
            ),
            "omniroute" => {
                let file = path("OMNIROUTE_HOME", ".omniroute", "storage.sqlite")
                    .ok_or("router_cache_unavailable")?;
                let key = format!("omni:{model}");
                let raw = omni_memo().get(
                    &key,
                    &sqlite_files(&file),
                    read_cache::settings_period("omnirouteStore", "reconcileSeconds", 1800, 60, 86400),
                    Instant::now(),
                    || {
                        let db = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY)
                            .map_err(|_| "router_cache_unavailable")?;
                        db.busy_timeout(Duration::from_millis(150))
                            .map_err(|_| "router_cache_unavailable")?;
                        omni_raw(&db, &model)
                    },
                );
                raw.map(|raw| omni_pool(&raw, now))
            }
            _ => Err("unrecognized_provider"),
        })();
        sample.unwrap_or_else(Pool::unknown)
    })
    .await
    .unwrap_or_else(|_| Pool::unknown("adapter_error"))
}
/// Capacity facts for the OpenCodex account pool, for `discover model_quotas`.
/// Reports only what the local store holds: per-account usage windows and
/// their freshness. The store does not say which accounts serve a model, and
/// the provider has no per-model windows at all.
pub async fn ocx_capacity() -> Value {
    let live_error = match crate::adapters::opencodex_live_quota::read().await {
        Ok(result) => return result,
        Err(reason) => reason,
    };
    let result = tokio::task::spawn_blocking(move || {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let cache = path("OPENCODEX_HOME", ".opencodex", "codex-quota-cache.json");
        let sample = match cache.as_deref() {
            Some(cache) => ocx(cache, now),
            None => Err("router_cache_unavailable"),
        };
        capacity_facts(&sample.unwrap_or_else(Pool::unknown))
    })
    .await
    .unwrap_or_else(|_| capacity_facts(&Pool::unknown("adapter_error")));
    with_live_error(result, live_error)
}
fn with_live_error(mut result: Value, reason: &str) -> Value {
    result["live_error_class"] = json!(reason);
    if let Some(accounts) = result["accounts"].as_array_mut() {
        for account in accounts {
            account["live_error_class"] = json!(reason);
            if account["state"] != "reported" {
                account["snapshot_error_class"] = account["error_class"].clone();
                account["error_class"] = json!(reason);
            }
        }
    }
    result
}
/// The public facts are a pure function of the read pool.
fn capacity_facts(pool: &Pool) -> Value {
    let accounts: Vec<Value> = pool
        .accounts
        .iter()
        .map(|account| {
            json!({"backend_id":account.backend_id,"state":account.state,
                "used_percent":account.used_percent,"reset_at":account.reset_at,
                "age_seconds":account.age_seconds,"error_class":account.error_class})
        })
        .collect();
    let mut result = json!({
        "provider":"opencodex",
        "state":"unknown",
        "error_class":pool.inventory_error,
        "model_windows":"unavailable",
        "model_membership":pool.membership,
        "accounts":accounts,
        "used_percent":null,"reset_at":null,"limit_reached":null,"allowed":null,
        "windows":[],
        "note":"The OpenCodex store reports usage per ChatGPT account, not per model. Model routing is not recorded here."
    });
    if pool.inventory_error.is_some() {
        return result;
    }
    // The headline is the highest fresh account usage, if any snapshot is fresh.
    let freshest = pool
        .accounts
        .iter()
        .filter(|a| a.state == "reported")
        .max_by(|a, b| {
            a.used_percent
                .unwrap_or(0.0)
                .partial_cmp(&b.used_percent.unwrap_or(0.0))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
    match freshest {
        Some(account) => {
            result["state"] = json!("reported");
            result["used_percent"] = json!(account.used_percent);
            result["reset_at"] = json!(account.reset_at);
        }
        None => {
            if pool.accounts.iter().any(|account| account.state == "stale") {
                result["state"] = json!("stale");
            }
            result["error_class"] = json!("no_fresh_account_snapshot");
        }
    }
    result
}
#[cfg(test)]
#[path = "router_quota_http_tests.rs"]
mod http_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn live_errors_are_visible_on_every_cached_account() {
        for (accounts, count) in [
            (json!([]), 0),
            (json!([{"state":"stale"}, {"state":"unknown"}]), 2),
        ] {
            let result = with_live_error(
                json!({"accounts":accounts}),
                "hub_relay_credential_unavailable",
            );
            assert_eq!(
                result["live_error_class"],
                "hub_relay_credential_unavailable"
            );
            assert_eq!(
                result["accounts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .filter(|a| a["live_error_class"] == "hub_relay_credential_unavailable")
                    .count(),
                count
            );
            assert!(
                result["accounts"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .all(|a| a["error_class"] == "hub_relay_credential_unavailable")
            );
        }
    }
    #[test]
    fn ocx_cache_is_account_observation_not_model_inventory() {
        let p = std::env::temp_dir().join(format!("hx-ocx-read-{}.json", std::process::id()));
        std::fs::write(&p,r#"{"quotas":{"fixture":{"updatedAt":10000,"shortPercent":3,"weeklyPercent":19},"old":{"updatedAt":1,"weeklyPercent":55},"dead":{"updatedAt":1,"weeklyPercent":55}}}"#).unwrap();
        let q = ocx(&p, 310_000).unwrap();
        // fixture is ten minutes old, old is one day old, dead is two days old.
        let stale = ocx(&p, 86_410_000).unwrap();
        std::fs::remove_file(&p).unwrap();
        assert_eq!(q.accounts.len(), 3);
        // The cache was read: that is not a failed inventory. It only never
        // says which accounts serve a model.
        assert!(q.inventory_error.is_none());
        assert_eq!(q.membership, "unreported");
        assert!(
            q.accounts
                .iter()
                .any(|a| a.used_percent == Some(19.) && a.remaining.is_none())
        );
        assert!(q.accounts.iter().any(|a| a.state == "stale"));
        assert!(q.accounts.iter().any(|a| a.age_seconds == Some(309)));
        // Freshness keeps two honest classes: minutes old vs a collector that
        // stopped a day ago. BTreeMap keeps account order stable.
        let classes: Vec<&str> = stale
            .accounts
            .iter()
            .map(|a| a.error_class.as_deref().unwrap_or(""))
            .collect();
        assert_eq!(
            classes,
            [
                "snapshot_collector_stale",
                "stale_snapshot",
                "snapshot_collector_stale"
            ]
        );
        assert!(stale.accounts.iter().all(|a| a.reset_at.is_none()));
    }
    #[tokio::test]
    async fn ocx_capacity_reports_facts_and_never_invents_model_windows() {
        // Facts are a pure function of the read pool: no store, no window.
        let missing = capacity_facts(&Pool::unknown("router_cache_unavailable"));
        assert_eq!(missing["provider"], "opencodex");
        assert_eq!(missing["state"], "unknown");
        assert_eq!(missing["error_class"], "router_cache_unavailable");
        assert_eq!(missing["model_windows"], "unavailable");
        assert!(missing["windows"].as_array().unwrap().is_empty());
        assert!(missing["used_percent"].is_null());
        // A read store gives the highest fresh account usage as the headline,
        // and membership stays explicitly unreported: there are no model windows.
        let mut a = BackendQuota::unknown("ocx", "call_count_unreported");
        a.state = "reported".into();
        a.used_percent = Some(39.);
        a.reset_at = Some(1_800_000_000);
        let mut b = BackendQuota::unknown("ocx", "call_count_unreported");
        b.state = "reported".into();
        b.used_percent = Some(9.);
        let stale = || {
            let mut account = BackendQuota::unknown("ocx", "snapshot_collector_stale");
            account.state = "stale".into();
            account.age_seconds = Some(86_401);
            account
        };
        let fresh = capacity_facts(&Pool {
            mode: Mode::Sum,
            accounts: vec![a, b, stale()],
            inventory_error: None,
            membership: "unreported",
        });
        assert_eq!(fresh["state"], "reported");
        assert_eq!(fresh["used_percent"], 39.);
        assert_eq!(fresh["reset_at"], 1_800_000_000);
        assert_eq!(fresh["model_membership"], "unreported");
        assert_eq!(fresh["model_windows"], "unavailable");
        assert_eq!(fresh["accounts"].as_array().unwrap().len(), 3);
        assert!(fresh["windows"].as_array().unwrap().is_empty());
        // A store whose every snapshot is stale reports no usage at all.
        let cold = capacity_facts(&Pool {
            mode: Mode::Sum,
            accounts: vec![stale()],
            inventory_error: None,
            membership: "unreported",
        });
        assert_eq!(cold["state"], "stale");
        assert_eq!(cold["accounts"][0]["age_seconds"], 86_401);
        assert_eq!(cold["error_class"], "no_fresh_account_snapshot");
        assert!(cold["used_percent"].is_null());
    }
    #[test]
    fn omni_pinned_combo_preserves_members_without_snapshots() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(r#"CREATE TABLE combos(name TEXT,data TEXT); CREATE TABLE quota_snapshots(id INTEGER PRIMARY KEY,connection_id TEXT,window_key TEXT,remaining_percentage REAL,next_reset_at TEXT,created_at TEXT);
        INSERT INTO combos VALUES('bundle','{"strategy":"round-robin","models":[{"kind":"model","allowedConnectionIds":["a","b"]},{"kind":"model","connectionId":"a"}]}');
        INSERT INTO quota_snapshots VALUES(1,'a','weekly',97,NULL,'1970-01-01T00:00:05Z');"#).unwrap();
        let q = omni(&db, "bundle", 6000).unwrap();
        assert_eq!(q.accounts.len(), 2);
        assert_eq!(q.accounts[0].used_percent, Some(3.));
        assert_eq!(q.accounts[1].state, "unknown");
        assert!(q.inventory_error.is_none());
        assert!(omni(&db, "foreign", 6000).is_err());
    }
}
