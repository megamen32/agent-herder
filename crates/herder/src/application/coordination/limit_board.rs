//! Every subscription for the page «Лимиты»: names a person understands, one
//! bar per window with the mark of time passed, and one line on top. Pure:
//! the plan readings, the cached limits and `now` are arguments.
use crate::domain::limit_period::{AHEAD_POINTS, mark, period_genitive, same_week, window_length, WEEK_SECONDS};
use serde_json::{Value, json};
use std::collections::BTreeMap;

fn title(provider: &str) -> Option<&'static str> {
    Some(match provider {
        "codex" => "ChatGPT",
        "claude" => "Claude",
        "glm" => "GLM",
        "minimax" => "MiniMax",
        _ => return None,
    })
}

/// The same window kinds as the ranking: provider seconds first, then names.
fn kind(w: &Value) -> Option<String> {
    Some(match w["limit_window_seconds"].as_u64() {
        Some(604800) => "weekly".into(),
        Some(18000) => "session".into(),
        _ => match w["window"].as_str()? {
            "interval" => "session".into(),
            name => name.into(),
        },
    })
}

fn label(kind: &str, length: Option<u64>) -> String {
    match (kind, length) {
        ("weekly", _) => "Неделя".into(),
        ("TOKENS_LIMIT", _) => "Токены".into(),
        ("CREDIT_LIMIT", _) => "Кредиты".into(),
        (_, Some(l)) if l % 3600 == 0 && l < 86400 => format!("Окно {} ч", l / 3600),
        (_, Some(l)) if l % 86400 == 0 => format!("Окно {} дн", l / 86400),
        _ => "Лимит".into(),
    }
}

/// Known plan names per account, from the cached limits.
fn plan_names(limits: &Value) -> BTreeMap<String, String> {
    limits
        .as_object()
        .into_iter()
        .flat_map(|limits| limits.values())
        .filter_map(|limit| limit["accounts"].as_object())
        .flatten()
        .filter_map(|(id, account)| Some((id.clone(), account["name"].as_str()?.to_owned())))
        .collect()
}

/// How long a reading stands in for looks that fail.
const LAST_KNOWN_MS: i64 = 3_600_000;

fn measured(row: &Value) -> bool {
    row["windows"].as_array().is_some_and(|w| !w.is_empty())
}

/// When its windows were read; the oldest one counts.
fn windows_read_at(row: &Value) -> Option<i64> {
    row["windows"].as_array().into_iter().flatten().filter_map(|w| w["observed_ms"].as_i64()).min()
}

/// Notes when every reading was made, so that a later look can tell its age.
/// A reading that names its own time (limit files do) keeps it.
pub fn stamped(mut plans: Value, now: i64) -> Value {
    let stamp = |row: &mut Value| {
        if measured(row) && row["observed_ms"].is_null() {
            row["observed_ms"] = json!(windows_read_at(row).unwrap_or(now * 1000));
        }
    };
    for plan in plans.as_array_mut().into_iter().flatten() {
        stamp(plan);
        plan["accounts"].as_array_mut().into_iter().flatten().for_each(stamp);
    }
    plans
}

fn still_holds(row: &Value, now: i64) -> bool {
    measured(row)
        && row["observed_ms"].as_i64().is_some_and(|at| now * 1000 - at < LAST_KNOWN_MS)
        && row["windows"].as_array().into_iter().flatten().all(|w| w["reset_at"].as_i64().is_none_or(|r| r > now))
}

/// A provider or one account of it that did not answer this time shows what it
/// said last, until that is an hour old or its period has ended.
pub fn with_last_known(mut plans: Value, old: &Value, now: i64) -> Value {
    for plan in plans.as_array_mut().into_iter().flatten() {
        let Some(last) = old.as_array().into_iter().flatten().find(|o| o["provider"] == plan["provider"]) else {
            continue;
        };
        let answered = |plan: &Value| measured(plan) || plan["accounts"].as_array().into_iter().flatten().any(measured);
        if !answered(plan) {
            if still_holds(last, now) {
                *plan = last.clone();
            }
            continue;
        }
        let Some(rows) = plan["accounts"].as_array_mut().filter(|rows| !rows.is_empty()) else {
            continue;
        };
        for known in last["accounts"].as_array().into_iter().flatten().filter(|row| still_holds(row, now)) {
            match rows.iter().position(|row| row["backend_id"] == known["backend_id"]) {
                Some(at) if !measured(&rows[at]) => rows[at] = known.clone(),
                Some(_) => {}
                // The same subscription may answer under another id: its plan is there then.
                None if rows.iter().any(|row| measured(row) && row["plan_type"] == known["plan_type"]) => {}
                None => rows.push(known.clone()),
            }
        }
    }
    plans
}

fn windows(row: &Value, now: i64) -> Vec<Value> {
    let list = row["windows"]
        .as_array()
        .filter(|w| !w.is_empty())
        .or_else(|| row["pool"]["windows"].as_array());
    // The tightest reading of each kind: MiniMax reports one per model.
    let mut tightest = BTreeMap::<String, (f64, &Value)>::new();
    for w in list.into_iter().flatten() {
        let (Some(kind), Some(used)) = (kind(w), w["used_percent"].as_f64()) else {
            continue;
        };
        let used = if w["limit_reached"] == true { 100. } else { used };
        let entry = tightest.entry(kind).or_insert((used, w));
        if used > entry.0 {
            *entry = (used, w);
        }
    }
    let mut out: Vec<_> = tightest
        .into_iter()
        .map(|(kind, (used, w))| {
            let length = window_length(w).or(match kind.as_str() {
                "weekly" => Some(crate::domain::limit_period::WEEK_SECONDS),
                "session" => Some(crate::domain::limit_period::SESSION_SECONDS),
                _ => None,
            });
            let reset = w["reset_at"].as_i64();
            let mut bar = mark(used, reset, length, now);
            bar["name"] = json!(label(&kind, length));
            bar["resetAt"] = json!(reset.filter(|r| *r > now));
            bar
        })
        .collect();
    out.sort_by_key(|w| w["periodSeconds"].as_u64().unwrap_or(u64::MAX));
    out
}

