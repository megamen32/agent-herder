//! What 1 % of a subscription's week holds per model, for the page «Лимиты»,
//! `discover_model_quotas` and the hand-out.
//!
//! Pure core: `rows` (which plan rows are whose), `due`, `view` (a fit in
//! words and numbers) and `timeline`. Thin edge: `build` reads the history and
//! keeps each new calculation there; `stored` only reads.
use crate::{
    adapters::worker_usage as inputs,
    application::{
        account_use,
        coordination::limit_board::{known_name, title},
        limit_history::{self, Reading, Spent, Step, StoredFit, steps},
    },
    domain::limit_fit::{self, Fit, Level, ModelRate, Tokens},
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const DAY_MS: i64 = 86_400_000;
const SEED: u64 = 42;
const REFIT_MS: i64 = 15 * 60_000;
/// With fewer steps the calculation looks further back.
const ENOUGH_STEPS: usize = 15;
/// 28 days reach further than single requests are kept: only plans whose
/// tokens come without them have that much.
const PERIODS: [i64; 3] = [7, 14, 28];
const TIMELINE_MS: i64 = 14 * DAY_MS;
// Older fits may have used unlabelled Codex rollouts or crossed hidden resets.
const READING_POLICY: u64 = 2;

/// The measured rate of one model on one account.
#[derive(Clone, Debug, PartialEq)]
pub struct RateFact {
    pub percent_per_dollar: f64,
    pub level: Level,
}

#[derive(Default)]
pub struct Snapshot {
    /// For the page, one entry per subscription.
    pub accounts: Vec<Value>,
    /// By provider, account (its reader's id or the owner's name) and model.
    pub rates: BTreeMap<(String, String, String), RateFact>,
}

impl Snapshot {
    pub fn rate(&self, provider: &str, account: &str, model: &str) -> Option<&RateFact> {
        self.rates.get(&(provider.to_owned(), account.to_owned(), model.to_owned()))
    }
}

/// A subscription as the plan readers see it.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    provider: String,
    id: String,
    /// The owner's name, known for GPT accounts by the end of their week.
    name: Option<String>,
    plan: Option<String>,
}

impl Row {
    fn needs_verified_plan(&self) -> bool {
        // known_name only attributes GPT weeks to a named account.
        self.name.is_some()
    }

    /// As in the history.
    fn account(&self) -> String {
        format!("{}:{}", self.provider, self.id)
    }
}

/// The subscriptions that report a limit.
fn rows(plans: &Value, names: &[(String, i64)]) -> Vec<Row> {
    let measured = |row: &&Value| row["windows"].as_array().is_some_and(|w| !w.is_empty());
    let mut out = Vec::new();
    for plan in plans.as_array().into_iter().flatten() {
        let Some(provider) = plan["provider"].as_str() else { continue };
        let own: Vec<&Value> = plan["accounts"].as_array().into_iter().flatten().filter(measured).collect();
        let own = if own.is_empty() { Some(plan).filter(measured).into_iter().collect() } else { own };
        out.extend(own.into_iter().map(|row| {
            let name = known_name(provider, row, names);
            let plan = row["plan_type"].as_str()
                .map(str::trim).filter(|p| !p.is_empty()).map(str::to_ascii_lowercase);
            Row { provider: provider.to_owned(), id: row["backend_id"].as_str().unwrap_or(provider).to_owned(), name: name.map(str::to_owned), plan }
        }));
    }
    out
}

/// A new calculation: nothing yet, or a quarter of an hour old and the
/// history has moved since.
fn due(old: Option<&StoredFit>, last_change_ms: i64, now_ms: i64) -> bool {
    // Empty fits also need another chance after a transient read failure
    // or delayed import, even if the source has no new timestamp.
    old.is_none_or(|old| now_ms - old.calculated_ms >= REFIT_MS
        && (old.steps == 0 || last_change_ms > old.calculated_ms))
}

fn for_fit(steps: Vec<Step>) -> Vec<limit_fit::Step> {
    let tokens = |of: BTreeMap<String, limit_history::Tokens>| of.into_iter().map(|(model, t)| (model, t.map(|n| n as f64))).collect();
    steps.into_iter().map(|s| limit_fit::Step { percent: s.percent, hours: s.hours, tokens: tokens(s.tokens) }).collect()
}

/// Only the plan of now: a bigger or smaller one gives another rate.
fn one_plan(mut readings: Vec<Reading>) -> Vec<Reading> {
    let plan = |r: &Reading| r.plan.to_lowercase();
    if let Some(now) = readings.iter().filter(|r| !r.plan.is_empty()).max_by_key(|r| r.last_ms).map(plan) {
        readings.retain(|r| r.plan.is_empty() || plan(r) == now);
    }
    readings
}

