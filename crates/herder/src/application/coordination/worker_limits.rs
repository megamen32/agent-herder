#[test]
fn tightest_plan_window_by_model() {
    let plans = json!([
        {"provider":"glm","windows":[{"window":"session","used_percent":1},
            {"window":"weekly","used_percent":47.5,"remaining_sum_percent":105,"accounts":2}]},
        {"provider":"minimax","windows":[{"window":"weekly","used_percent":44},
            {"window":"session","used_percent":6}]},
        {"provider":"codex","windows":[{"window":"primary_window","limit_window_seconds":604800,
            "used_percent":4,"reset_at":1799020972}]}
    ]);
    for (model, left) in [
        ("zai-coding-plan/glm", 52.5),
        ("minimax-coding-plan/m", 56.0),
        ("opencodex/luna", 96.0),
    ] {
        let limit = model_limit(model, &plans).unwrap();
        assert_eq!(limit["remainingPercent"], left);
        assert_eq!(limit["window"], "weekly");
    }
    assert_eq!(
        model_limit("opencodex/luna", &plans).unwrap()["resetAt"],
        1799020972
    );
    let short = json!([{"provider":"codex","windows":[{"window":"primary_window",
        "limit_window_seconds":18000,"used_percent":5}]}]);
    assert_eq!(
        model_limit("opencodex/luna", &short).unwrap()["window"],
        "session"
    );
    assert!(model_limit("unknown/dot", &plans).is_none());
    assert!(model_limit("zai/glm", &short).is_none());
    let claude = json!([{"provider":"claude","windows":[{"window":"weekly","used_percent":75,"reset_at":42}]}]);
    for model in ["opus", "haiku", "sonnet", "claude-opus-4-6"] {
        assert_eq!(model_limit(model, &claude).unwrap(), json!({"remainingPercent":25.0,"windowSize":1.0,"window":"weekly","resetAt":42,"periodSeconds":604800}));
    }
}

use super::{
    channel_store::ChannelStore,
    worker_models::{WorkerModels, ranked},
};
use crate::{
    adapters::worker_usage::{self as inputs, Tokens, Usage},
    application::{limit_rates::{self, RateFact}, limit_resets::held, model_quotas::{model_plan, read_plans}},
    domain::limit_fit::Level,
    domain::limit_period::window_length,
};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    path::Path,
    time::{Duration, SystemTime},
};

fn percent_per_usd(used: f64, total: f64) -> Option<f64> {
    (total > 0. && used > 0.).then(|| used / total)
}

fn share(used: f64, total: f64, items: usize, value: f64) -> Option<f64> {
    let rate = percent_per_usd(used, total)?;
    (items >= 3 && value > 0.).then(|| rate * value / items as f64)
}

#[test]
fn measured_sessions_include_other_clients() {
    for (used, total, mean, expected) in [
        (19., 428., 1.83, 0.08124),
        (19., 428., 0.0225, 0.001),
        (46., 18.07, 0.11, 0.28),
    ] {
        assert!((share(used, total, 3, mean * 3.).unwrap() - expected).abs() < 0.0001);
        assert_eq!(share(used, total, 2, mean * 2.), None);
    }
}

pub(crate) fn cost(tokens: Tokens, price: Tokens) -> f64 {
    tokens
        .into_iter()
        .zip(price)
        .map(|(n, p)| n * p)
        .sum::<f64>()
        / 1e6
}