fn closed(row: &Value) -> bool {
    matches!(row["error_class"].as_str(), Some("auth" | "insufficient_balance"))
}

/// One entry per account (or per provider when no account is listed).
pub fn subscriptions(
    plans: &Value,
    limits: &Value,
    account_plans: &BTreeMap<String, String>,
    names: &[(String, i64)],
    now: i64,
) -> Vec<Value> {
    let known = plan_names(limits);
    let mut out = Vec::new();
    for plan in plans.as_array().into_iter().flatten() {
        let provider = plan["provider"].as_str().unwrap_or_default();
        let Some(title) = title(provider) else { continue };
        let rows = plan["accounts"]
            .as_array()
            .filter(|rows| !rows.is_empty() && (!measured(plan) || rows.iter().any(measured)))
            .map(Vec::as_slice)
            .unwrap_or(std::slice::from_ref(plan));
        for row in rows {
            let id = row["backend_id"].as_str().unwrap_or(provider);
            let bars = windows(row, now);
            let name = known
                .get(id)
                .or_else(|| account_plans.get(id))
                .cloned()
                .or_else(|| row["plan_type"].as_str().map(str::to_lowercase))
                .or_else(|| (rows.len() == 1).then(|| plan["plan_type"].as_str().map(str::to_lowercase)).flatten());
            if bars.is_empty() && name.is_none() && closed(row) {
                continue;
            }
            // Only GPT accounts are told apart by the moment their week ends.
            let week = bars.iter().find(|b| b["periodSeconds"] == WEEK_SECONDS).and_then(|b| b["resetAt"].as_i64());
            let account = week.filter(|_| title == "ChatGPT").and_then(|reset| same_week(reset, names.iter().map(|(n, end)| (n.as_str(), *end))));
            out.push(json!({"id":format!("{provider}-{}", out.len() + 1),"title":title,
                "account":account,"plan":name,"known":!bars.is_empty(),"windows":bars}));
        }
    }
    out
}

fn who(sub: &Value) -> String {
    match sub["account"].as_str() {
        Some(a) => format!("{} · {a}", sub["title"].as_str().unwrap_or_default()),
        None => sub["title"].as_str().unwrap_or_default().to_owned(),
    }
}

/// One line in plain words: what most deserves a look right now.
pub fn headline(subs: &[Value]) -> String {
    let bars: Vec<(&Value, &Value)> = subs
        .iter()
        .flat_map(|s| s["windows"].as_array().into_iter().flatten().map(move |w| (s, w)))
        .collect();
    let used = |w: &Value| w["usedPercent"].as_f64().unwrap_or(0.);
    let gap = |w: &Value| w["behind"].as_f64();
    let words = |w: &Value| {
        format!(
            "прошло {:.0} % {}, потрачено {:.0} %",
            w["passedPercent"].as_f64().unwrap_or(0.),
            period_genitive(w["periodSeconds"].as_u64()),
            used(w)
        )
    };
    if let Some((s, w)) = bars.iter().filter(|(_, w)| used(w) >= 95.).max_by(|a, b| used(a.1).total_cmp(&used(b.1))) {
        return format!("{}: лимит почти исчерпан, потрачено {:.0} % {}", who(s), used(w), period_genitive(w["periodSeconds"].as_u64()));
    }
    let marked = || bars.iter().filter_map(|(s, w)| Some((*s, *w, gap(w)?)));
    if let Some((s, w, _)) = marked().filter(|(_, _, g)| *g < -AHEAD_POINTS).min_by(|a, b| a.2.total_cmp(&b.2)) {
        return format!("{} опережает время: {}", who(s), words(w));
    }
    if let Some((s, w, g)) = marked().max_by(|a, b| a.2.total_cmp(&b.2)) {
        let verb = if g > AHEAD_POINTS { "отстаёт" } else { "идёт вровень со временем" };
        return format!("{} {verb}: {}", who(s), words(w));
    }
    if subs.is_empty() {
        "Подписки пока не прочитаны".into()
    } else {
        "Сколько времени прошло, неизвестно: подписки не сообщили дату сброса".into()
    }
}

/// The answer of the page: every subscription and the line on top.
pub fn board(plans: &Value, limits: &Value, account_plans: &BTreeMap<String, String>, names: &[(String, i64)], now: i64) -> Value {
    let subs = subscriptions(plans, limits, account_plans, names, now);
    json!({"headline":headline(&subs),"subscriptions":subs})
}

/// The length of a cached limit's week; a file from before it was kept means 7 days.
pub fn week_period(limit: &Value) -> Option<u64> {
    limit["weekPeriodSeconds"]
        .as_u64()
        .or(Some(crate::domain::limit_period::WEEK_SECONDS))
}

/// The weekly mark of every account in a cached limit, for «Кому раздавать дела».
pub fn with_account_marks(limit: &mut Value, now: i64) {
    let period = week_period(limit);
    for account in limit["accounts"].as_object_mut().into_iter().flat_map(|a| a.values_mut()) {
        if let Some(left) = account["weekLeft"].as_f64() {
            account["weekMark"] = mark(100. - left, account["weekReset"].as_i64(), period, now);
        }
    }
}

#[cfg(test)]
#[path = "limit_board_tests.rs"]
mod tests;