/// Account attribution (a reset match or a proxy link) does not identify a
/// tariff. For the named Codex path both are needed to price a limit step.
struct FitReadings {
    readings: Vec<Reading>,
    excluded: usize,
    breaks: Vec<i64>,
}

fn fit_readings(row: &Row, mut readings: Vec<Reading>) -> FitReadings {
    if !row.needs_verified_plan() {
        return FitReadings { readings: one_plan(readings), excluded: 0, breaks: Vec::new() };
    }
    let verified = |r: &Reading| row.plan.as_deref().is_some_and(|plan| plan.eq_ignore_ascii_case(r.plan.trim()));
    let longest = readings.iter().filter(|r| verified(r)).map(|r| r.period_s).max().unwrap_or_default();
    let breaks = tariff_breaks(&readings, longest, row.plan.as_deref());
    let before = readings.len();
    readings.retain(verified);
    let excluded = before - readings.len();
    FitReadings { readings, excluded, breaks }
}

/// Excluded readings can prove a discontinuity, never a measured percent.
/// Compare only the same window of the same source: two interleaved readers
/// may have different values and must not manufacture a free reset.
fn tariff_breaks(readings: &[Reading], period: i64, plan: Option<&str>) -> Vec<i64> {
    let mut rows: Vec<_> = readings.iter().filter(|r| r.period_s == period).collect();
    rows.sort_by(|a, b| (&a.account, &a.window, a.first_ms, a.last_ms)
        .cmp(&(&b.account, &b.window, b.first_ms, b.last_ms)));
    let mut breaks: Vec<_> = rows.windows(2).filter_map(|pair| {
        let (a, b) = (pair[0], pair[1]);
        (a.account == b.account && a.window == b.window
            && !limit_history::weeks::continues(a.reset_at, a.percent, b.reset_at, b.percent))
            .then_some(b.first_ms)
    }).collect();
    // A positively identified different tariff is also a boundary even
    // when the reported percentage stays monotone.
    breaks.extend(rows.into_iter().filter(|r| !r.plan.trim().is_empty()
        && plan.is_some_and(|p| !p.eq_ignore_ascii_case(r.plan.trim())))
        .map(|r| r.first_ms));
    breaks.sort_unstable();
    breaks.dedup();
    breaks
}

fn current_policy(result: &Value) -> bool {
    result["rateReadingPolicy"].as_u64() == Some(READING_POLICY)
}

fn usable_fit(fit: &StoredFit, row: &Row) -> bool {
    current_policy(&fit.result) && fit.result["name"].as_str() == row.name.as_deref()
        && (!row.needs_verified_plan() || fit.result["fitPlan"].as_str() == row.plan.as_deref())
}

/// The first period with enough steps, else the longest.
fn choose(read: impl Fn(i64) -> Vec<Step>) -> (i64, Vec<Step>) {
    let mut last = (PERIODS[0], Vec::new());
    for days in PERIODS {
        last = (days, read(days));
        if last.1.len() >= ENOUGH_STEPS {
            break;
        }
    }
    last
}

fn accuracy(rate: &ModelRate, steps: usize) -> String {
    let value = rate.percent_per_dollar;
    let band = rate.percent_per_dollar_interval;
    let apart = 100. * ((band.high - value).max(value - band.low) / value);
    let missing = ENOUGH_STEPS.saturating_sub(steps);
    match rate.level {
        _ if rate.estimated && rate.level != Level::None => "по цене".to_owned(),
        Level::Good => format!("точно, ±{apart:.0} %"),
        Level::Rough => format!("примерно, ±{apart:.0} %"),
        Level::None if missing > 0 => format!("данных пока мало, нужно ещё {missing} изменений процента"),
        Level::None => "данных пока мало".to_owned(),
    }
}

