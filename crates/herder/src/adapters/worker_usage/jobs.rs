//! Cost projection over the authorized listing. Only usage and identifiers persist.
mod claude;
mod edges;
mod sources;
use super::{load, price, save, Routes, Tokens};
use crate::application::{
    coordination::{channel_store::ChannelStore, worker_limits::cost},
    model_quotas::model_plan,
};
pub(crate) use edges::record_child;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

#[derive(Default, Serialize, Deserialize, Clone)]
#[serde(default)]
struct Sum {
    outputs: Vec<u64>,
    subagent_calls: u64,
    usd: Option<f64>,
    calls: u64,
    tokens: Tokens,
}
#[derive(Default, Serialize, Deserialize)]
struct Cursor {
    #[serde(default)]
    claude: claude::State,
    offset: u64,
    model: String,
    total: Option<u64>,
    parent: Option<String>,
    days: BTreeMap<i64, BTreeMap<String, Sum>>,
}
impl Cursor {
    fn add(&mut self, at: i64, model: String, tokens: Tokens) {
        let sum = self
            .days
            .entry(at.div_euclid(86400))
            .or_default()
            .entry(model)
            .or_default();
        sum.calls += 1;
        sum.outputs.push(tokens[1] as u64);
        for (a, b) in sum.tokens.iter_mut().zip(tokens) {
            *a += b;
        }
    }
}
#[derive(Default, Clone)]
struct Node {
    parent: Option<String>,
    title: String,
    link: Option<crate::session_link::SessionLink>,
    missing: BTreeSet<String>,
    models: BTreeMap<String, Sum>,
}
type Nodes = BTreeMap<String, Node>;

// A cycle has one deterministic representative regardless of the starting vertex.
fn roots(nodes: &Nodes) -> BTreeMap<String, String> {
    let mut done = BTreeMap::<String, String>::new();
    for start in nodes.keys() {
        let mut path = Vec::<String>::new();
        let mut seen = BTreeMap::new();
        let mut id = start;
        let root = loop {
            if let Some(root) = done.get(id) {
                break root.clone();
            }
            if let Some(i) = seen.insert(id, path.len()) {
                break path[i..].iter().min().unwrap().clone();
            }
            path.push(id.clone());
            let Some(parent) = nodes[id].parent.as_ref().filter(|p| nodes.contains_key(*p)) else {
                break id.clone();
            };
            id = parent;
        };
        for child in path {
            done.insert(child, root.clone());
        }
    }
    done
}
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Amount {
    #[serde(skip)]
    outputs: Vec<u64>,
    median_output_tokens: Option<f64>,
    average_output_tokens: Option<f64>,
    tokens: Tokens,
    subagent_calls: u64,
    calls: u64,
    api_usd: f64,
    unpriced: bool,
}
fn merge(a: &mut Amount, b: &Amount) {
    for (x, y) in a.tokens.iter_mut().zip(b.tokens) {
        *x += y;
    }
    a.calls += b.calls;
    a.outputs.extend_from_slice(&b.outputs);
    a.subagent_calls += b.subagent_calls;
    a.api_usd += b.api_usd;
    a.unpriced |= b.unpriced;
}
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
struct Job {
    root: String,
    root_link: Option<crate::session_link::SessionLink>,
    title: String,
    calls: u64,
    api_usd: f64,
    models: BTreeMap<String, Amount>,
    week_percent: BTreeMap<String, f64>,
    branches: Vec<Value>,
    missing: BTreeSet<String>,
    line: String,
}
fn line(job: &Job) -> String {
    let mut parts = vec![job.title.clone()];
    for (provider, n) in &job.week_percent {
        parts.push(format!("≈ {n:.2} % недели {provider}"));
    }
    let mut models = job.models.iter().collect::<Vec<_>>();
    models.sort_by(|a, b| b.1.api_usd.total_cmp(&a.1.api_usd));
    if job.api_usd > 0. {
        parts.push(
            models
                .iter()
                .filter(|(_, a)| !a.unpriced)
                .map(|(m, a)| format!("{m} {:.0} %", 100. * a.api_usd / job.api_usd))
                .collect::<Vec<_>>()
                .join(", "),
        );
    }
    parts.push(format!("{} вызовов", job.calls));
    parts.extend(job.missing.iter().cloned());
    parts.join(" · ")
}
fn rate_key(prices: &Value, model: &str) -> String {
    let id = super::model_id(prices, model).unwrap_or(model);
    format!("{}/{id}", model_plan(model))
}

