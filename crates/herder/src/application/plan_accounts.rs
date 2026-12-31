//! Coding-plan quota windows that the local OmniRoute router already keeps per
//! account. The provider's own quota endpoint answers only for the one key
//! herder holds; OmniRoute polls every connected account, so its snapshots are
//! the fact for the pool. Keys never leave this module, e-mails only into
//! `account_names`: accounts are published by an opaque `backend_id`.
use super::read_cache::{self, Memo, sqlite_files};
use super::router_quota::{backend_id, path};
use chrono::DateTime;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    sync::OnceLock,
    time::{Duration, Instant},
};

/// OmniRoute refreshes snapshots about every five minutes; three missed
/// refreshes make a window stale rather than a fact.
const FRESH_MS: i64 = 900_000;
const MAX_ACCOUNTS: usize = 64;

#[derive(Debug, Clone, PartialEq)]
pub struct Account {
    pub id: String,
    pub status: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Snapshot {
    pub connection_id: String,
    pub window_key: String,
    pub remaining_percent: Option<f64>,
    pub exhausted: bool,
    pub next_reset_at: Option<String>,
    pub created_at: String,
}

/// "session (5h)" and "session" name the same window across OmniRoute versions.
fn window_name(key: &str) -> &str {
    key.split(" (").next().unwrap_or(key).trim()
}

fn round(v: f64) -> f64 {
    (v * 10.).round() / 10.
}
/// Sustainable account-window consumption, in percentage points per hour.
pub(crate) fn remaining_percent_per_hour(
    left: f64,
    reset_ms: Option<i64>,
    now_ms: i64,
) -> Option<f64> {
    let duration = reset_ms?.checked_sub(now_ms)?;
    (duration > 0 && left.is_finite() && left >= 0.0)
        .then(|| left / (duration as f64 / 3_600_000.))
        .filter(|rate| rate.is_finite())
}
pub(crate) fn remaining_sum(remaining: &[(String, f64)]) -> f64 {
    remaining.iter().map(|(_, value)| value).sum()
}
pub(crate) fn best_account(
    remaining: &[(String, f64)],
    blocked: &std::collections::HashSet<String>,
) -> Option<String> {
    remaining
        .iter()
        .filter(|(id, _)| !blocked.contains(id))
        .max_by(|a, b| a.1.total_cmp(&b.1))
        .map(|(id, _)| id.clone())
}

fn millis(stamp: &str) -> Option<i64> {
    DateTime::parse_from_rfc3339(stamp)
        .ok()
        .map(|t| t.timestamp_millis())
}

/// The two explicit balance-blocking statuses are the same eligibility fact.
pub(crate) fn is_insufficient_balance(status: Option<&str>) -> bool {
    matches!(status, Some("credits_exhausted" | "insufficient_balance"))
}

/// What the router's own connection test says about an account that has no
/// fresh window.
fn status_class(status: Option<&str>) -> &'static str {
    match status.unwrap_or_default() {
        "expired" | "banned" | "unauthorized" | "invalid" => "auth",
        status if is_insufficient_balance(Some(status)) => "insufficient_balance",
        "error" | "unavailable" => "provider_error",
        _ => "no_fresh_account_snapshot",
    }
}