/// A fit for people: the model that takes least per token first, the others
/// against it.
fn view(fit: &Fit) -> Vec<Value> {
    let known = |r: &&ModelRate| r.level != Level::None;
    let measured: Vec<&ModelRate> = fit.models.iter().filter(known).filter(|r| !r.estimated).collect();
    // Any one of them serves to put them in order; ratios are for equal tokens.
    let order = |model: &str| measured.first().and_then(|first| limit_fit::ratio(fit, model, &first.model)).map_or(f64::INFINITY, |r| r.value);
    let cheapest = measured.iter().min_by(|a, b| order(&a.model).total_cmp(&order(&b.model)));
    let mut rates: Vec<&ModelRate> = fit.models.iter().collect();
    rates.sort_by(|a, b| (a.level == Level::None, order(&a.model)).partial_cmp(&(b.level == Level::None, order(&b.model))).unwrap_or(std::cmp::Ordering::Equal));
    rates
        .into_iter()
        .map(|rate| {
            let against = cheapest.filter(|c| c.model != rate.model && known(&rate) && !rate.estimated);
            let ratio = against.and_then(|c| Some((&c.model, limit_fit::ratio(fit, &rate.model, &c.model)?)));
            json!({
                "model": rate.model,
                "level": rate.level,
                "estimated": rate.estimated,
                "accuracy": accuracy(rate, fit.account.steps),
                "steps": rate.steps,
                "tokensPerPercent": rate.tokens_per_percent.filter(|_| known(&rate)),
                "dollarsPerPercent": rate.dollars_per_percent.filter(|_| known(&rate)),
                "dollarsPerPercentInterval": rate.dollars_per_percent_interval.filter(|_| known(&rate)),
                "ratioTo": ratio.as_ref().map(|(model, _)| model),
                "ratio": ratio.as_ref().map(|(_, r)| r.value),
                "ratioInterval": ratio.as_ref().and_then(|(_, r)| r.interval),
            })
        })
        .collect()
}

/// The used percent of each window, as pieces that end at a reset.
fn timeline(readings: &[Reading], breaks: &[i64], now_ms: i64) -> Vec<Value> {
    let from = now_ms - TIMELINE_MS;
    let longest = readings.iter().map(|r| r.period_s).max().unwrap_or_default();
    let mut rows: Vec<&Reading> = readings.iter().filter(|r| r.period_s == longest && r.last_ms >= from).collect();
    rows.sort_by_key(|r| (r.first_ms, r.last_ms));
    let mut pieces: Vec<Vec<Value>> = Vec::new();
    let mut before: Option<&Reading> = None;
    for row in rows {
        if before.is_none_or(|b| !limit_history::weeks::continues(b.reset_at, b.percent, row.reset_at, row.percent)
            || steps::crosses_break(breaks, b.first_ms, row.first_ms)) {
            pieces.push(Vec::new());
        }
        let piece = pieces.last_mut().expect("a piece was begun");
        piece.push(json!([row.first_ms.max(from), row.percent]));
        if row.last_ms > row.first_ms {
            piece.push(json!([row.last_ms, row.percent]));
        }
        before = Some(row);
    }
    pieces.into_iter().map(Value::Array).collect()
}

/// Which records belong to which subscription, and what GPT accounts spent.
#[derive(Default)]
struct Used {
    links: BTreeMap<String, String>,
    spent: BTreeMap<String, Vec<Spent>>,
}

fn used(path: &Path, rows: &[Row], home: &Path, now_ms: i64) -> Used {
    let facts = limit_history::account_facts(path, now_ms - limit_history::REQUESTS_KEPT_MS).unwrap_or_default();
    let (weeks, spent) = account_use::weeks_and_spent(&facts);
    let account = |name: &str| rows.iter().find(|r| r.name.as_deref() == Some(name)).map(Row::account);
    let mut links: BTreeMap<String, String> = weeks.into_iter().filter_map(|(week, name)| Some((week, account(&name)?))).collect();
    // One subscription of a provider: everything of that provider is its own.
    for folder in limit_history::Sources::under(home).claude.into_iter().map(|(folder, _)| folder) {
        let provider = folder.split(':').next().unwrap_or_default();
        let mut own = rows.iter().filter(|r| r.provider == provider);
        if let (Some(row), None) = (own.next(), own.next()) {
            links.insert(folder, row.account());
        }
    }
    for row in rows.iter().filter(|r| r.name.is_none()) {
        let route = format!("opencode:{}", if row.provider == "glm" { "zai-coding-plan".to_owned() } else { format!("{}-coding-plan", row.provider) });
        if rows.iter().filter(|r| r.provider == row.provider).count() == 1 {
            links.insert(route, row.account());
        }
    }
    Used { links, spent }
}

#[derive(Debug, PartialEq, Eq)]
enum StepSource<'a> {
    Account(&'a [Spent]),
    History,
    Unavailable,
}

fn step_source<'a>(row: &Row, spent: &'a BTreeMap<String, Vec<Spent>>) -> StepSource<'a> {
    let Some(name) = &row.name else {
        return StepSource::History;
    };
    match (row.plan.as_ref(), spent.get(name)) {
        (Some(_), Some(series)) => StepSource::Account(series),
        _ => StepSource::Unavailable,
    }
}

