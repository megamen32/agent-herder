//! Every subscription for the page «Лимиты»: names a person understands, one
//! bar per window with the mark of time passed, and one line on top. Pure:
//! the plan readings, the cached limits and `now` are arguments.
use crate::domain::limit_period::{AHEAD_POINTS, mark, period_genitive, window_length};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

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

/// Owner's aliases and known plan names per account, from the cached limits:
/// a key `alias/model` lists the accounts that alias reaches.
fn names(limits: &Value) -> (BTreeMap<String, BTreeSet<String>>, BTreeMap<String, String>) {
    let (mut aliases, mut plans) = (BTreeMap::<String, BTreeSet<String>>::new(), BTreeMap::new());
    for (key, limit) in limits.as_object().into_iter().flatten() {
        let alias = key.split_once('/').map(|(a, _)| a).filter(|a| !a.is_empty());
        for (id, account) in limit["accounts"].as_object().into_iter().flatten() {
            if let Some(alias) = alias {
                aliases.entry(id.clone()).or_default().insert(alias.to_owned());
            }
            if let Some(name) = account["name"].as_str() {
                plans.insert(id.clone(), name.to_owned());
            }
        }
    }
    (aliases, plans)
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
    now: i64,
) -> Vec<Value> {
    let (aliases, known) = names(limits);
    let mut out = Vec::new();
    for plan in plans.as_array().into_iter().flatten() {
        let provider = plan["provider"].as_str().unwrap_or_default();
        let Some(title) = title(provider) else { continue };
        let measured = |row: &Value| row["windows"].as_array().is_some_and(|w| !w.is_empty());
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
            let account = aliases.get(id).map(|a| a.iter().cloned().collect::<Vec<_>>().join(", "));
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
pub fn board(plans: &Value, limits: &Value, account_plans: &BTreeMap<String, String>, now: i64) -> Value {
    let subs = subscriptions(plans, limits, account_plans, now);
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