/// Pure summary of one provider's accounts. `None` when the router holds no
/// active account for the provider, so the plan endpoint's answer stands alone.
pub fn summarize(
    provider: &str,
    accounts: &[Account],
    snapshots: &[Snapshot],
    now_ms: i64,
) -> Option<Value> {
    if accounts.is_empty() {
        return None;
    }
    let mut rows = Vec::new();
    // window name -> ((account, used) per account, earliest reset, exhausted count)
    type Entry = (Vec<(String, f64)>, Option<i64>, usize);
    let mut pool: BTreeMap<String, Entry> = BTreeMap::new();
    let mut reported = 0;
    let mut observed_ms = None;
    let mut limited = 0;
    let mut classes = Vec::new();
    // Accounts with any exhausted window are never the routing pick.
    let mut blocked = std::collections::HashSet::new();
    for account in accounts {
        let id = backend_id("omni", &account.id);
        let status = status_class(account.status.as_deref());
        let mut latest: BTreeMap<&str, &Snapshot> = BTreeMap::new();
        for s in snapshots.iter().filter(|s| s.connection_id == account.id) {
            let name = window_name(&s.window_key);
            if latest
                .get(name)
                .is_none_or(|old| millis(&old.created_at) < millis(&s.created_at))
            {
                latest.insert(name, s);
            }
        }
        let mut windows = Vec::new();
        let mut hit = false;
        for (name, s) in latest {
            let fresh = millis(&s.created_at)
                .is_some_and(|t| (0..=FRESH_MS).contains(&now_ms.saturating_sub(t)));
            let reset = s.next_reset_at.as_deref().and_then(millis);
            let Some(left) = s.remaining_percent.filter(|p| p.is_finite() && *p <= 100.0) else {
                continue;
            };
            if !fresh || reset.is_some_and(|r| r <= now_ms) {
                continue;
            }
            let used = 100. - left;
            let exhausted = s.exhausted || left <= 0.;
            hit |= exhausted;
            if !matches!(status, "auth" | "insufficient_balance") {
                observed_ms = observed_ms.max(millis(&s.created_at));
                let entry = pool.entry(name.to_owned()).or_default();
                entry.0.push((id.clone(), used));
                entry.1 = match (entry.1, reset) {
                    (Some(a), Some(b)) => Some(a.min(b)),
                    (a, b) => a.or(b),
                };
                entry.2 += usize::from(exhausted);
            }
            windows.push(
                json!({"window":name,"used_percent":used,"remaining_percent":left,
                "remaining_percent_per_hour":remaining_percent_per_hour(left, reset, now_ms),
                "reset_at":reset.map(|r| r / 1000),"limit_reached":exhausted}),
            );
        }
        let class = (windows.is_empty() || matches!(status, "auth" | "insufficient_balance"))
            .then_some(status);
        if let Some(c) = class {
            classes.push(c);
        } else {
            reported += 1;
            limited += usize::from(hit);
        }
        if hit
            || matches!(
                status_class(account.status.as_deref()),
                "auth" | "insufficient_balance"
            )
        {
            blocked.insert(id.clone());
        }
        rows.push(json!({
            "backend_id": id,
            "state": if class.is_some() { "unknown" } else { "reported" },
            "error_class": class,
            "limit_reached": class.is_none().then_some(hit),
            "windows": windows,
        }));
    }
    let windows: Vec<Value> = pool
        .iter()
        .map(|(name, (used, reset, exhausted))| {
            let mean = used.iter().map(|(_, u)| u).sum::<f64>() / used.len() as f64;
            // The pool's stock is the sum over accounts (two accounts at 90%
            // left hold 180 account-percent); a caller routes to the account
            // with the most left, never to an exhausted one.
            let remaining: Vec<_> = used
                .iter()
                .map(|(id, value)| (id.clone(), (100.0 - value).max(0.0)))
                .collect();
            let left = remaining_sum(&remaining);
            let best = best_account(&remaining, &blocked);
            json!({"window":name,"used_percent":round(mean),"reset_at":reset.map(|r| r / 1000),
                "accounts":used.len(),"exhausted_accounts":exhausted,
                "remaining_sum_percent":round(left),"partial":used.len() < accounts.len(),"best_backend_id":best})
        })
        .collect();
    let mut out = json!({
        "provider": provider, "source": "omniroute", "state": "unknown",
        "error_class": null, "used_percent": null, "reset_at": null,
        "limit_reached": null, "allowed": null, "windows": windows, "accounts": rows,
    });
    if reported > 0 {
        out["observed_ms"] = json!(observed_ms);
        out["state"] = json!("reported");
        // An account the router cannot read now may still have room; one
        // whose key or balance is gone cannot serve and does not count.
        let unread = classes
            .iter()
            .any(|c| matches!(*c, "no_fresh_account_snapshot" | "provider_error"));
        out["limit_reached"] = if unread {
            Value::Null
        } else {
            json!(limited == reported)
        };
        let lead = windows
            .iter()
            .find(|w| w["window"] == "session")
            .or_else(|| windows.first());
        if let Some(w) = lead {
            out["used_percent"] = w["used_percent"].clone();
            out["reset_at"] = w["reset_at"].clone();
            out["remaining_sum_percent"] = w["remaining_sum_percent"].clone();
            out["partial"] = w["partial"].clone();
        }
        // The lead window's pick, else any window's: windows refresh apart,
        // so the only fresh reading of an unspent account may be weekly.
        out["best_backend_id"] = lead
            .map(|w| w["best_backend_id"].clone())
            .filter(|b| !b.is_null())
            .or_else(|| {
                windows
                    .iter()
                    .map(|w| w["best_backend_id"].clone())
                    .find(|b| !b.is_null())
            })
            .unwrap_or(Value::Null);
    } else {
        // One shared reason when every account agrees, else the generic one.
        let first = classes
            .first()
            .copied()
            .unwrap_or("no_fresh_account_snapshot");
        let same = classes.iter().all(|c| *c == first);
        out["error_class"] = json!(if same {
            first
        } else {
            "no_fresh_account_snapshot"
        });
    }
    Some(out)
}

