//! Measured per-model subscription rates and the small wire view shared by
//! the Limits page and `discover_model_quotas`.
use crate::{
    adapters::worker_usage as inputs,
    application::{
        coordination::worker_models::WorkerModels,
        limit_history::{self, Sources, Step},
    },
    domain::limit_fit::{self, Level, ModelRate, Tokens},
};
use serde_json::{json, Value};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const SEED: u64 = 42;
const REFIT_MS: i64 = 15 * 60_000;
const MIN_STEPS: usize = 15;
const WINDOWS_MS: i64 = 14 * 86_400_000;

#[derive(Clone, Debug)]
pub struct RateFact {
    pub percent_per_dollar: f64,
    pub dollars_per_percent: Option<f64>,
    pub tokens_per_percent: Option<f64>,
    pub level: Level,
    pub estimated: bool,
    pub steps: usize,
}

#[derive(Default)]
pub struct Snapshot {
    pub accounts: Vec<Value>,
    pub by_account_model: BTreeMap<(String, String), RateFact>,
}

fn title(provider: &str) -> &'static str {
    match provider {
        "codex" => "ChatGPT",
        "claude" => "Claude",
        "glm" => "GLM",
        "minimax" => "MiniMax",
        _ => provider,
    }
}

fn plan_accounts(plans: &Value) -> Vec<(String, String, String)> {
    plans
        .as_array()
        .into_iter()
        .flatten()
        .flat_map(|plan| {
            let provider = plan["provider"].as_str().unwrap_or_default();
            let rows = plan["accounts"]
                .as_array()
                .filter(|rows| !rows.is_empty())
                .map(Vec::as_slice)
                .unwrap_or(std::slice::from_ref(plan));
            rows.iter().filter_map(move |row| {
                let id = row["backend_id"].as_str().unwrap_or(provider);
                Some((
                    format!("{provider}:{id}"),
                    provider.to_owned(),
                    id.to_owned(),
                ))
            })
        })
        .collect()
}

fn account_for_alias(
    provider: &str,
    alias: &str,
    accounts: &[(String, String, String)],
) -> Option<String> {
    let candidates: Vec<&(String, String, String)> =
        accounts.iter().filter(|(_, p, _)| p == provider).collect();
    candidates
        .iter()
        .find(|(_, _, id)| id.as_str() == alias || id.as_str() == format!("file-{alias}"))
        .map(|row| row.0.clone())
        .or_else(|| (candidates.len() == 1).then(|| candidates[0].0.clone()))
}

fn links(plans: &Value, models: &WorkerModels, home: &Path) -> BTreeMap<String, String> {
    let accounts = plan_accounts(plans);
    let mut out = BTreeMap::new();
    for (alias, services) in &models.accounts {
        for (service, prefix) in services {
            let provider = if service == "opencodex" {
                "codex"
            } else {
                service.as_str()
            };
            let Some(account) = account_for_alias(provider, alias, &accounts) else {
                continue;
            };
            out.insert(format!("opencode:{service}:{prefix}"), account);
        }
    }
    let claude: Vec<String> = accounts
        .iter()
        .filter(|(_, p, _)| p == "claude")
        .map(|r| r.0.clone())
        .collect();
    if claude.len() == 1 {
        for (folder, _) in Sources::under(home).claude {
            out.insert(folder, claude[0].clone());
        }
    }
    out
}

fn canonical(prices: &Value, model: &str) -> String {
    inputs::model_id(prices, model).unwrap_or(model).to_owned()
}

fn price_map(steps: &[Step], prices: &Value) -> BTreeMap<String, Tokens> {
    steps
        .iter()
        .flat_map(|s| s.tokens.keys())
        .filter_map(|model| Some((model.clone(), inputs::price(prices, model)?)))
        .collect()
}

fn error_percent(rate: &ModelRate) -> Option<f64> {
    let value = rate.percent_per_dollar;
    (value > 0.0).then(|| {
        100.0
            * (rate.percent_per_dollar_interval.low / value - 1.0)
                .abs()
                .max((rate.percent_per_dollar_interval.high / value - 1.0).abs())
    })
}

