//! Edge: the recorded requests, and the titles the harnesses keep.
use super::{Facts, Limit, Session, ask, report, web};
use crate::{
    adapters::worker_usage,
    application::{coordination::channel_store::ChannelStore, limit_history, limit_history::Reading},
};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    fs,
    path::PathBuf,
    sync::Mutex,
    time::{Duration, Instant},
};

const WEEK_MS: i64 = 604_800_000;

/// Where everything lies.
pub struct Places {
    pub home: PathBuf,
    /// `limit-history.sqlite`.
    pub history: PathBuf,
    pub prices: PathBuf,
    pub opencode: PathBuf,
}

/// This user's own records.
fn places() -> Option<Places> {
    let (home, store) = (std::env::home_dir()?, ChannelStore::from_env()?);
    let state = store.root().parent().unwrap_or(store.root());
    Some(Places {
        history: limit_history::path(state),
        prices: store.root().join("worker-prices.json"),
        opencode: std::env::var_os("OPENCODE_DB_PATH")
            .filter(|p| !p.is_empty())
            .map_or_else(|| home.join(".local/share/opencode/opencode.db"), PathBuf::from),
        home,
    })
}

/// The answer from this user's own records.
pub fn answer(account: &str, since: Option<&str>) -> Value {
    let Some(places) = places() else {
        return failed("records_unavailable", json!({}));
    };
    let now = chrono::Utc::now();
    answer_at(&places, account, since, now.timestamp_millis(), zone(now.timestamp()))
}

/// What ran on every named account this week, in brief: for clients that keep
/// an old tool list and cannot pass `account`. Read at most every 5 minutes.
pub fn week() -> Value {
    static LAST: Mutex<Option<(Instant, Value)>> = Mutex::new(None);
    let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((at, value)) = last.as_ref()
        && at.elapsed() < Duration::from_secs(300)
    {
        return value.clone();
    }
    let value = places().map_or(Value::Null, |p| week_at(&p, chrono::Utc::now().timestamp_millis()));
    *last = Some((Instant::now(), value.clone()));
    value
}

/// `null` when no account has a name or nothing is recorded.
pub fn week_at(places: &Places, now_ms: i64) -> Value {
    let names = limit_history::names_in(&places.history);
    let mut rows: serde_json::Map<_, _> = names
        .into_iter()
        .map(|(name, _)| {
            let brief = report::brief(&answer_at(places, &name, None, now_ms, 0));
            (name, brief)
        })
        .collect();
    for (profile, account) in web_state(places).accounts {
        let week = web::report::current_week(account.week, now_ms);
        let from = web::report::week_start(week, now_ms);
        let key = format!("claude-web:{profile}");
        let mut answer = web::report::usage(&account, from, now_ms, week, 5, false);
        answer["account"] = json!(key);
        rows.insert(key, answer);
    }
    if rows.is_empty() { Value::Null } else { Value::Object(rows) }
}

fn web_state(places: &Places) -> web::State {
    places.history.parent()
        .and_then(|state| fs::File::open(state.join(web::FILE)).ok())
        .and_then(|f| serde_json::from_reader(std::io::BufReader::new(f)).ok())
        .unwrap_or_default()
}

/// Seconds the time zone of this machine is ahead of UTC; 0 when unknown.
fn zone(now: i64) -> i64 {
    // SAFETY: a zeroed `tm` is valid, and `localtime_r` writes only into it.
    unsafe {
        let mut local: libc::tm = std::mem::zeroed();
        if libc::localtime_r(&now, &mut local).is_null() { 0 } else { local.tm_gmtoff }
    }
}

fn failed(code: &str, more: Value) -> Value {
    let mut out = json!({"error": code});
    if let (Some(out), Value::Object(more)) = (out.as_object_mut(), more) {
        out.extend(more);
    }
    out
}

/// The newest reading of the longest window among those that bear `account`.
fn limit(readings: Vec<Reading>, facts: &Facts, account: &str) -> Option<Limit> {
    readings
        .into_iter()
        .filter(|r| {
            // Plan readers name an account by an id of their own: its week tells whose it is.
            let own = if r.provider == "codex" { format!("codex@{}", r.reset_at) } else { r.account.clone() };
            r.account == account || ask::name_of(&own, &facts.names) == account
        })
        .max_by_key(|r| (r.period_s, r.last_ms))
        .map(|r| Limit { used_percent: r.percent, reset_at: r.reset_at, period_s: r.period_s, plan: r.plan, seen_ms: r.last_ms })
}