fn measurement(model: &str, prices: &Value, rows: &[Usage], used: f64, rate: Option<f64>) -> Option<(f64, bool)> {
    let target = inputs::price(prices, model)?;
    let mut total = 0.;
    let mut items = BTreeMap::<&str, (usize, Tokens)>::new();
    let wanted = inputs::model_id(prices, model)?;
    for row in rows {
        if row.tokens.iter().all(|n| *n == 0.) {
            continue;
        }
        let price = inputs::price(prices, &row.model)?;
        total += cost(row.tokens, price);
        if row.item {
            let group = items.entry(inputs::model_id(prices, &row.model)?).or_default();
            group.0 += 1;
            for (sum, n) in group.1.iter_mut().zip(row.tokens) {
                *sum += n;
            }
        }
    }
    let exact = items.get_key_value(wanted);
    let (_, (count, tokens)) = exact.or_else(|| items.iter().max_by_key(|(_, v)| v.0))?;
    // Reprice a measured workload with the target model's input/output mix.
    let value = cost(*tokens, target);
    Some((
        rate.map_or_else(|| share(used, total, *count, value), |rate| share(rate, 1., *count, value))?,
        exact.is_none(),
    ))
}

/// Percent of the account per dollar: measured for this very model, else what
/// everything on the account took on average.
fn model_rate(common: Option<f64>, own: Option<&RateFact>) -> Option<f64> {
    own.filter(|r| r.level != Level::None && r.percent_per_dollar > 0.).map(|r| r.percent_per_dollar).or(common)
}

/// The account a route leads to, when it is only one: a rate belongs to one account.
fn only_account(route: &Value) -> Option<&str> {
    match route["accounts"].as_array().map(Vec::as_slice) {
        Some([row]) => row["backend_id"].as_str(),
        None | Some([]) => route["provider"].as_str(),
        _ => None,
    }
}

#[test]
fn a_model_uses_its_own_measured_rate_else_the_common_one() {
    let own = |level| RateFact { percent_per_dollar: 2., level };
    for (common, own, expected) in [
        (Some(1.), Some(own(Level::Good)), Some(2.)),
        (Some(1.), Some(own(Level::Rough)), Some(2.)),
        (Some(1.), Some(own(Level::None)), Some(1.)),
        (Some(1.), None, Some(1.)),
        (None, Some(own(Level::Good)), Some(2.)),
        (None, None, None),
    ] {
        assert_eq!(model_rate(common, own.as_ref()), expected);
    }
    for (route, expected) in [
        (json!({"provider":"codex","accounts":[{"backend_id":"pro100"}]}), Some("pro100")),
        (json!({"provider":"claude"}), Some("claude")),
        (json!({"provider":"glm","accounts":[{"backend_id":"a"},{"backend_id":"b"}]}), None),
    ] {
        assert_eq!(only_account(&route), expected);
    }
}

#[test]
fn measured_and_estimated_from_the_same_workload() {
    let prices = json!({"models":{
        "openai/a":{"models_dev":{"model":{"cost":{"input":1,"output":1}}}},
        "openai/b":{"models_dev":{"model":{"cost":{"input":2,"output":2}}}}
    }});
    let mut rows: Vec<_> = (0..3)
        .map(|_| Usage {
            model: "opencodex/a".into(),
            tokens: [1_830_000., 0., 0., 0.],
            item: true,
        })
        .collect();
    rows.push(Usage {
        model: "codex/a".into(),
        tokens: [422_510_000., 0., 0., 0.],
        item: false,
    });
    let (value, estimated) = measurement("opencodex/a", &prices, &rows, 19., None).unwrap();
    assert!(!estimated && (value - 0.08124).abs() < 0.0001);
    assert_eq!(
        measurement("opencodex/b", &prices, &rows, 19., None),
        Some((value * 2., true))
    );
    // The model's own rate, 1 % per dollar, on the same 1.83 dollars an item.
    assert_eq!(measurement("opencodex/a", &prices, &rows, 19., Some(1.)), Some((1.83, false)));
    assert_eq!(measurement("opencodex/missing", &prices, &rows, 19., None), None);
    assert_eq!(measurement("opencodex/a", &prices, &rows[..2], 19., None), None);
}

fn kind(w: &Value) -> Option<&str> {
    match w["limit_window_seconds"].as_u64() {
        Some(604800) => Some("weekly"),
        Some(18000) => Some("session"),
        _ => match w["window"].as_str()? {
            "interval" => Some("session"),
            name => Some(name),
        },
    }
}

