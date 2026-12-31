//! Limit readings that a small job outside herder copies into files
//! (`<herder state>/limit-readings/*.json`, format in docs/limit-readings.md).
//! Each fresh file adds account rows to the plan of its provider; a broken or
//! stale file is as if there were no file.
use crate::application::account_names;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
    sync::Mutex,
};

const FRESH_MS: i64 = 10 * 60 * 1000;
/// Clocks of two machines differ a little; more than this is a future time.
const SKEW_MS: i64 = 60 * 1000;
const SAME_RESET_SECONDS: i64 = 10 * 60;
const WEEK_SECONDS: u64 = 604_800;
const MAX_FILES: usize = 16;
const MAX_BYTES: u64 = 16 * 1024;

type Outcome = Result<(String, Vec<Value>), &'static str>;

fn valid_id(text: &str) -> bool {
    !text.is_empty()
        && text.len() <= 64
        && text.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'-' | b'_' | b'.'))
}

/// Pure: one window of a file account, or nothing when it says nothing true now.
/// A window observed more than ten minutes ago is dropped, except a week that
/// has not ended: the percent of an account that rests cannot change by itself.
fn window(w: &Value, file_ms: i64, now_ms: i64) -> Option<Value> {
    let used = w["used_percent"].as_f64().filter(|p| (0.0..=100.0).contains(p))?;
    let reset = w["reset_at"].as_i64();
    let observed = w["observed_ms"].as_i64().unwrap_or(file_ms);
    if observed > now_ms + SKEW_MS || reset.is_some_and(|r| r.saturating_mul(1000) <= now_ms) {
        return None;
    }
    let seconds = w["limit_window_seconds"].as_u64();
    let name = w["window"].as_str().filter(|n| valid_id(n));
    let weekly = seconds == Some(WEEK_SECONDS) || (seconds.is_none() && name == Some("weekly"));
    if now_ms - observed > FRESH_MS && !(weekly && reset.is_some()) {
        return None;
    }
    let name = name.or(weekly.then_some("weekly"))?;
    Some(json!({"window": name, "limit_window_seconds": seconds, "used_percent": used,
        "reset_at": reset, "limit_reached": used >= 100.0,
        "observed_ms": observed, "age_seconds": (now_ms - observed).max(0) / 1000}))
}

fn account(a: &Value, file_ms: i64, now_ms: i64) -> Option<Value> {
    let id = a["id"].as_str().filter(|id| valid_id(id))?;
    let windows: Vec<Value> = a["windows"]
        .as_array()?
        .iter()
        .take(16)
        .filter_map(|w| window(w, file_ms, now_ms))
        .collect();
    let used = |w: &Value| w["used_percent"].as_f64().unwrap_or_default();
    let head = windows.iter().max_by(|x, y| used(x).total_cmp(&used(y)))?;
    Some(json!({"backend_id": format!("file-{id}"), "primary": false, "source": "limit_file",
        "plan_type": a["plan_type"].as_str(), "state": "reported", "error_class": null,
        "used_percent": head["used_percent"], "reset_at": head["reset_at"],
        "limit_reached": windows.iter().any(|w| w["limit_reached"] == true), "allowed": null,
        "windows": windows}))
}

/// Pure: the e-mails a file names, for the owner's page only.
fn mails(file: &Value) -> account_names::Found {
    let provider = file["provider"].as_str().unwrap_or_default();
    file["accounts"].as_array().into_iter().flatten().take(32)
        .filter_map(|a| Some((format!("{provider}:file-{}", a["id"].as_str().filter(|id| valid_id(id))?), account_names::email(a["email"].as_str()?)?)))
        .collect()
}

/// Pure: the provider and account rows one file adds, or why it adds nothing.
/// The freshness of the file is its top `observed_ms`.
pub fn accounts(file: &Value, now_ms: i64) -> Outcome {
    let observed = file["observed_ms"].as_i64().ok_or("no_observed_ms")?;
    if observed > now_ms + SKEW_MS {
        return Err("future_time");
    }
    if now_ms - observed > FRESH_MS {
        return Err("stale");
    }
    let provider = file["provider"].as_str().filter(|p| valid_id(p)).ok_or("no_provider")?;
    let list = file["accounts"].as_array().filter(|a| a.len() <= 32).ok_or("no_accounts")?;
    let rows: Vec<Value> = list.iter().filter_map(|a| account(a, observed, now_ms)).collect();
    if rows.is_empty() {
        return Err("no_valid_window");
    }
    Ok((provider.to_owned(), rows))
}

fn plan_key(row: &Value) -> String {
    row["plan_type"]
        .as_str()
        .unwrap_or_default()
        .chars()
        .filter(char::is_ascii_alphanumeric)
        .collect::<String>()
        .to_lowercase()
}