fn summarize(nodes: &Nodes, prices: &Value, rates: &Value) -> Vec<Job> {
    let mut jobs = BTreeMap::new();
    for (id, root) in roots(nodes) {
        let node = &nodes[&id];
        let job = jobs.entry(root.clone()).or_insert_with(|| Job {
            title: nodes[&root].title.clone(),
            root_link: nodes[&root].link.clone(),
            root,
            ..Default::default()
        });
        job.missing.extend(node.missing.iter().cloned());
        let mut branch = BTreeMap::new();
        for (model, sum) in &node.models {
            let dollars = sum
                .usd
                .or_else(|| price(prices, model).map(|p| cost(sum.tokens, p)));
            let a = Amount {
                outputs: sum.outputs.clone(),
                median_output_tokens: None,
                average_output_tokens: None,
                calls: sum.calls,
                tokens: sum.tokens,
                subagent_calls: sum.subagent_calls,
                api_usd: dollars.unwrap_or_default(),
                unpriced: dollars.is_none(),
            };
            if a.unpriced {
                job.missing.insert(format!("нет цены {model}"));
            }
            job.calls += a.calls;
            job.api_usd += a.api_usd;
            if let Some(rate) = rates[rate_key(prices, model)].as_f64() {
                *job.week_percent
                    .entry(model_plan(model).to_owned())
                    .or_default() += rate * a.api_usd;
            }
            merge(job.models.entry(model.clone()).or_default(), &a);
            branch.insert(model, a);
        }
        let parent = node.parent.as_ref().and_then(|p| nodes.get(p));
        job.branches.push(json!({"session":id,"parent":node.parent.as_ref().filter(|_|parent.is_some()),
            "link":node.link,"parentLink":parent.and_then(|p|p.link.as_ref()),"models":branch,"missing":node.missing}));
    }
    let mut result: Vec<_> = jobs
        .into_values()
        .filter(|j| !j.models.is_empty() || !j.missing.is_empty())
        .collect();
    for j in &mut result {
        for a in j.models.values_mut() {
            let n = a.outputs.len();
            if n > 0 && n as u64 == a.calls {
                a.outputs.sort_unstable();
                a.median_output_tokens =
                    Some((a.outputs[(n - 1) / 2] as f64 + a.outputs[n / 2] as f64) / 2.);
            } else if a.calls > 0 && a.tokens[1] > 0. {
                a.average_output_tokens = Some(a.tokens[1] / a.calls as f64);
            }
        }
        j.line = line(j);
    }
    result.sort_by(|a, b| b.api_usd.total_cmp(&a.api_usd));
    result
}
use sources::listing;

pub fn report(home: &Path, root: &Path, rows: &[Value], now: i64, days: u8) -> Value {
    report_with_events(home, root, rows, now, days, |_, _| None)
}

pub fn report_with_events(
    home: &Path,
    root: &Path,
    rows: &[Value],
    now: i64,
    days: u8,
    mut events: impl FnMut(&str, Option<&str>) -> Option<Value>,
) -> Value {
    let mut nodes = listing(rows);
    edges::connect(root, rows, &mut nodes);
    let today = now.div_euclid(86400);
    let first = today - if days == 7 { 6 } else { 0 };
    let Ok(lock) = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(root.join("job-costs.lock"))
    else {
        return json!({"error":"cache unavailable"});
    };
    if lock.try_lock().is_err() {
        return json!({"error":"update in progress"});
    }
    let file = root.join("job-costs.json");
    let old = load(&file);
    let mut cache: BTreeMap<String, Cursor> =
        serde_json::from_value(old.clone()).unwrap_or_default();
    for cursor in cache.values_mut() {
        cursor.days.retain(|d, _| *d >= today - 7);
    }
    let (mut count, mut issues) = sources::update(home, &mut nodes, &mut cache, today);
    claude::update(
        home,
        rows,
        &mut nodes,
        &mut cache,
        today - 7,
        today,
        &mut count,
        &mut issues,
        &mut events,
    );
    let routes = Routes::read();
    let visible: BTreeSet<_> = nodes.keys().cloned().collect();
    let project = |start, end| {
        let mut nodes = nodes.clone();
        for (id, c) in &cache {
            let Some(n) = nodes.get_mut(id) else { continue };
            if c.parent
                .as_ref()
                .is_some_and(|parent| visible.contains(parent))
                || n.parent.is_none()
            {
                n.parent = c.parent.clone();
            }
            for (_, models) in c.days.range(start..=end) {
                for (m, s) in models {
                    let sum = n.models.entry(routes.resolve(m).1).or_default();
                    sum.calls += s.calls;
                    // Web and worker assistant events only contain the initial output count.
                    if !c.claude.worker && !(m.starts_with("claude/") && id.starts_with("session_")) {
                        sum.outputs.extend_from_slice(&s.outputs);
                    }
                    sum.subagent_calls += s.subagent_calls;
                    if let Some(usd) = s.usd {
                        *sum.usd.get_or_insert(0.) += usd;
                    }
                    for (x, y) in sum.tokens.iter_mut().zip(s.tokens) {
                        *x += y;
                    }
                }
            }
        }
        nodes
    };
    let next = json!(cache);
    if old != next {
        save(&file, &next);
    }
    let limits = load(&root.join("worker-limits.json"));
    let prices = load(&root.join("worker-prices.json"));
    let mut rates = json!({});
    for (model, v) in limits["limits"].as_object().into_iter().flatten() {
        if v["weekReset"].as_i64().is_some_and(|reset| reset > now)
            && v["percentPerUsd"].is_number()
        {
            rates[rate_key(&prices, &routes.resolve(model).1)] = v["percentPerUsd"].clone();
        }
    }
    let mut report = json!({"jobs":summarize(&project(first,today),&prices,&rates),"newRecords":count,"issues":issues,"fromUtc":first*86400,"throughUtc":now});
    if days == 7 {
        let week = summarize(&project(today - 7, today - 1), &prices, &rates);
        report["weekCosts"] = json!(week
            .iter()
            .filter(|j| !j.models.is_empty() && !j.models.values().any(|m| m.unpriced))
            .map(|j| j.api_usd)
            .collect::<Vec<_>>());
        let mut yesterday = summarize(&project(today - 1, today - 1), &prices, &rates);
        yesterday.retain(|j| !j.models.is_empty());
        for job in &mut yesterday {
            job.branches.clear();
        }
        report["yesterday"] = json!(yesterday);
    }
    report
}