pub fn answer_at(places: &Places, account: &str, since: Option<&str>, now_ms: i64, offset_s: i64) -> Value {
    if let Some(profile) = account.trim().strip_prefix("claude-web:") {
        let mut state = web_state(places);
        let Some(row) = state.accounts.remove(profile) else {
            return failed("unknown_account", json!({"accounts":state.accounts.keys().map(|id| format!("claude-web:{id}")).collect::<Vec<_>>()}));
        };
        let week = web::report::current_week(row.week, now_ms);
        let Some(from) = ask::since(since, now_ms, web::report::week_start(week, now_ms), offset_s) else {
            return failed("invalid_since", json!({}));
        };
        let mut answer = web::report::usage(&row, from, now_ms, week, 25, true);
        answer["account"] = json!(account.trim());
        return answer;
    }
    let kept = now_ms - limit_history::REQUESTS_KEPT_MS;
    let Ok(mut facts) = limit_history::account_facts(&places.history, kept) else {
        return failed("records_unavailable", json!({}));
    };
    let known = ask::known(&facts.requests, &facts.names);
    let Some(account) = ask::pick(account, &known) else {
        return failed("unknown_account", json!({"accounts": known}));
    };
    let limit = limit(limit_history::last_readings_at(&places.history).unwrap_or_default(), &facts, &account);
    // The week from the reading, else from the name; else the last seven days.
    let named = facts.names.iter().find(|n| n.name == account).map(|n| n.reset_at * 1000);
    let week = limit
        .as_ref()
        .filter(|l| l.reset_at > 0)
        .map(|l| (l.reset_at - l.period_s) * 1000)
        .or(named.map(|reset| now_ms - (now_ms - reset).rem_euclid(WEEK_MS)))
        .unwrap_or(now_ms - WEEK_MS);
    let Some(from_ms) = ask::since(since, now_ms, week, offset_s) else {
        return failed("invalid_since", json!({"expected": "reset, today, 36h, 3d or a time like 2026-12-29T00:00:00+03:00"}));
    };
    titles(places, &mut facts);
    let prices = worker_usage::load(&places.prices);
    // Only GPT weeks were measured; an account named by its reader has a colon.
    let plan = limit.as_ref().map_or("pro", |l| l.plan.as_str());
    let size = worker_usage::tier("codex", plan).and_then(|tier| worker_usage::defaults("codex")[tier].as_f64());
    let size = size.filter(|_| !account.contains(':'));
    let ask = report::Ask { account: &account, from_ms: from_ms.max(kept), now_ms, home: &places.home, plan_size: size };
    report::report(&facts, &ask, limit.as_ref(), |model| {
        ["codex", "claude", "glm", "minimax"].iter().find_map(|p| worker_usage::price(&prices, &format!("{p}/{model}")))
    })
}

/// Folders, parents and titles of OpenCode sessions and names of Codex ones.
fn titles(places: &Places, facts: &mut Facts) {
    let wanted: BTreeSet<&str> = facts.requests.iter().map(|r| r.session.as_str()).collect();
    if let Ok(db) = Connection::open_with_flags(&places.opencode, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX) {
        for table in ["session", "session_v2"] {
            let Ok(mut query) = db.prepare(&format!("SELECT id, parent_id, directory, title FROM {table}")) else { continue };
            let rows = query.query_map([], |r| {
                Ok((r.get::<_, String>(0)?, Session { parent: r.get(1)?, directory: r.get(2)?, title: r.get(3)? }))
            });
            facts.sessions.extend(rows.into_iter().flatten().flatten());
        }
    }
    let index = fs::read_to_string(places.home.join(".codex/session_index.jsonl")).unwrap_or_default();
    for row in index.lines().filter_map(|l| serde_json::from_str::<Value>(l).ok()) {
        let (Some(id), Some(name)) = (row["id"].as_str(), row["thread_name"].as_str()) else { continue };
        if let Some(session) = facts.sessions.get_mut(id).filter(|_| wanted.contains(id)) {
            session.title = name.to_owned();
        }
    }
}