#[derive(Default)]
struct Pool {
    estimated: bool,
    left: f64,
    size: f64,
    resets: Vec<i64>,
    /// When a held reset is spent before, shared by the windows (`spend_at`).
    spend_at: Option<i64>,
    /// Length of the window in seconds, when the provider or its name tells it.
    period: Option<u64>,
}

fn measured(plan: &Value) -> usize {
    plan["windows"].as_array().map_or(0, Vec::len)
}

fn reset_is_active(reset_at: Option<i64>, now_seconds: i64) -> bool {
    reset_at.is_none_or(|at| at > now_seconds)
}

#[test]
fn expired_windows_do_not_enter_ranking_pools() {
    let plan = json!({"provider":"codex","windows":[
        {"window":"weekly","used_percent":99,"reset_at":99},
        {"window":"session","used_percent":10,"reset_at":200}
    ]});
    let (pools, _) = pools(&plan, &WorkerModels::default(), &BTreeMap::new(), 100);
    assert!(!pools.contains_key("weekly"));
    assert!(pools.contains_key("session"));
}

fn pools(
    plan: &Value,
    settings: &WorkerModels,
    reported: &BTreeMap<String, String>,
    now_seconds: i64,
) -> (BTreeMap<String, Pool>, Value) {
    let provider = plan["provider"].as_str().unwrap_or_default();
    let defaults = inputs::defaults(provider);
    let mut pools = BTreeMap::<String, Pool>::new();
    let mut accounts = json!({});
    let rows = plan["accounts"]
        .as_array()
        // Totals of the provider stand in for accounts of which none could be read.
        .filter(|rows| !rows.is_empty() && (measured(plan) == 0 || rows.iter().any(|row| measured(row) > 0)))
        .map(Vec::as_slice)
        .unwrap_or(std::slice::from_ref(plan));
    for row in rows {
        let id = row["backend_id"].as_str().unwrap_or(provider);
        let direct = row["plan_type"]
            .as_str()
            .and_then(|n| inputs::tier(provider, n));
        let observed = direct
            .as_deref()
            .or_else(|| reported.get(id).map(String::as_str));
        let plan_name = observed
            .or_else(|| settings.account_plans.get(id).map(String::as_str))
            .unwrap_or_default()
            .to_lowercase();
        let key = format!("{provider}/{plan_name}");
        let options = defaults
            .as_object()
            .into_iter()
            .flat_map(|obj| obj.keys())
            .collect::<Vec<_>>();
        let known = defaults.get(&plan_name).is_some();
        accounts[id] = json!({"name":known.then_some(&plan_name),"reported":observed.is_some() && known,"options":options});
        if let Some(source) = row["quota_target_id"].as_str() {
            accounts[id]["quotaTargetId"] = json!(source);
        }
        let mut windows = BTreeMap::new();
        let list = row["windows"]
            .as_array()
            .filter(|w| !w.is_empty())
            .or_else(|| row["pool"]["windows"].as_array());
        for w in list.into_iter().flatten() {
            if !reset_is_active(w["reset_at"].as_i64(), now_seconds) {
                continue;
            }
            let Some(name) = kind(w) else { continue };
            let Some(used) = w["used_percent"].as_f64() else {
                continue;
            };
            let used = if w["limit_reached"] == true {
                100.
            } else {
                used
            };
            let entry = windows.entry(name).or_insert((used, w));
            if used > entry.0 {
                *entry = (used, w);
            }
        }
        for (name, (used, w)) in windows {
            if name == "weekly" {
                accounts[id]["weekLeft"] = json!((100. - used).max(0.));
                accounts[id]["weekReset"] = w["reset_at"].clone();
                accounts[id]["weekSpendAt"] = w["spend_at"].clone();
            }
            // A new start avoids an account that has nearly used its short window.
            if name == "session" {
                accounts[id]["session"] = json!({"used": used, "resetAt": w["reset_at"].as_i64()});
            }
            let weight = settings
                .plan_sizes
                .get(&key)
                .and_then(|sizes| sizes.get(name))
                .and_then(|v| v.as_f64())
                .filter(|v| *v > 0.)
                .or_else(|| defaults[&plan_name].as_f64())
                .unwrap_or(1.);
            if name == "weekly" { accounts[id]["quotaWeekSize"] = json!(weight); }
            let pool = pools.entry(name.to_string()).or_default();
            pool.left += (100. - used).max(0.) * weight;
            pool.size += weight;
            pool.estimated |= w["estimated"] == true;
            pool.period = pool.period.or(window_length(w));
            if let Some(reset) = w["reset_at"].as_i64() {
                pool.resets.push(reset);
            }
            if let Some(at) = w["spend_at"].as_i64() {
                pool.spend_at = Some(pool.spend_at.map_or(at, |known| known.min(at)));
            }
        }
    }
    (pools, accounts)
}