fn calculate(path: &Path, row: &Row, prepared: &FitReadings, used: &Used, prices: &Value, now_ms: i64) -> Option<StoredFit> {
    let source = step_source(row, &used.spent);
    let account = row.account();
    let (days, steps) = choose(|days| {
        let from = now_ms - days * DAY_MS;
        match source {
            StepSource::Account(spent) => steps::steps_with_breaks(&prepared.readings, spent, from, &prepared.breaks),
            StepSource::History => limit_history::steps_for(path, &account, from, &used.links).unwrap_or_default(),
            StepSource::Unavailable => Vec::new(),
        }
    });
    finish_fit(row, days, steps, prepared.excluded, prices, now_ms)
}

fn finish_fit(row: &Row, days: i64, steps: Vec<Step>, excluded_readings: usize, prices: &Value, now_ms: i64) -> Option<StoredFit> {
    if steps.is_empty() && !row.needs_verified_plan() {
        return None;
    }
    let steps = for_fit(steps);
    let prices: BTreeMap<String, Tokens> = steps
        .iter()
        .flat_map(|s| s.tokens.keys())
        .filter_map(|model| Some((model.clone(), inputs::price(prices, &format!("{}/{model}", row.provider))?)))
        .collect();
    let fit = limit_fit::fit(&steps, &prices, SEED);
    let rates: BTreeMap<&str, f64> = fit.models.iter().filter(|r| r.level != Level::None)
        .map(|r| (r.model.as_str(), r.percent_per_dollar)).collect();
    let note = if row.needs_verified_plan() && row.plan.is_none() {
        Some("Текущий тариф не подтверждён: ставки и отношения не измерены.")
    } else if excluded_readings > 0 {
        Some("Показания с неизвестным или другим тарифом исключены. Если отношения нет, по текущему тарифу не хватает данных, чтобы надёжно сравнить модели.")
    } else if row.needs_verified_plan() && steps.is_empty() {
        Some("Пока нет подтверждённых изменений лимита и расхода по текущему тарифу.")
    } else {
        None
    };
    Some(StoredFit {
        account: row.account(),
        calculated_ms: now_ms,
        from_ms: now_ms - days * DAY_MS,
        days,
        steps: steps.len(),
        result: json!({"name": row.name, "rateReadingPolicy": READING_POLICY, "fitPlan": row.plan, "rateNote": note,
            "outsideUse": fit.account.outside_use, "percentCovered": fit.account.percent_covered,
            "excludedSteps": fit.account.excluded_steps, "unpriced": fit.account.unpriced, "models": view(&fit), "percentPerDollar": rates}),
    })
}

/// The short view shared by the page and `discover_model_quotas`.
fn short(fit: &StoredFit) -> Value {
    let at = chrono::DateTime::from_timestamp_millis(fit.calculated_ms).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true));
    json!({"account": fit.result["name"].as_str().unwrap_or(&fit.account), "steps": fit.steps, "days": fit.days, "calculatedAt": at,
        "rateReadingPolicy": fit.result["rateReadingPolicy"], "rateNote": fit.result["rateNote"],
        "verifiedPlanRequired": fit.result["name"].is_string(),
        "outsideUse": fit.result["outsideUse"], "unpriced": fit.result["unpriced"], "models": fit.result["models"]})
}

fn facts(fit: &StoredFit, row: &Row) -> Vec<((String, String, String), RateFact)> {
    let level = |model: &str| {
        let shown = fit.result["models"].as_array()?.iter().find(|m| m["model"] == model)?;
        serde_json::from_value(shown["level"].clone()).ok()
    };
    fit.result["percentPerDollar"]
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(model, rate)| Some((model, RateFact { percent_per_dollar: rate.as_f64()?, level: level(model)? })))
        .flat_map(|(model, fact)| {
            [Some(&row.id), row.name.as_ref()].into_iter().flatten().map(move |id| ((row.provider.clone(), id.clone(), model.clone()), fact.clone()))
        })
        .collect()
}

/// Calculates what is due, keeps it, and shows every subscription.
pub fn build(state_dir: &Path, plans: &Value, prices: &Value, now_ms: i64) -> Snapshot {
    let path = limit_history::path(state_dir);
    let home = std::env::var_os("HOME").map(PathBuf::from).unwrap_or_default();
    build_at(&path, &home, plans, prices, now_ms)
}