fn priced_report(
    home: &Path,
    root: &Path,
    rows: &[Value],
    now: i64,
    days: u8,
    refresh: impl Future<Output = Value> + Send,
) -> Value {
    if !super::fresh(&root.join("worker-prices.json"), super::PRICE_AGE) {
        // Listing is synchronous and may already run inside a Tokio runtime.
        std::thread::scope(|scope| {
            scope.spawn(move || {
                if let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() {
                    rt.block_on(async {
                        let _ = tokio::time::timeout(std::time::Duration::from_secs(3), refresh).await;
                    });
                    rt.shutdown_background();
                }
            });
        });
    }
    report_with_events(home, root, rows, now, days, crate::adapters::claude::cost_pages())
}

pub fn attach(value: &mut Value, rows: &[Value], days: u8) {
    let Some(store) = ChannelStore::from_env() else {
        return;
    };
    let Some(home) = std::env::home_dir() else {
        return;
    };
    if fs::create_dir_all(store.root()).is_ok() {
        value["jobCosts"] = priced_report(
            &home,
            store.root(),
            rows,
            chrono::Utc::now().timestamp(),
            days,
            super::prices(store.root()),
        );
    }
}
/// The report of the last 7 days for these chats alone, as the page reads it:
/// the results per model price their tries with it.
pub fn for_sessions(store: &ChannelStore, sessions: &[String]) -> Value {
    let Some(home) = std::env::home_dir() else {
        return json!({"error":"home unavailable"});
    };
    let rows: Vec<Value> = sessions.iter().map(|id| json!({"id": id})).collect();
    priced_report(&home, store.root(), &rows, chrono::Utc::now().timestamp(), 7, super::prices(store.root()))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cold_listing_prices_local_calls_before_reporting() {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let logs = home.join(".claude/projects/p");
        fs::create_dir_all(&logs).unwrap();
        let event = json!({"timestamp":"2026-12-28T00:00:00Z","type":"assistant","message":{"id":"a","model":"claude-opus-5","usage":{"output_tokens":1000000}}});
        fs::write(logs.join("local.jsonl"), format!("{event}\n")).unwrap();
        let report = priced_report(home, home, &[json!({"id":"local"})], 1798416010, 7, async {
            let prices = json!({"models":{"anthropic/claude-opus-5":{"models_dev":{"model":{"cost":{"input":1,"output":3}}}}}});
            save(&home.join("worker-prices.json"), &prices);
            prices
        });
        assert_eq!(report["jobs"][0]["apiUsd"], 3.0, "{report}");
    }
    #[test]
    fn table() {
        for (parents, expected) in [
            (["b", "a", "a"], ["a", "a", "a"]),
            (["x", "a", "c"], ["a", "a", "c"]),
            (["b", "c", "x"], ["c", "c", "c"]),
        ] {
            let nodes = listing(
                &["a", "b", "c"]
                    .into_iter()
                    .zip(parents)
                    .map(|(id, parent)| json!({"id":id,"parent":parent}))
                    .collect::<Vec<_>>(),
            );
            assert_eq!(roots(&nodes).into_values().collect::<Vec<_>>(), expected);
        }
    }
    #[test]
    fn per_provider() {
        let mut nodes = listing(&[json!({"id":"a"}), json!({"id":"b","parent":"a"})]);
        for (id, model) in [("a", "claude/opus"), ("b", "codex/gpt")] {
            nodes.get_mut(id).unwrap().models.insert(
                model.into(),
                Sum {
                    calls: 1,
                    tokens: [1e6, 0., 0., 0.],
                    ..Default::default()
                },
            );
        }
        let p = json!({"models":{"anthropic/claude-opus-5":{"models_dev":{"model":{"release_date":"2026-01-01","cost":{"input":9,"output":1}}}},"openai/gpt":{"models_dev":{"model":{"cost":{"input":1,"output":1}}}}}});
        let j = &summarize(&nodes, &p, &json!({"claude/claude-opus-5":1,"codex/gpt":2}))[0];
        assert_eq!(j.api_usd, 10.);
        assert_eq!(j.week_percent.len(), 2);
        assert!(j.line.contains("claude/opus 90 %"));
    }
}
