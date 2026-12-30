//! Every subscription for the page «Лимиты»: names a person understands, one
//! bar per window with the mark of time passed, and one line on top. Pure:
//! the plan readings, the cached limits and `now` are arguments.
use crate::application::account_names::{Account, Names, identify};
use crate::domain::limit_period::{AHEAD_POINTS, mark, period_genitive, same_week, window_length};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// The name of a provider's plan a person knows.
pub fn title(provider: &str) -> Option<&'static str> {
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

/// The last reading, with what the provider said this time about access: the
/// bars stay on the page, but a refused account gets no work.
fn kept(last: &Value, now: &Value) -> Value {
    let mut row = last.clone();
    match unavailable_reason(now) {
        Some(reason) => row["refused"] = json!(reason),
        None => drop(row.as_object_mut().and_then(|row| row.remove("refused"))),
    }
    row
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
                let mut kept = last.clone();
                for row in kept.get_mut("accounts").and_then(Value::as_array_mut).into_iter().flatten() {
                    let now = plan["accounts"].as_array().into_iter().flatten().find(|new| new["backend_id"] == row["backend_id"]);
                    *row = self::kept(row, now.unwrap_or(&Value::Null));
                }
                *plan = kept;
            }
            continue;
        }
        let Some(rows) = plan["accounts"].as_array_mut().filter(|rows| !rows.is_empty()) else {
            continue;
        };
        for known in last["accounts"].as_array().into_iter().flatten().filter(|row| still_holds(row, now)) {
            match rows.iter().position(|row| row["backend_id"] == known["backend_id"]) {
                Some(at) if !measured(&rows[at]) => rows[at] = kept(known, &rows[at]),
                Some(_) => {}
                // The same subscription may answer under another id: its plan is there then.
                None if rows.iter().any(|row| measured(row) && row["plan_type"] == known["plan_type"]) => {}
                None => rows.push(kept(known, &Value::Null)),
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

/// The account's name in the settings of the proxy. Only GPT accounts are told
/// apart so, by the moment their week ends.
pub fn known_name<'a>(provider: &str, row: &Value, names: &'a [(String, i64)]) -> Option<&'a str> {
    let reset = row["windows"].as_array()?.iter().filter_map(|w| w["reset_at"].as_i64()).max()?;
    (title(provider) == Some("ChatGPT")).then(|| same_week(reset, names.iter().map(|(n, end)| (n.as_str(), *end)))).flatten()
}

/// A definitive denial, not a transient failure to read a limit.
pub(super) fn unavailable_reason(row: &Value) -> Option<&str> {
    row["refused"].as_str().or(row["error_class"].as_str()).filter(|reason| matches!(*reason, "auth" | "no_active_plan" | "insufficient_balance"))
}

/// Why the bars of an account are missing, for its owner.
fn reason(row: &Value) -> &'static str {
    match row["error_class"].as_str().unwrap_or_default() {
        "auth" => "Ключ больше не подходит",
        "insufficient_balance" => "Деньги на счёте кончились",
        "no_active_plan" => "На этом ключе нет подписки",
        "timeout" | "provider_unreachable" | "provider_http_error" => "Провайдер сейчас не ответил",
        _ => "Остаток неизвестен",
    }
}

/// One entry per account (or per provider when no account is listed), with
/// whose it is. The entry is for the page and tells no e-mail.
fn entries(
    plans: &Value,
    limits: &Value,
    account_plans: &BTreeMap<String, String>,
    names: &[(String, i64)],
    own: &Names,
    now: i64,
) -> Vec<(Value, Account)> {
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
            // A key that does not work and has no name says nothing to anybody.
            let useless = closed(row) || (row["error_class"] == "no_active_plan" && rows.iter().any(measured));
            if bars.is_empty() && name.is_none() && row["name"].is_null() && useless {
                continue;
            }
            let whose = identify(own, provider, row, known_name(provider, row, names));
            let mut entry = json!({"id":format!("{provider}-{}", out.len() + 1),"title":title,"accountId":whose.id,
                "account":whose.name(),"plan":name,"known":!bars.is_empty(),"windows":bars});
            if bars.is_empty() {
                entry["reason"] = json!(reason(row));
            }
            out.push((entry, whose));
        }
    }
    out
}