#[test]
fn a_fresh_limit_file_gives_the_pinned_account_its_week() {
    use crate::adapters::limit_files::{accounts as file_accounts, join};
    let now = 1_798_515_306_077;
    let file = |observed_ms: i64| json!({"observed_ms": observed_ms, "provider": "codex",
        "accounts": [{"id": "pro100", "plan_type": "prolite", "windows": [{"window": "weekly",
            "limit_window_seconds": 604800, "used_percent": 4, "reset_at": 1_799_105_201, "observed_ms": observed_ms}]}]});
    let plan = json!({"provider": "codex", "plan_type": "pro", "backend_id": "main", "state": "reported",
        "used_percent": 30, "windows": [{"window": "primary_window", "limit_window_seconds": 604800,
            "used_percent": 30, "reset_at": 1_799_000_000}]});
    let routes = inputs::Routes::with_config(
        json!({"providers": {"opencodex": {"models": {"astra": {"modelID": "p100/gpt-6-astra"}}}}}));
    let mut settings = WorkerModels::default();
    settings.accounts = serde_json::from_value(json!({"pro100": {"opencodex": "p100"}})).unwrap();
    settings.account_plans = serde_json::from_value(json!({"pro100": "prolite"})).unwrap();
    let week_left = |plan: &Value| {
        let route = routes.reachable(plan, "opencodex/astra", &BTreeMap::new(), &settings);
        pools(&route, &settings, &BTreeMap::new(), now / 1000).1["pro100"]["weekLeft"].as_f64()
    };
    let (_, rows) = file_accounts(&file(now - 60_000), now).unwrap();
    let joined = join(plan.clone(), &rows);
    assert_eq!(joined["used_percent"], plan["used_percent"]);
    assert_eq!(week_left(&joined), Some(96.));
    // Older than ten minutes, or from the future: nothing is added.
    assert!(file_accounts(&file(now - 11 * 60_000), now).is_err());
    assert!(file_accounts(&file(now + 3_600_000), now).is_err());
    assert_eq!(week_left(&plan), None);
}

#[test]
fn an_account_stays_known_when_its_limits_cannot_be_read() {
    let refused = json!({"backend_id":"side","error_class":"auth","windows":[]});
    let window = json!([{"window":"weekly","used_percent":20}]);
    for (plan, ids, readable) in [
        (json!({"provider":"codex","accounts":[refused]}), vec!["side"], false),
        (json!({"provider":"codex","accounts":[refused, {"backend_id":"main","windows":window}]}), vec!["main", "side"], true),
        (json!({"provider":"glm","accounts":[refused],"windows":window}), vec!["glm"], true),
    ] {
        let (pools, accounts) = pools(&plan, &WorkerModels::default(), &BTreeMap::new(), 0);
        assert_eq!(accounts.as_object().unwrap().keys().collect::<Vec<_>>(), ids, "{plan}");
        let limit = reading(&pools, accounts);
        assert_eq!(limit["remainingPercent"].is_number(), readable, "{limit}");
    }
}

/// When the short window of each account was read: an old reading must not hold starts back.
fn seen(mut accounts: Value, at: i64) -> Value {
    for account in accounts.as_object_mut().into_iter().flat_map(|a| a.values_mut()) {
        if account["session"].is_object() {
            account["session"]["seenAt"] = json!(at);
        }
    }
    accounts
}

