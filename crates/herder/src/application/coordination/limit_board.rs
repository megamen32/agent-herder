//! Every subscription for the page «Лимиты»: names a person understands, one
//! bar per window with the mark of time passed, and one line on top. Pure:
//! the plan readings, the cached limits and `now` are arguments.
use super::quota_targets::Targets;
use crate::application::account_names::{Account, Names, identify};
use crate::domain::limit_period::{AHEAD_POINTS, mark, period, period_genitive, same_week, window_length};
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
pub(crate) fn kind(w: &Value) -> Option<String> {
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
pub fn stamped(plans: Value, now: i64) -> Value {
    stamped_ms(plans, now * 1000)
}

pub(super) fn stamped_ms(mut plans: Value, now: i64) -> Value {
    let stamp = |row: &mut Value| {
        if measured(row) && row["observed_ms"].is_null() {
            row["observed_ms"] = json!(windows_read_at(row).unwrap_or(now));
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

fn raw_windows(row: &Value) -> Option<&Vec<Value>> {
    row["windows"].as_array().filter(|w| !w.is_empty())
        .or_else(|| row["pool"]["windows"].as_array())
}

fn windows(row: &Value, now: i64) -> Vec<Value> {
    let list = raw_windows(row);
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
            let mut bar = mark(used, period(reset, length, w["spend_at"].as_i64(), now), now);
            bar["name"] = json!(label(&kind, length));
            bar["resetAt"] = json!(reset.filter(|r| *r > now));
            if let Some(why) = w["spend_why"].as_str() {
                bar["note"] = json!(unspent(why));
            }
            bar
        })
        .collect();
    out.sort_by_key(|w| w["periodSeconds"].as_u64().unwrap_or(u64::MAX));
    out
}

/// Why a held reset is not spent (`limit_resets::held::Unspent`), for its owner.
fn unspent(why: &str) -> &'static str {
    match why {
        "off" => "Сброс сгорит: автосброс лимитов выключен",
        "sign_in" => "Сброс сгорит: вход в аккаунт не работает",
        _ => "Сброс сгорит",
    }
}

pub(super) fn plan_rows(plan: &Value) -> &[Value] {
    plan["accounts"]
        .as_array()
        .filter(|rows| !rows.is_empty() && (!measured(plan) || rows.iter().any(measured)))
        .map(Vec::as_slice)
        .unwrap_or(std::slice::from_ref(plan))
}

/// Only an actual, still open weekly bar supplies a remaining proportion.
/// The displayed usedPercent is the source of the estimate, not the 5h bar.
fn weekly_bar(bars: &[Value], now: i64) -> Option<(f64, i64)> {
    let mut weekly = bars.iter().filter(|bar| {
        bar["periodSeconds"].as_u64() == Some(crate::domain::limit_period::WEEK_SECONDS)
    });
    let bar = weekly.next()?;
    if weekly.next().is_some() {
        return None;
    }
    let used = bar["usedPercent"].as_f64()?;
    let reset = bar["resetAt"].as_i64()?;
    (used.is_finite() && (0.0..=100.0).contains(&used) && reset > now).then_some((used, reset))
}

// The display deliberately clamps and rounds percentages and selects a
// tightest window by kind. For a token estimate require one unambiguous,
// currently open raw weekly reading; model-specific duplicate windows do
// not establish a single account-wide remaining percentage.
fn raw_week(row: &Value, now: i64) -> Option<(f64, i64)> {
    let mut weekly = raw_windows(row).into_iter().flatten().filter(|window| {
        kind(window).as_deref() == Some("weekly")
            || window_length(window) == Some(crate::domain::limit_period::WEEK_SECONDS)
    });
    let window = weekly.next()?;
    if weekly.next().is_some() {
        return None;
    }
    let used = window["used_percent"].as_f64()?;
    let reset = window["reset_at"].as_i64()?;
    if !used.is_finite() || !(0.0..=100.0).contains(&used) || reset <= now {
        return None;
    }
    Some((if window["limit_reached"] == true { 100. } else { used }, reset))
}

/// Private snapshot provenance, taken from this read before last-known bars
/// are restored. Only the exact row key and weekly reading are retained, not
/// an account name, email or provider payload. Old caches lack this witness.
pub fn read_weekly(plans: &Value, now: i64) -> Value {
    let mut read = Vec::new();
    for plan in plans.as_array().into_iter().flatten() {
        let Some(provider) = plan["provider"].as_str().filter(|p| title(p).is_some()) else {
            continue;
        };
        for row in plan_rows(plan) {
            let id = row["backend_id"].as_str().unwrap_or(provider);
            if id.is_empty() || row["error_class"].as_str().is_some_and(|s| !s.is_empty())
                || row["refused"].as_str().is_some_and(|s| !s.is_empty()) {
                continue;
            }
            if let Some((raw, raw_reset)) = raw_week(row, now)
                && let Some((used, reset)) = weekly_bar(&windows(row, now), now)
                && reset == raw_reset
            {
                read.push(json!({"provider":provider,"backendId":id,"usedPercent":used,
                    "rawUsedPercent":raw,"resetAt":reset}));
            }
        }
    }
    json!(read)
}

/// The fresh account-wide weekly reading that the bar and hand-out use.
pub fn target_weeks(plans: &Value, now: i64) -> Value {
    let mut read = Vec::new();
    for plan in plans.as_array().into_iter().flatten() {
        let Some(provider) = plan["provider"].as_str().filter(|p| title(p).is_some()) else { continue };
        for row in plan_rows(plan).iter().filter(|row| unavailable_reason(row).is_none()) {
            let id = row["backend_id"].as_str().unwrap_or(provider);
            let tightest = raw_windows(row).into_iter().flatten().filter_map(|w| {
                let reset = w["reset_at"].as_i64()?;
                if kind(w).as_deref() != Some("weekly") || reset <= now { return None; }
                let used = w["used_percent"].as_f64()?;
                Some((if w["limit_reached"] == true { 100. } else { used }, reset))
            }).reduce(|a, b| if b.0 > a.0 { b } else { a });
            if let Some((used, reset)) = tightest {
                read.push(json!({"provider":provider,"backendId":id,"usedPercent":used,"resetAt":reset}));
            }
        }
    }
    json!(read)
}

#[test]
fn targets_see_the_tightest_live_week_not_the_short_window_or_an_expired_week() {
    let source = json!([{"provider":"minimax","accounts":[{"backend_id":"a","windows":[
        {"window":"session","used_percent":99,"reset_at":5000},
        {"window":"weekly","used_percent":91,"reset_at":20},
        {"window":"weekly","used_percent":48,"reset_at":4000},
        {"window":"weekly","used_percent":35,"reset_at":5000}
    ]}]}]);
    assert_eq!(target_weeks(&source, 21), json!([
        {"provider":"minimax","backendId":"a","usedPercent":48.,"resetAt":4000}
    ]));
}

fn same_read_week(read: &Value, provider: &str, id: &str, source: &Value, bars: &[Value], now: i64) -> Option<f64> {
    let (used, reset) = weekly_bar(bars, now)?;
    let (raw, raw_reset) = raw_week(source, now)?;
    let mut matching = read.as_array().into_iter().flatten()
        .filter(|row| row["provider"] == provider && row["backendId"] == id);
    let row = matching.next()?;
    (matching.next().is_none()
        && raw_reset == reset
        && row["usedPercent"].as_f64() == Some(used)
        && row["rawUsedPercent"].as_f64() == Some(raw)
        && row["resetAt"].as_i64() == Some(reset)).then_some(raw)
}

// The ordinary board may name a subscription by its matching renewal time.
// A token estimate may use that derived ID only when the actual weekly bar
// identifies precisely one known account, and the same one as the board.
fn estimate_name_is_unique(known: Option<&str>, names: &[(String, i64)], bars: &[Value], now: i64) -> bool {
    let Some(known) = known else { return true; };
    let Some((_, reset)) = weekly_bar(bars, now) else { return false; };
    let mut matching = names.iter().filter(|(name, end)| {
        same_week(reset, std::iter::once((name.as_str(), *end))).is_some()
    });
    matching.next().is_some_and(|(name, _)| name == known) && matching.next().is_none()
}

fn round_two_significant(value: f64) -> Option<f64> {
    if !value.is_finite() || value < 0. {
        return None;
    }
    if value == 0. {
        return Some(0.);
    }
    // One digit before and one after the decimal in scientific notation.
    // Avoid a power-of-ten multiplication that can overflow or underflow.
    format!("{value:.1e}").parse::<f64>().ok().filter(|v| v.is_finite() && *v > 0.)
}

/// The measured weekly estimate for one already identified subscription.
/// Never infer a missing rate, join by display name, or merge model versions.
fn weekly_tokens(sub: &Value, rates: &Value, now: i64, raw_used: f64, medium_costs: &Value) -> Option<Value> {
    if sub["known"] != true {
        return None;
    }
    let account = sub["accountId"].as_str().filter(|id| !id.is_empty())?;
    let (shown, reset) = weekly_bar(sub["windows"].as_array()?, now)?;
    if !raw_used.is_finite() || !(0.0..=100.0).contains(&raw_used)
        || mark(raw_used, period(Some(reset), Some(crate::domain::limit_period::WEEK_SECONDS), None, now), now)["usedPercent"]
            .as_f64()
            != Some(shown)
    {
        return None;
    }
    let remaining = 100. - raw_used;
    let mut matching = rates.as_array()?.iter().filter(|row| row["accountId"] == account);
    let rate = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    let models = rate["models"].as_array()?;
    let mut counts = BTreeMap::new();
    for model in models.iter().filter_map(|row| row["model"].as_str()) {
        *counts.entry(model).or_insert(0usize) += 1;
    }
    let estimates: Vec<_> = models.iter().filter_map(|model| {
        let name = model["model"].as_str().filter(|name| !name.is_empty())?;
        if counts.get(name) != Some(&1)
            || !matches!(model["level"].as_str(), Some("good" | "rough"))
            || model["estimated"] != false {
            return None;
        }
        let rate = model["tokensPerPercent"].as_f64().filter(|rate| rate.is_finite() && *rate > 0.)?;
        let value = rate * remaining;
        // A numeric zero means exhausted, not a positive estimate lost
        // through floating-point underflow.
        if remaining > 0. && value == 0. {
            return None;
        }
        let tokens = round_two_significant(value)?;
        let mut estimate = json!({"model":name,"tokens":tokens});
        if let (Some(dollars), Some(cost)) =
            (model["dollarsPerPercent"].as_f64(), medium_costs[name].as_f64())
            && dollars > 0. && cost > 0.
        {
            let items = (dollars * remaining / cost).floor();
            // The API is read by browsers; do not emit inexact integers.
            if (0. ..=9_007_199_254_740_991.).contains(&items) {
                estimate["items"] = json!(items as u64);
            }
        }
        Some(estimate)
    }).collect();
    (!estimates.is_empty()).then(|| json!(estimates))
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
    match row["refused"].as_str().or_else(|| row["error_class"].as_str()).unwrap_or_default() {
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
    entries_with_rates(plans, limits, account_plans, names, own, now, None)
}

fn entries_with_rates(
    plans: &Value,
    limits: &Value,
    account_plans: &BTreeMap<String, String>,
    names: &[(String, i64)],
    own: &Names,
    now: i64,
    weekly: Option<WeeklyBoard<'_>>,
) -> Vec<(Value, Account)> {
    let known = plan_names(limits);
    let mut out = Vec::new();
    for plan in plans.as_array().into_iter().flatten() {
        let provider = plan["provider"].as_str().unwrap_or_default();
        let Some(title) = title(provider) else { continue };
        let rows = plan_rows(plan);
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
            let known_account = known_name(provider, row, names);
            let whose = identify(own, provider, row, known_account);
            let mut entry = json!({"limitReadAt":row["observed_ms"],"id":format!("{provider}-{}", out.len() + 1),"title":title,"accountId":whose.id,
                "account":whose.name(),"plan":name,"known":!bars.is_empty(),"windows":bars});
            if let Some(resets) = weekly.and_then(|weekly| weekly.resets) {
                if unavailable_reason(row).is_some() {
                    entry["limitReadProblem"] = json!(reason(row));
                }
                entry["resets"] = super::limit_reset_board::card(resets, provider, row, now);
                if entry["resets"]["grants"].as_array().is_some_and(|grants| !grants.is_empty()) {
                    for bar in entry["windows"].as_array_mut().into_iter().flatten().filter_map(Value::as_object_mut) {
                        bar.remove("note");
                    }
                }
            }
            if bars.is_empty() {
                entry["reason"] = json!(reason(row));
            } else if let Some(WeeklyBoard { estimates: WeeklyEstimates { rates, read, medium_costs }, .. }) = weekly {
                if unavailable_reason(row).is_none()
                    && estimate_name_is_unique(known_account, names, &bars, now)
                    && let Some(raw) = same_read_week(read, provider, id, row, &bars, now)
                    && let Some(left) = weekly_tokens(&entry, rates, now, raw, medium_costs)
                {
                    entry["left"] = left;
                }
            }
            if let Some((targets, quota_weeks)) = weekly.and_then(|weekly| weekly.targets)
                && let Some(week) = entry["windows"].as_array_mut().into_iter().flatten()
                    .find(|bar| bar["name"] == "Неделя")
            {
                let active = targets.bar(provider, id, week, quota_weeks, now);
                let can_set = Targets::available(quota_weeks, provider, id, now);
                if can_set || active.is_some() {
                    week["targetControl"] = json!({"provider":provider,"account":id,
                        "canSet":can_set,"active":active});
                }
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

#[derive(Clone, Copy)]
pub struct WeeklyEstimates<'a> {
    pub rates: &'a Value,
    pub read: &'a Value,
    pub medium_costs: &'a Value,
}

#[derive(Clone, Copy)]
pub struct WeeklyBoard<'a> {
    pub estimates: WeeklyEstimates<'a>,
    /// Saved targets and the current raw quota weeks used to evaluate them.
    pub targets: Option<(&'a Targets, &'a Value)>,
    pub resets: Option<super::limit_reset_board::ResetBoard<'a>>,
}

/// Same public board, with optional estimates joined only to actual weekly
/// read evidence. Duplicate resolved account IDs cannot choose a rate.
pub fn board_with_rates(plans: &Value, limits: &Value, account_plans: &BTreeMap<String, String>,
    names: &[(String, i64)], own: &Names, now: i64, estimates: WeeklyEstimates<'_>) -> Value {
    board_with_targets(plans, limits, account_plans, names, own, now, WeeklyBoard { estimates, targets: None, resets: None })
}

pub fn board_with_targets(plans: &Value, limits: &Value, account_plans: &BTreeMap<String, String>,
    names: &[(String, i64)], own: &Names, now: i64, weekly: WeeklyBoard<'_>) -> Value {
    let mut subs: Vec<Value> = entries_with_rates(plans, limits, account_plans, names, own, now,
        Some(weekly)).into_iter().map(|(entry, _)| entry).collect();
    if let Some(resets) = weekly.resets {
        super::limit_reset_board::append_unlinked(&mut subs, resets, now);
    }
    let mut counts = BTreeMap::new();
    for account in subs.iter().filter_map(|sub| sub["accountId"].as_str()) {
        *counts.entry(account.to_owned()).or_insert(0usize) += 1;
    }
    for sub in &mut subs {
        if sub["accountId"].as_str().and_then(|id| counts.get(id)) != Some(&1) {
            if let Some(row) = sub.as_object_mut() { row.remove("left"); }
        }
    }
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
    let length = week_period(limit);
    for account in limit["accounts"].as_object_mut().into_iter().flat_map(|a| a.values_mut()) {
        if let Some(fields) = account.as_object_mut() {
            fields.remove("quotaTargetId");
            fields.remove("quotaWeekSize");
        }
        if let Some(left) = account["weekLeft"].as_f64() {
            let whole = period(account["weekReset"].as_i64(), length, account["weekSpendAt"].as_i64(), now);
            account["weekMark"] = mark(100. - left, whole, now);
        }
    }
}

#[cfg(test)]
#[path = "limit_board_tests.rs"]
mod tests;