fn resets(row: &Value) -> impl Iterator<Item = i64> + '_ {
    row["windows"].as_array().into_iter().flatten().filter_map(|w| w["reset_at"].as_i64())
}

/// An account read directly wins over the file when plan and reset agree.
fn same(seen: &Value, row: &Value) -> bool {
    seen["backend_id"] == row["backend_id"]
        || (!plan_key(row).is_empty()
            && plan_key(seen) == plan_key(row)
            && resets(seen).any(|a| resets(row).any(|b| (a - b).abs() <= SAME_RESET_SECONDS)))
}

/// Pure: the plan with the file accounts appended. The headline, windows and
/// pool stay; a plan without account rows first gets its own reading as a row.
pub fn join(mut plan: Value, rows: &[Value]) -> Value {
    let mut accounts = plan["accounts"].as_array().filter(|a| !a.is_empty()).cloned().unwrap_or_default();
    if accounts.is_empty() {
        accounts.push(json!({"backend_id": plan["backend_id"], "primary": true,
            "state": plan["state"], "error_class": plan["error_class"],
            "used_percent": plan["used_percent"], "reset_at": plan["reset_at"],
            "limit_reached": plan["limit_reached"], "allowed": plan["allowed"],
            "windows": plan["windows"], "plan_type": plan["plan_type"]}));
    }
    let before = accounts.len();
    for row in rows {
        if !accounts.iter().any(|seen| same(seen, row)) {
            accounts.push(row.clone());
        }
    }
    if accounts.len() > before {
        plan["accounts"] = json!(accounts);
    }
    plan
}

/// Pure: one journal line per file whose state changed since the last pass.
fn changes(previous: &BTreeMap<String, String>, current: &BTreeMap<String, String>) -> Vec<String> {
    let changed = current
        .iter()
        .filter(|(name, state)| previous.get(*name) != Some(*state))
        .map(|(name, state)| format!("limit-readings: {name}: {state}"));
    let gone = previous
        .keys()
        .filter(|name| !current.contains_key(*name))
        .map(|name| format!("limit-readings: {name}: gone"));
    changed.chain(gone).collect()
}

pub fn dir() -> Option<PathBuf> {
    std::env::var_os("AGENT_HERDER_LIMIT_READINGS_DIR").map(PathBuf::from).or_else(|| {
        Some(PathBuf::from(std::env::var_os("HOME")?).join(".local/state/agent-herder/limit-readings"))
    })
}

/// At most sixteen regular `.json` files of 16 KB; nothing else is opened.
pub fn read(dir: &Path, now_ms: i64, found: &mut account_names::Found) -> Vec<(String, Outcome)> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut paths: Vec<PathBuf> = entries
        .take(1024)
        .filter_map(|e| Some(e.ok()?.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    paths.sort();
    paths.truncate(MAX_FILES);
    paths
        .into_iter()
        .map(|path| {
            let name = path.file_name().unwrap_or_default().to_string_lossy().into_owned();
            let outcome = super::opencodex_live_quota::read_small(&path, MAX_BYTES)
                .ok_or("unreadable_or_too_big")
                .and_then(|text| serde_json::from_str::<Value>(&text).map_err(|_| "broken"))
                .and_then(|file| {
                    found.extend(mails(&file));
                    accounts(&file, now_ms)
                });
            (name, outcome)
        })
        .collect()
}

/// Joins every fresh file to the plan of its provider.
pub fn apply(plans: &mut [Value]) {
    let Some(dir) = dir() else { return };
    let now_ms = chrono::Utc::now().timestamp_millis();
    let mut found = account_names::Found::new();
    let outcomes = read(&dir, now_ms, &mut found);
    account_names::remember("files", found);
    static SEEN: Mutex<BTreeMap<String, String>> = Mutex::new(BTreeMap::new());
    let current: BTreeMap<String, String> = outcomes
        .iter()
        .map(|(name, o)| (name.clone(), o.as_ref().map_or_else(|r| (*r).to_owned(), |_| "ok".to_owned())))
        .collect();
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    for line in changes(&seen, &current) {
        crate::qlog!("{line}");
    }
    *seen = current;
    for plan in plans.iter_mut() {
        let provider = plan["provider"].as_str().unwrap_or_default().to_owned();
        let rows: Vec<Value> = outcomes
            .iter()
            .filter_map(|(_, o)| o.as_ref().ok())
            .filter(|(p, _)| *p == provider)
            .flat_map(|(_, rows)| rows.iter().cloned())
            .collect();
        if !rows.is_empty() {
            *plan = join(std::mem::take(plan), &rows);
        }
    }
}

#[cfg(test)]
#[path = "limit_files_tests.rs"]
mod tests;