pub fn build_at(path: &Path, home: &Path, plans: &Value, prices: &Value, now_ms: i64) -> Snapshot {
    let mut out = Snapshot::default();
    if !path.is_file() {
        return out;
    }
    let rows = rows(plans, &limit_history::names_in(path));
    let old = limit_history::latest_fits(path).unwrap_or_default();
    let recent = |old: Option<&StoredFit>| old.is_some_and(|o| now_ms - o.calculated_ms < REFIT_MS);
    let kept = |row: &Row| old.iter().find(|o| o.account == row.account() && usable_fit(o, row));
    // Which week was whose is needed for the lines too, but it costs seconds.
    let used = if rows.iter().all(|r| recent(kept(r))) { Used::default() } else { used(path, &rows, home, now_ms) };
    for row in rows {
        let prepared = fit_readings(&row, limit_history::readings_for(path, &row.account(), &used.links).unwrap_or_default());
        let changed = prepared.readings.iter().map(|r| r.first_ms).chain(prepared.breaks.iter().copied()).max().unwrap_or_default();
        let old = kept(&row).cloned();
        let fit = if due(old.as_ref(), changed, now_ms) {
            let new = calculate(path, &row, &prepared, &used, prices, now_ms).map(|mut fit| {
                fit.result["timeline"] = json!(timeline(&prepared.readings, &prepared.breaks, now_ms));
                let _ = limit_history::save_fit(path, &fit);
                fit
            });
            new.or(old)
        } else {
            old
        };
        let Some(fit) = fit else { continue };
        let mut shown = short(&fit);
        shown["title"] = json!(match (title(&row.provider), &row.name) {
            (Some(title), Some(name)) => format!("{title} · {name}"),
            (Some(title), None) => title.to_owned(),
            (None, _) => row.provider.clone(),
        });
        shown["accountId"] = json!(row.name.as_ref().map_or_else(|| row.account(), |name| format!("{}:{name}", row.provider)));
        shown["timeline"] = fit.result["timeline"].clone();
        out.rates.extend(facts(&fit, &row));
        out.accounts.push(shown);
    }
    out
}

/// The shown accounts, with those of before whose provider gave no reading now:
/// a limit that cannot be read for a minute does not take its rates away.
pub fn with_unread(mut shown: Vec<Value>, before: &Value, plans: &Value) -> Vec<Value> {
    let read = |id: &str| {
        plans.as_array().into_iter().flatten().any(|plan| {
            let measured = |row: &Value| row["windows"].as_array().is_some_and(|w| !w.is_empty());
            id.split(':').next() == plan["provider"].as_str()
                && (measured(plan) || plan["accounts"].as_array().into_iter().flatten().any(measured))
        })
    };
    let lost = before.as_array().into_iter().flatten().filter(|row| {
        current_policy(row) && row["accountId"].as_str().is_some_and(|id| !read(id))
            && shown.iter().all(|now| now["accountId"] != row["accountId"])
    });
    let lost: Vec<_> = lost.cloned().map(|mut row| {
        if row["verifiedPlanRequired"] == true {
            without_verified_rate(&mut row);
        }
        row
    }).collect();
    shown.extend(lost);
    shown
}

/// A previous measurement is not evidence for an unread or changed tariff.
fn without_verified_rate(row: &mut Value) {
    row["models"] = json!([]);
    row["steps"] = json!(0);
    row["outsideUse"] = json!(0);
    row["timeline"] = json!([]);
    row["unpriced"] = json!([]);
    row["rateNote"] = json!("Текущий тариф или аккаунт не подтверждён для этого расчёта: ставки и отношения не измерены.");
}

/// The same verification rule for the non-recalculating MCP result. Check
/// the latest provider receipt, not only the version of the stored formula.
fn usable_stored_fit(fit: &StoredFit, rows: &[Row]) -> bool {
    let mut matching = rows.iter().filter(|row| row.account() == fit.account);
    let first = matching.next();
    let named = fit.result["name"].is_string() || first.is_some_and(Row::needs_verified_plan);
    current_policy(&fit.result) && matching.next().is_none() && (!named
        || first.is_some_and(|row| {
            row.needs_verified_plan() && row.plan.is_some() && usable_fit(fit, row)
        }))
}

/// The newest calculations, without a new one: this answer never waits for a fit.
pub fn stored(state_dir: &Path, plans: &Value) -> Vec<Value> {
    let path = limit_history::path(state_dir);
    let rows = rows(plans, &limit_history::names_in(&path));
    limit_history::latest_fits(&path).unwrap_or_default().iter()
        .filter(|fit| current_policy(&fit.result))
        .map(|fit| {
            let mut row = short(fit);
            if !usable_stored_fit(fit, &rows) {
                without_verified_rate(&mut row);
            }
            row
        }).collect()
}

#[cfg(test)]
#[path = "limit_rates_tests.rs"]
mod tests;