fn level_text(rate: &ModelRate, steps: usize) -> String {
    if rate.estimated {
        return "по цене".to_owned();
    }
    match rate.level {
        Level::Good => format!("точно (±{:.0} %)", error_percent(rate).unwrap_or(0.0)),
        Level::Rough => format!("примерно (±{:.0} %)", error_percent(rate).unwrap_or(0.0)),
        Level::None => format!(
            "данных пока мало: нужно ещё {} шагов",
            MIN_STEPS.saturating_sub(steps)
        ),
    }
}

fn rate_value(rate: &ModelRate, prices: &Value, account: &limit_fit::Account) -> Value {
    json!({
        "model": rate.model,
        "modelVersion": canonical(prices, &rate.model),
        "tokensPerPercent": rate.tokens_per_percent,
        "tokensPerPercentInterval": rate.tokens_per_percent_interval,
        "dollarsPerPercent": rate.dollars_per_percent,
        "dollarsPerPercentInterval": rate.dollars_per_percent_interval,
        "percentPerDollar": rate.percent_per_dollar,
        "level": format!("{:?}", rate.level).to_lowercase(),
        "accuracy": level_text(rate, account.steps),
        "estimated": rate.estimated,
        "steps": account.steps,
        "modelSteps": rate.steps,
        "days": 0,
        "outsideUse": account.outside_use,
    })
}

fn timeline(readings: &[limit_history::Reading], now_ms: i64) -> Vec<Value> {
    let from = now_ms - WINDOWS_MS;
    let mut rows: BTreeMap<String, Vec<Value>> = BTreeMap::new();
    for reading in readings.iter().filter(|r| r.last_ms >= from) {
        let points = rows.entry(reading.window.clone()).or_default();
        points.push(json!({"at": reading.first_ms.max(from), "percent": reading.percent}));
        if reading.last_ms > reading.first_ms {
            points.push(json!({"at": reading.last_ms.min(now_ms), "percent": reading.percent}));
        }
    }
    rows.into_iter()
        .map(|(window, mut points)| {
            points.sort_by_key(|p| p["at"].as_i64().unwrap_or_default());
            points.dedup_by(|a, b| a["at"] == b["at"] && a["percent"] == b["percent"]);
            json!({"window":window,"points":points})
        })
        .collect()
}