#[test]
fn the_short_window_of_each_account_is_kept_with_its_reading_time() {
    let plan = json!({"provider":"claude","accounts":[
        {"backend_id":"a","windows":[{"window":"session","used_percent":91,"reset_at":50},{"window":"weekly","used_percent":100}]},
        {"backend_id":"b","windows":[{"window":"weekly","used_percent":20}]}]});
    let accounts = seen(pools(&plan, &WorkerModels::default(), &BTreeMap::new(), 0).1, 7);
    assert_eq!(accounts["a"]["session"], json!({"used": 91.0, "resetAt": 50, "seenAt": 7}));
    assert!(accounts["b"]["session"].is_null());
}

#[test]
fn a_reading_carries_the_pools_five_hour_window() {
    let plan = json!({"provider":"codex","accounts":[
        {"backend_id":"a","windows":[{"window":"session","used_percent":80,"reset_at":900},{"window":"weekly","used_percent":10,"reset_at":5000}]},
        {"backend_id":"b","windows":[{"window":"session","used_percent":60,"reset_at":700}]}]});
    let (pooled, accounts) = pools(&plan, &WorkerModels::default(), &BTreeMap::new(), 0);
    let limit = reading(&pooled, accounts);
    assert_eq!((limit["sessionUsed"].as_f64(), limit["sessionReset"].as_i64()), (Some(70.), Some(700)), "{limit}");
    let week_only = json!({"provider":"claude","windows":[{"window":"weekly","used_percent":10,"reset_at":5000}]});
    let (pooled, accounts) = pools(&week_only, &WorkerModels::default(), &BTreeMap::new(), 0);
    assert!(reading(&pooled, accounts)["sessionUsed"].is_null());
}

#[test]
fn a_held_reset_rides_along_to_the_limit_and_to_its_week() {
    let plan = json!({"provider":"minimax","accounts":[
        {"backend_id":"a","windows":[{"window":"session","used_percent":80,"reset_at":900,"spend_at":300},{"window":"weekly","used_percent":10,"reset_at":5000,"spend_at":400}]},
        {"backend_id":"b","windows":[{"window":"weekly","used_percent":30,"reset_at":5000,"spend_at":600}]}]});
    let (pooled, accounts) = pools(&plan, &WorkerModels::default(), &BTreeMap::new(), 0);
    let mut limit = reading(&pooled, accounts);
    include_share(&mut limit, &pooled["weekly"], &json!({}), None);
    // The tightest window keeps its own; a pool of weeks takes the earliest spend among its accounts.
    assert_eq!((limit["spendAt"].as_i64(), limit["weekSpendAt"].as_i64()), (Some(300), Some(400)), "{limit}");
    assert_eq!((limit["accounts"]["a"]["weekSpendAt"].as_i64(), limit["accounts"]["b"]["weekSpendAt"].as_i64()), (Some(400), Some(600)));
    let plain = json!({"provider":"minimax","windows":[{"window":"weekly","used_percent":10,"reset_at":5000}]});
    let (pooled, accounts) = pools(&plain, &WorkerModels::default(), &BTreeMap::new(), 0);
    let mut limit = reading(&pooled, accounts);
    include_share(&mut limit, &pooled["weekly"], &json!({}), None);
    assert!(limit["spendAt"].is_null() && limit["weekSpendAt"].is_null() && limit["accounts"]["minimax"]["weekSpendAt"].is_null(), "{limit}");
}

/// Without a measurement only the accounts are known; the ranking then reads the limit as unknown.
/// The 5-hour window rides along: the hand-out keeps it for the owner's own chats.
fn reading(pools: &BTreeMap<String, Pool>, accounts: Value) -> Value {
    let mut reading = tightest(pools).unwrap_or_else(|| json!({}));
    if let Some(session) = pools.get("session") {
        reading["sessionUsed"] = json!(100. - session.left / session.size.max(f64::MIN_POSITIVE));
        reading["sessionReset"] = json!(session.resets.iter().min());
    }
    reading["accounts"] = accounts;
    reading
}