/// The direct plan reading stands when it reports; otherwise the router's
/// account windows do, with the plan endpoint's reason kept beside them.
pub fn merge(direct: Value, pool: Option<Value>) -> Value {
    let Some(mut pool) = pool else {
        return direct;
    };
    if direct["state"] != "reported" && pool["state"] == "reported" {
        // Live per-account rows are the freshest per-key facts; keep them on
        // the reporting snapshot row instead of its own snapshot rows.
        if direct["accounts"].as_array().is_some_and(|a| !a.is_empty()) {
            pool["accounts"] = direct["accounts"].clone();
        }
        pool["plan_api_error"] = direct["error_class"].clone();
        return pool;
    }
    // The plan API's own windows stay as they are; the router's pool
    // summary rides beside them. Live per-account rows (plan_pool) stay at
    // the top level: the router's snapshot rows describe the same keys.
    let mut out = direct;
    out["source"] = json!("plan_api");
    if out["accounts"].as_array().is_none_or(|a| a.is_empty()) {
        out["accounts"] = pool["accounts"].take();
    }
    out["pool"] = json!({
        "state": pool["state"], "error_class": pool["error_class"],
        "windows": pool["windows"], "limit_reached": pool["limit_reached"],
        "remaining_sum_percent": pool["remaining_sum_percent"],
        "partial": pool["partial"],
        "best_backend_id": pool["best_backend_id"],
    });
    out
}