/// The measured rates under the names the bars have.
pub fn named_rates(mut rates: Value, subs: &Value) -> Value {
    for rate in rates.as_array_mut().into_iter().flatten() {
        if let Some(sub) = subs.as_array().into_iter().flatten().find(|s| s["accountId"] == rate["accountId"]) {
            rate["title"] = json!(who(sub));
        }
    }
    rates
}

#[test]
fn rates_carry_the_name_of_their_bars() {
    let subs = json!([{"title":"GLM","accountId":"glm:key-1","account":"Главный"}]);
    let rates = named_rates(json!([{"title":"GLM","accountId":"glm:key-1"},{"title":"Claude","accountId":"claude:claude"}]), &subs);
    assert_eq!((&rates[0]["title"], &rates[1]["title"]), (&json!("GLM · Главный"), &json!("Claude")));
}

/// Keep two significant digits at most, without reporting fractions of a token.
fn round_tokens(raw: f64) -> Option<u64> {
    if !raw.is_finite() || raw < 0. {
        return None;
    }
    let step = if raw >= 100. {
        10_f64.powf(raw.log10().floor() - 1.)
    } else {
        1.
    };
    let rounded = (raw / step).round() * step;
    (rounded < u64::MAX as f64).then_some(rounded as u64)
}

/// Add weekly estimates only for an unambiguous account ID on both sides.
pub fn with_left(subs: &mut Value, rates: &Value, medium_costs: &Value, now: i64) {
    let Some(subs) = subs.as_array_mut() else { return };
    let mut counts = BTreeMap::<String, usize>::new();
    for id in subs.iter().filter_map(|sub| sub["accountId"].as_str()) {
        *counts.entry(id.to_owned()).or_default() += 1;
    }
    for sub in subs {
        let Some(fields) = sub.as_object_mut() else { continue };
        fields.remove("left");
        let (Some(id), Some(windows)) = (
            fields.get("accountId").and_then(Value::as_str),
            fields.get("windows").and_then(Value::as_array),
        ) else { continue };
        let Some(week) = windows.iter().find(|w| {
            w["name"] == "Неделя" && w["resetAt"].as_i64().is_some_and(|at| at > now)
        }) else { continue };
        let Some(used) = week["usedPercent"].as_f64().filter(|n| (0. ..=100.).contains(n)) else { continue };
        let rest = 100. - used;
        if id.is_empty() || counts.get(id) != Some(&1) {
            continue;
        }
        let mut matching = rates.as_array().into_iter().flatten()
            .filter(|rate| rate["accountId"].as_str() == Some(id));
        let (Some(rate), None) = (matching.next(), matching.next()) else { continue };
        let Some(models) = rate["models"].as_array() else { continue };
        let left: Vec<_> = models.iter().filter_map(|rate| {
            if !matches!(rate["level"].as_str(), Some("good" | "rough")) {
                return None;
            }
            let model = rate["model"].as_str()?;
            let per_percent = rate["tokensPerPercent"].as_f64().filter(|n| *n > 0.)?;
            let tokens = round_tokens(per_percent * rest)?;
            let mut estimate = json!({"model":model,"tokens":tokens});
            if let Some((usd_per_percent, cost)) = rate["dollarsPerPercent"]
                .as_f64().filter(|n| *n > 0.)
                .zip(medium_costs[model].as_f64().filter(|n| *n > 0.))
            {
                let items = (usd_per_percent * rest / cost).floor();
                if (0. ..u64::MAX as f64).contains(&items) {
                    estimate["items"] = json!(items as u64);
                }
            }
            Some(estimate)
        }).collect();
        if !left.is_empty() {
            fields.insert("left".into(), json!(left));
        }
    }
}

/// The accounts for their owner alone: with the e-mail.
pub fn accounts(plans: &Value, names: &[(String, i64)], own: &Names, now: i64) -> Vec<Value> {
    entries(plans, &Value::Null, &BTreeMap::new(), names, own, now)
        .into_iter()
        .map(|(entry, a)| json!({"id":a.id,"title":entry["title"],"name":a.own,"alias":a.alias,"email":a.email}))
        .collect()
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
pub fn board(plans: &Value, limits: &Value, account_plans: &BTreeMap<String, String>, names: &[(String, i64)], own: &Names, now: i64) -> Value {
    let subs: Vec<Value> = entries(plans, limits, account_plans, names, own, now).into_iter().map(|(entry, _)| entry).collect();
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