fn tightest(pools: &BTreeMap<String, Pool>) -> Option<Value> {
    let (name, pool) = pools
        .iter()
        .min_by(|(_, a), (_, b)| (a.left / a.size).total_cmp(&(b.left / b.size)))?;
    let mut limit = json!({"remainingPercent":pool.left,"windowSize":pool.size,"window":name,"resetAt":pool.resets.iter().min(),"periodSeconds":pool.period});
    if let Some(at) = pool.spend_at {
        limit["spendAt"] = json!(at);
    }
    Some(limit)
}

#[cfg(test)]
fn model_limit(model: &str, plans: &Value) -> Option<Value> {
    let plan = plans
        .as_array()?
        .iter()
        .find(|p| p["provider"] == model_plan(model))?;
    tightest(&pools(plan, &WorkerModels::default(), &BTreeMap::new(), 0).0)
}

fn include_share(limit: &mut Value, week: &Pool, old: &Value, measured: Option<(f64, bool)>) {
    let reset = week.resets.iter().min().copied();
    limit["weekReset"] = json!(reset);
    limit["weekLeft"] = json!(week.left);
    limit["weekEstimated"] = json!(week.estimated);
    limit["weekSize"] = json!(week.size);
    limit["weekPeriodSeconds"] = json!(week.period);
    if let Some(at) = week.spend_at {
        limit["weekSpendAt"] = json!(at);
    }
    let previous = old["baseItemPercent"].as_f64().filter(|_| {
        reset.is_some()
            && old["weekReset"] == limit["weekReset"]
            && (old["weekSize"] != limit["weekSize"] || old["converted"] == true)
    });
    let result = previous.map(|base| (base, true)).or(measured);
    if let Some((base, estimated)) = result {
        limit["baseItemPercent"] = json!(base);
        limit["itemPercent"] = json!(base / week.size);
        limit["estimated"] = json!(estimated && previous.is_none());
        limit["converted"] = json!(previous.is_some());
    }
}

#[test]
fn weighted_stock_and_plan_conversion() {
    let plan = json!({"provider":"codex","accounts":[
        {"backend_id":"a","plan_type":"prolite","windows":[{"window":"weekly","used_percent":20,"reset_at":20}]},
        {"backend_id":"b","windows":[{"window":"weekly","used_percent":50,"reset_at":20}]}]});
    let (pools, accounts) = pools(&plan, &WorkerModels::default(), &BTreeMap::new(), 0);
    assert!(accounts["b"]["name"].is_null());
    let mut limit = tightest(&pools).unwrap();
    assert_eq!(limit["remainingPercent"], 450.);
    include_share(
        &mut limit,
        &pools["weekly"],
        &json!({"weekReset":20,"weekSize":1,"baseItemPercent":0.6}),
        None,
    );
    assert!((limit["itemPercent"].as_f64().unwrap() - 0.1).abs() < 1e-9);
}

const CACHE: &str = "worker-limits.json";
const TTL: u64 = 180;