fn fit_account(
    path: &Path,
    account: &str,
    links: &BTreeMap<String, String>,
    prices: &Value,
    now_ms: i64,
) -> Option<(Value, BTreeMap<(String, String), RateFact>)> {
    let mut chosen = Vec::new();
    let mut days = 7;
    for candidate in [7, 14, 28] {
        let from = now_ms - candidate * 86_400_000;
        chosen = limit_history::steps_for(path, account, from, links).ok()?;
        days = candidate;
        if chosen.len() >= MIN_STEPS || candidate == 28 {
            break;
        }
    }
    let previous = limit_history::latest_fit(path, account).ok().flatten();
    if chosen.is_empty() && previous.is_none() {
        return None;
    }
    let result = if previous
        .as_ref()
        .is_some_and(|old| now_ms - old.calculated_ms < REFIT_MS || chosen.len() <= old.steps)
    {
        previous?
    } else {
        let fit = limit_fit::fit(&chosen, &price_map(&chosen, prices), SEED);
        let mut display_models: Vec<Value> = fit
            .models
            .iter()
            .map(|rate| rate_value(rate, prices, &fit.account))
            .collect();
        display_models.sort_by(|a, b| {
            a["dollarsPerPercent"]
                .as_f64()
                .unwrap_or(f64::MAX)
                .total_cmp(&b["dollarsPerPercent"].as_f64().unwrap_or(f64::MAX))
        });
        if let Some(base) = fit.models.iter().min_by(|a, b| {
            a.dollars_per_percent
                .unwrap_or(f64::MAX)
                .total_cmp(&b.dollars_per_percent.unwrap_or(f64::MAX))
        }) {
            for row in &mut display_models {
                if row["model"] == base.model {
                    continue;
                }
                if let Some(ratio) =
                    limit_fit::ratio(&fit, row["model"].as_str().unwrap_or_default(), &base.model)
                {
                    row["ratioTo"] = json!(canonical(prices, &base.model));
                    row["ratio"] = json!(ratio.value);
                    row["ratioInterval"] = json!(ratio.interval);
                }
            }
        }
        for row in &mut display_models {
            row["days"] = json!(days);
        }
        let result = json!({"fit":fit,"displayModels":display_models,"days":days,"fromMs":now_ms - days * 86_400_000,"calculatedAt":now_ms});
        let stored = limit_history::StoredFit {
            account: account.to_owned(),
            calculated_ms: now_ms,
            from_ms: now_ms - days * 86_400_000,
            days,
            steps: chosen.len(),
            result: result.clone(),
        };
        limit_history::save_fit(path, &stored).ok()?;
        stored
    };
    let fit = &result.result["fit"];
    let account_fit = serde_json::from_value::<limit_fit::Account>(fit["account"].clone()).ok()?;
    let rates = fit["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|row| {
            let model = row["model"].as_str()?.to_owned();
            let fact = RateFact {
                percent_per_dollar: row["percent_per_dollar"].as_f64()?,
                dollars_per_percent: row["dollars_per_percent"].as_f64(),
                tokens_per_percent: row["tokens_per_percent"].as_f64(),
                level: serde_json::from_value(row["level"].clone()).ok()?,
                estimated: row["estimated"].as_bool().unwrap_or(false),
                steps: row["steps"].as_u64().unwrap_or_default() as usize,
            };
            Some(((account.to_owned(), model), fact))
        })
        .collect();
    Some((
        json!({"account":account,"steps":account_fit.steps,"percentCovered":account_fit.percent_covered,
        "outsideUse":account_fit.outside_use,"excludedSteps":account_fit.excluded_steps,
        "days":result.days,"calculatedAt":result.calculated_ms,"models":result.result["displayModels"]}),
        rates,
    ))
}

pub fn build(
    state_dir: &Path,
    plans: &Value,
    models: &WorkerModels,
    prices: &Value,
    now_ms: i64,
) -> Snapshot {
    let path = limit_history::path(state_dir);
    if !path.is_file() {
        return Snapshot::default();
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_default();
    let links = links(plans, models, &home);
    let mut snapshot = Snapshot::default();
    let accounts = plan_accounts(plans);
    for (account, provider, id) in accounts {
        let Some((fit, rates)) = fit_account(&path, &account, &links, prices, now_ms) else {
            continue;
        };
        let readings = limit_history::readings_for(&path, &account, &links).unwrap_or_default();
        let mut fit = fit;
        fit["provider"] = json!(provider);
        fit["backendId"] = json!(id);
        let visible = models.accounts.keys().find(|alias| account_for_alias(&provider, alias, &plan_accounts(plans)).as_deref() == Some(account.as_str())).cloned().unwrap_or(id);
        fit["name"] = json!(format!("{} · {}", title(&provider), visible));
        fit["windows"] = json!(timeline(&readings, now_ms));
        snapshot.accounts.push(fit);
        snapshot.by_account_model.extend(rates);
    }
    snapshot
}

/// The short, already measured part used by the MCP discovery answer. It is
/// deliberately read from history, so discovery never starts provider calls.
pub fn stored(state_dir: &Path) -> Vec<Value> {
    limit_history::latest_fits(&limit_history::path(state_dir))
        .unwrap_or_default()
        .into_iter()
        .map(|fit| {
            json!({
                "account": fit.account,
                "steps": fit.steps,
                "days": fit.days,
                "calculatedAt": fit.calculated_ms,
                "outsideUse": fit.result["fit"]["account"]["outside_use"],
                "models": fit.result["displayModels"],
            })
        })
        .collect()
}