fn load(db: &Connection, provider: &str) -> rusqlite::Result<(Vec<Account>, Vec<Snapshot>)> {
    let mut stmt = db.prepare(
        "SELECT id, test_status FROM provider_connections WHERE provider=?1 AND is_active=1 ORDER BY priority, id LIMIT ?2",
    )?;
    let accounts = stmt
        .query_map(rusqlite::params![provider, MAX_ACCOUNTS as i64], |r| {
            Ok(Account {
                id: r.get(0)?,
                status: r.get(1)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    let mut stmt = db.prepare(
        "SELECT connection_id, window_key, remaining_percentage, CAST(coalesce(is_exhausted,0) AS INTEGER), next_reset_at, created_at
         FROM quota_snapshots WHERE id IN (SELECT max(id) FROM quota_snapshots
           WHERE provider=?1 AND connection_id IN (SELECT id FROM provider_connections WHERE provider=?1 AND is_active=1)
           GROUP BY connection_id, window_key) LIMIT 512",
    )?;
    let snapshots = stmt
        .query_map([provider], |r| {
            Ok(Snapshot {
                connection_id: r.get(0)?,
                window_key: r.get(1)?,
                remaining_percent: r.get(2)?,
                exhausted: r.get::<_, Option<i64>>(3)?.unwrap_or(0) != 0,
                next_reset_at: r.get(4)?,
                created_at: r.get(5)?,
            })
        })?
        .collect::<Result<Vec<_>, _>>()?;
    Ok((accounts, snapshots))
}

/// The router names a connection by its e-mail, in one column or the other.
fn mails(db: &Connection, provider: &str) -> rusqlite::Result<super::account_names::Found> {
    db.prepare("SELECT id, coalesce(email, ''), coalesce(name, '') FROM provider_connections WHERE provider=?1 AND is_active=1")?
        .query_map([provider], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))?
        .filter_map(|row| {
            row.map(|(id, email, name)| {
                let mail = [email, name].iter().find_map(|text| super::account_names::email(text))?;
                Some((format!("{provider}:{}", backend_id("omni", &id)), mail))
            })
            .transpose()
        })
        .collect()
}

/// Effectful edge: read the router store read-only and summarize. An absent or
/// unreadable store yields `None`; it is not a fact about the provider.
type Stored = (
    Vec<Account>,
    Vec<Snapshot>,
    super::account_names::Found,
);

fn memo() -> &'static Memo<Stored> {
    static MEMO: OnceLock<Memo<Stored>> = OnceLock::new();
    MEMO.get_or_init(|| Memo::new("omniroute quota store"))
}

fn period() -> Duration {
    read_cache::settings_period("omnirouteStore", "reconcileSeconds", 1800, 60, 86400)
}

/// Cheap check of the rows this reader uses: the newest snapshot id and the
/// provider's connections. Unrelated writes (call logs) change the file but
/// not this value.
fn probe(path: &std::path::Path, provider: &'static str) -> Option<String> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    db.busy_timeout(Duration::from_millis(150)).ok()?;
    let (newest, connections): (i64, Option<String>) = db
        .query_row(
            "SELECT coalesce((SELECT max(id) FROM quota_snapshots),0),
                    (SELECT group_concat(id||':'||coalesce(test_status,''),'|')
                     FROM (SELECT id,test_status FROM provider_connections
                           WHERE provider=?1 AND is_active=1 ORDER BY id))",
            [provider],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()?;
    Some(format!("{newest}|{}", connections.unwrap_or_default()))
}

pub async fn read(provider: &'static str) -> Option<Value> {
    tokio::task::spawn_blocking(move || {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as i64;
        let file = path("OMNIROUTE_HOME", ".omniroute", "storage.sqlite")?;
        if !file.is_file() {
            return None;
        }
        let probe_path = file.clone();
        let probe = move || probe(&probe_path, provider);
        let (accounts, snapshots, mails) = memo()
            .get_with_probe(
                &format!("plan_accounts:{provider}"),
                &sqlite_files(&file),
                period(),
                Instant::now(),
                Some(&probe),
                || {
                    let db = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY)
                        .map_err(|_| ())?;
                    db.busy_timeout(Duration::from_millis(150)).map_err(|_| ())?;
                    let (accounts, snapshots) = load(&db, provider).map_err(|_| ())?;
                    let found = mails(&db, provider).unwrap_or_default();
                    Ok::<Stored, ()>((accounts, snapshots, found))
                },
            )
            .ok()?;
        super::account_names::remember(&format!("{provider}/router"), mails);
        summarize(provider, &accounts, &snapshots, now)
    })
    .await
    .ok()
    .flatten()
}

#[cfg(test)]
#[path = "plan_accounts_tests.rs"]
mod tests;