pub async fn snapshot(root: &Path, models: &WorkerModels) -> Value {
    let file = root.join(CACHE);
    // A file from before the plans were kept serves the ranking, not the page.
    let cached = |file: &Path| Some(inputs::load(file)).filter(|v| v.get("quotaWeeks").is_some());
    if inputs::fresh(&file, TTL)
        && let Some(snapshot) = cached(&file)
    {
        return snapshot;
    }
    static REFRESH: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = REFRESH.lock().await;
    let _ = std::fs::create_dir_all(root);
    // The HTTP server and the workflow runner may be separate processes.
    let lock = std::fs::File::create(root.join("worker-limits.lock")).ok();
    let old = inputs::load(&file);
    if (inputs::fresh(&file, TTL) && old.get("quotaWeeks").is_some()) || lock.as_ref().is_some_and(|file| file.try_lock().is_err()) {
        return old;
    }
    let (plans, prices, reported) = tokio::join!(
        read_plans(Duration::from_secs(10)),
        inputs::prices(root),
        inputs::router_plans()
    );
    let root = root.to_owned();
    let models = models.clone();
    let result = tokio::task::spawn_blocking(move || {
        let routes = inputs::Routes::read();
        let now_seconds = SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |duration| duration.as_secs() as i64);
        let rates = limit_rates::build(root.parent().unwrap_or(&root), &plans, &prices, now_seconds * 1000);
        let read_now = plans.clone();
        // One look that fails must not make an account unknown: the choice would then go to another one.
        let mut plans = super::limit_board::with_last_known(super::limit_board::stamped(plans, now_seconds), &old["plans"], now_seconds);
        // A reset herder will spend ends a period early; the journal and the settings are read here, at the edge.
        let (journal, resets) = held::read();
        held::attach(&mut plans, journal.as_ref(), &resets, now_seconds);
        let mut history = BTreeMap::new();
        let mut limits = json!({});
        for plan in plans.as_array().into_iter().flatten() {
            let Some(provider) = plan["provider"].as_str() else {
                continue;
            };
            for (_, key) in super::worker_models::variants(&models).filter(|(_, m)| model_plan(m) == provider) {
                let model = key.as_str();
                let route = routes.reachable(plan, model, &reported, &models);
                let (pools, accounts) = pools(&route, &models, &reported, now_seconds);
                let mut reading = reading(&pools, seen(accounts, now_seconds));
                if super::worker_models::pick::quota_account(&models, model).is_some() {
                    reading["accountUnavailable"] = json!(super::limit_board::unavailable_reason(&route["accounts"][0]));
                }
                let week = pools.get("weekly").filter(|w| !w.resets.is_empty());
                if let Some(w) = week {
                    let (prefix, real) = routes.resolve(model);
                    let rows = history
                        .entry((provider.to_owned(), prefix.clone(), w.resets.clone()))
                        .or_insert_with(|| {
                            let mut rows = inputs::usage(&root, provider, &w.resets);
                            rows.retain_mut(|row| {
                                let (account, resolved) = routes.resolve(&row.model);
                                row.model = resolved;
                                account.is_empty() || prefix.is_empty() || account == prefix
                            });
                            rows
                        });
                    let total = rows.iter().filter(|r| r.tokens.iter().any(|n| *n > 0.))
                        .map(|r| inputs::price(&prices, &r.model).map(|p| cost(r.tokens, p)))
                        .sum::<Option<f64>>();
                    let common = total.and_then(|t| percent_per_usd(100. * w.size - w.left, t)).map(|rate| rate / w.size);
                    let own = only_account(&route).zip(inputs::model_id(&prices, &real)).and_then(|(id, model)| rates.rate(provider, id, model));
                    let rate = model_rate(common, own);
                    reading["percentPerUsd"] = json!(rate);
                    let measured = measurement(&real, &prices, rows, 100. * w.size - w.left, rate.map(|rate| rate * w.size));
                    include_share(&mut reading, w, &old["limits"][model], measured);
                }
                limits[model] = reading;
            }
        }
        let now: chrono::DateTime<chrono::Utc> = SystemTime::now().into();
        json!({
            "checkedAt": now.to_rfc3339(),
            "limits": limits,
            "plans": plans,
            "readWeekly": super::limit_board::read_weekly(&read_now, now_seconds),
            "quotaWeeks": super::limit_board::target_weeks(&read_now, now_seconds),
            "modelRates": limit_rates::with_unread(rates.accounts, &old["modelRates"], &read_now),
        })
    })
    .await
    .unwrap_or_default();
    if result.is_object() {
        inputs::save(&file, &result);
    }
    result
}

pub(super) fn for_start(store: &ChannelStore, models: WorkerModels, now: i64) -> (WorkerModels, Value, super::quota_targets::Targets) {
    let root = store.root().to_owned();
    let file = root.join(CACHE);
    let mut cached = inputs::load(&file);
    let limits = cached["limits"].take();
    let targets = super::quota_targets::Targets::for_run(&root, &cached["quotaWeeks"], now);
    // The start never waits for the network: what is read now serves the next one.
    if needs_limits(&models) && !inputs::fresh(&file, TTL) {
        let draft = models.clone();
        let refresh_root = root.clone();
        if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            runtime.spawn(async move {
                snapshot(&refresh_root, &draft).await;
            });
        } else {
            let _ = std::thread::Builder::new().spawn(move || {
                if let Ok(runtime) = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    runtime.block_on(snapshot(&refresh_root, &draft));
                }
            });
        }
    }
    // Account identities outlive the quota measurements used to rank peers.
    let plans = models.account_plans.clone();
    let plan = |alias: &str, model: &str| inputs::defaults(model_plan(model))[plans.get(alias)?].as_f64();
    let ranking_limits = if inputs::fresh(&file, 900) { &limits } else { &Value::Null };
    let mut models = ranked(models, ranking_limits, now, plan);
    if !models.model_capabilities.is_empty() {
        let ratings = super::worker_models::coding_rating::read(&root, &models);
        super::worker_models::unlimited::rank(&mut models, ranking_limits, |place| ratings.score(place));
    }
    (models, limits, targets)
}

/// Every start to a place asks whether its account has nearly used its short window;
/// models on one level are ordered by their limits, and a number per account needs to know the accounts.
fn needs_limits(models: &WorkerModels) -> bool {
    !models.places.is_empty()
}

#[cfg(test)]
mod start_tests {
    use super::*;

    #[test]
    fn start_uses_cached_coding_ratings_for_fitting_unlimited_places() {
        let dir = tempfile::tempdir().unwrap();
        let store = ChannelStore::new(dir.path());
        inputs::save(&dir.path().join(CACHE), &json!({"limits": {
            "openrouter/vendor/d": {"remainingPercent": 25}
        }}));
        assert!(inputs::fresh(&dir.path().join(CACHE), TTL));
        let models = super::super::worker_models::tidy(serde_json::from_value(json!({
            "places": {
                "low":{"instance":"oc","model":"openrouter/vendor/a"},
                "high":{"instance":"oc","model":"openrouter/vendor/b"},
                "finite":{"instance":"oc","model":"openrouter/vendor/c"},
                "claimed":{"instance":"oc","model":"openrouter/vendor/d"}
            },
            "modelCapabilities": {
                "low":{"quota":"unlimited"}, "high":{"quota":"unlimited"},
                "claimed":{"quota":"unlimited"}
            },
            "codingRatingOverrides": {"vendor/a":70, "vendor/b":85, "vendor/d":99}
        })).unwrap());
        let (models, _, _) = for_start(&store, models, 0);
        let mut places = ["finite", "low", "high", "claimed"].map(str::to_owned);
        super::super::worker_models::unlimited::prioritize(&models, &mut places);
        assert_eq!(places, ["high", "low", "finite", "claimed"]);
    }

    #[test]
    fn limits_are_kept_fresh_for_levels_and_for_numbers_per_account() {
        let place = json!({"A":{"instance":"oc","model":"p/a"}});
        for (settings, wanted) in [
            (json!({"places":place,"sizes":{"S":["A"]}}), true),
            (json!({"places":place,"sizes":{"S":[["A","B"]]}}), true),
            (json!({"places":place,"sizes":{"S":["A"]},"projects":{"p":{"sizes":{"M":[["A","B"]]}}}}), true),
            (json!({"places":place,"sizes":{"S":["A"]},"accountParallel":{"x":1}}), true),
            (json!({"sizes":{"S":[["A","B"]]},"accountParallel":{"x":1}}), false),
        ] {
            let models: WorkerModels = serde_json::from_value(settings.clone()).unwrap();
            assert_eq!(needs_limits(&models), wanted, "{settings}");
        }
    }
}
