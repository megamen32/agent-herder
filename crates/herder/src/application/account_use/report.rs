//! Pure: the answer for one account and one period.
use super::{Facts, Limit, Request, Session, ask, link};
use crate::application::limit_history::Tokens;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

const SESSIONS: usize = 25;
/// Folders that only hold projects.
const HOLDERS: [&str; 6] = ["worktrees", ".worktrees", "agents-projects", "apps", "PycharmProjects", "projects"];

/// API dollars that take 1 % of the week of the 20x plan, measured 28.12.2026
/// (docs/limit-readings.md). Other models are counted like the default.
fn dollars_per_percent(model: &str) -> (f64, bool) {
    match model {
        "gpt-6.2-sol" => (10.3, true),
        "gpt-6.3-astra" => (22.1, true),
        _ => (22.1, false),
    }
}

/// The project of a working folder; a worktree belongs to its project.
pub fn project(directory: &str, home: &Path) -> String {
    let path = Path::new(directory);
    let parts: Vec<String> = path
        .strip_prefix(home)
        .unwrap_or(path)
        .components()
        .filter_map(|c| match c {
            std::path::Component::Normal(name) => Some(name.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    let named = parts.iter().find(|p| !HOLDERS.contains(&p.as_str()));
    named.or(parts.last()).cloned().unwrap_or_else(|| "home".to_owned())
}

fn root<'a>(id: &'a str, sessions: &'a BTreeMap<String, Session>) -> &'a str {
    let mut seen = BTreeSet::from([id]);
    let mut at = id;
    while let Some(parent) = sessions.get(at).and_then(|s| s.parent.as_deref()) {
        if !sessions.contains_key(parent) || !seen.insert(parent) {
            break;
        }
        at = parent;
    }
    at
}

#[derive(Default)]
struct Sum {
    calls: u64,
    dollars: f64,
    percent: f64,
    models: BTreeMap<String, f64>,
    started: BTreeSet<String>,
    sessions: BTreeSet<String>,
    first_ms: i64,
    last_ms: i64,
}

impl Sum {
    fn add(&mut self, item: &Item, dollars: f64, percent: f64) {
        self.first_ms = if self.calls == 0 { item.at_ms } else { self.first_ms.min(item.at_ms) };
        self.last_ms = self.last_ms.max(item.at_ms);
        self.calls += 1;
        self.dollars += dollars;
        self.percent += percent;
        *self.models.entry(item.model.to_owned()).or_default() += dollars;
        self.started.insert(item.started.clone());
        self.sessions.extend(item.session.map(str::to_owned));
    }
    fn value(&self) -> Value {
        let mut models: Vec<_> = self.models.iter().collect();
        models.sort_by(|a, b| b.1.total_cmp(a.1));
        json!({"percentOfWeek": round(self.percent), "apiUsd": round(self.dollars), "requests": self.calls,
            "models": models.into_iter().map(|(m, _)| m).collect::<Vec<_>>(),
            "startedWith": self.started, "first": time(self.first_ms), "last": time(self.last_ms)})
    }
}

struct Item<'a> {
    session: Option<&'a str>,
    started: String,
    model: &'a str,
    at_ms: i64,
    tokens: Tokens,
}

fn round(x: f64) -> f64 {
    (x * 100.).round() / 100.
}
fn time(ms: i64) -> Option<String> {
    chrono::DateTime::from_timestamp_millis(ms).map(|t| t.to_rfc3339_opts(chrono::SecondsFormat::Secs, true))
}

#[derive(Clone, Copy)]
pub struct Ask<'a> {
    pub account: &'a str,
    pub from_ms: i64,
    pub now_ms: i64,
    pub home: &'a Path,
    /// Size of the plan, 20 for the plan the shares were measured on.
    /// `None`: no share of the week can be told for this account.
    pub plan_size: Option<f64>,
}

/// One answered request that counts for an account.
pub struct Use<'a> {
    pub request: Option<&'a Request>,
    pub client: &'a str,
    pub model: &'a str,
    pub at_ms: i64,
    pub tokens: Tokens,
}

/// Every answered request of `account`, each once: what the proxy saw, and
/// what went past it.
pub fn uses<'a>(facts: &'a Facts, links: &[link::Link], account: &str) -> Vec<Use<'a>> {
    let met: BTreeSet<usize> = links.iter().flat_map(|l| [l.same, l.session]).flatten().collect();
    let times = || facts.proxied.iter().map(|p| p.at_ms);
    let covered = times().min().zip(times().max());
    let proxied = facts.proxied.iter().zip(links).filter(|(p, _)| p.account == account && p.refused.is_empty()).map(|(p, link)| Use {
        request: link.session.map(|i| &facts.requests[i]),
        client: &p.client,
        model: &p.model,
        at_ms: p.at_ms,
        tokens: p.tokens,
    });
    let direct = facts.requests.iter().enumerate().filter(|(index, r)| {
        if met.contains(index) || ask::name_of(&r.account, &facts.names) != account {
            return false;
        }
        // The proxy's log is complete for its own time: what it does not show
        // under this account was another account, or stands there unlinked.
        let proxied_route = r.account.starts_with("opencode:") && facts.names.iter().any(|n| r.account.ends_with(&format!(":{}", n.label)));
        !(proxied_route && covered.is_some_and(|(from, to)| (from..=to).contains(&r.at_ms)))
    });
    proxied.chain(direct.map(|(_, r)| Use { request: Some(r), client: "", model: &r.model, at_ms: r.at_ms, tokens: r.tokens })).collect()
}

pub fn report(facts: &Facts, ask: &Ask, limit: Option<&Limit>, price: impl Fn(&str) -> Option<[f64; 4]>) -> Value {
    let inside = |at: i64| (ask.from_ms..=ask.now_ms).contains(&at);
    let links = link::link(&facts.proxied, &facts.requests);
    let session_of = |id: &'_ str| -> Option<String> { (!id.is_empty()).then(|| root(id, &facts.sessions).to_owned()) };

    let mut refused: BTreeMap<(String, Option<String>), (u64, i64, i64)> = BTreeMap::new();
    let refusals = facts.proxied.iter().zip(&links).filter(|(p, _)| !p.refused.is_empty() && p.account == ask.account && inside(p.at_ms));
    for (p, link) in refusals {
        let session = link.session.and_then(|i| session_of(&facts.requests[i].session));
        let row = refused.entry((p.refused.clone(), session)).or_insert((0, p.at_ms, p.at_ms));
        *row = (row.0 + 1, row.1.min(p.at_ms), row.2.max(p.at_ms));
    }
    let items: Vec<(Option<String>, Item)> = uses(facts, &links, ask.account)
        .into_iter()
        .filter(|u| inside(u.at_ms))
        .map(|u| {
            let session = u.request.and_then(|r| session_of(&r.session));
            let started = u.request.map_or_else(|| client(u.client), |r| r.source.clone());
            (session, Item { session: None, started, model: u.model, at_ms: u.at_ms, tokens: u.tokens })
        })
        .collect();

    let mut total = Sum::default();
    let (mut projects, mut sessions, mut unlinked) = (BTreeMap::<String, Sum>::new(), BTreeMap::<String, Sum>::new(), BTreeMap::<String, Sum>::new());
    let mut models: BTreeMap<String, (f64, f64, u64)> = BTreeMap::new();
    let (mut unpriced, mut rough) = (BTreeSet::new(), BTreeSet::new());
    let folder = |id: &str| facts.sessions.get(id).map(|s| project(&s.directory, ask.home));
    for (session, item) in &items {
        let item = &Item { session: session.as_deref(), started: item.started.clone(), ..*item };
        let dollars = price(item.model).map(|p| p.iter().zip(item.tokens).map(|(p, t)| p * t as f64).sum::<f64>() / 1e6);
        if dollars.is_none() {
            unpriced.insert(item.model);
        }
        let (per_percent, measured) = dollars_per_percent(item.model);
        if !measured && ask.plan_size.is_some() {
            rough.insert(item.model);
        }
        let dollars = dollars.unwrap_or_default();
        let percent = ask.plan_size.map_or(0., |size| dollars / (per_percent * size / 20.));
        total.add(item, dollars, percent);
        let model = models.entry(item.model.to_owned()).or_default();
        *model = (model.0 + percent, model.1 + dollars, model.2 + 1);
        match session.as_deref().and_then(|id| folder(id).map(|f| (id, f))) {
            Some((id, project)) => {
                projects.entry(project).or_default().add(item, dollars, percent);
                sessions.entry(id.to_owned()).or_default().add(item, dollars, percent);
            }
            None => unlinked.entry(item.started.clone()).or_default().add(item, dollars, percent),
        }
    }
    let ranked = |sums: BTreeMap<String, Sum>| {
        let mut rows: Vec<_> = sums.into_iter().collect();
        rows.sort_by(|a, b| b.1.dollars.total_cmp(&a.1.dollars));
        rows
    };
    let count = sessions.len();
    let session_rows: Vec<Value> = ranked(sessions)
        .into_iter()
        .take(SESSIONS)
        .map(|(id, sum)| {
            let mut row = sum.value();
            row["project"] = json!(folder(&id));
            row["title"] = json!(facts.sessions[&id].title);
            row["session"] = json!(id);
            row
        })
        .collect();
    let project_rows: Vec<Value> = ranked(projects)
        .into_iter()
        .map(|(name, sum)| {
            let mut row = sum.value();
            row["project"] = json!(name);
            row["sessions"] = json!(sum.sessions.len());
            row
        })
        .collect();
    let unlinked_rows: Vec<Value> = ranked(unlinked)
        .into_iter()
        .map(|(_, sum)| sum.value())
        .collect();
    let mut model_rows: Vec<_> = models.into_iter().collect();
    model_rows.sort_by(|a, b| b.1.1.total_cmp(&a.1.1));
    let refused: Vec<Value> = refused
        .into_iter()
        .map(|((code, session), (times, first, last))| {
            let known = session.as_ref().and_then(|id| facts.sessions.get(id));
            json!({"code":code,"times":times,"first":time(first),"last":time(last),"session":session,
                "title":known.map(|s| &s.title),"project":known.map(|s| project(&s.directory, ask.home))})
        })
        .collect();
    let mut out = json!({
        "account": ask.account,
        "from": time(ask.from_ms), "to": time(ask.now_ms),
        "limit": limit.map(|l| json!({"usedPercent": l.used_percent, "weekBegan": time((l.reset_at - l.period_s) * 1000),
            "resetsAt": time(l.reset_at * 1000), "readAt": time(l.seen_ms)})),
        "counted": {"percentOfWeek": round(total.percent), "apiUsd": round(total.dollars), "requests": total.calls},
        "projects": project_rows,
        "sessions": session_rows, "sessionsTotal": count,
        "models": model_rows.into_iter().map(|(m, (percent, dollars, calls))| json!({"model":m,"percentOfWeek":round(percent),"apiUsd":round(dollars),"requests":calls})).collect::<Vec<_>>(),
        "withoutSession": unlinked_rows,
        "refused": refused,
        "notes": notes(&unpriced, &rough),
    });
    if ask.plan_size.is_none() {
        drop_percent(&mut out);
    }
    out
}

/// The part of a report that answers "what ran on it" at a glance.
pub fn brief(report: &Value) -> Value {
    const TOP: usize = 10;
    let top = |key: &str| report[key].as_array().into_iter().flatten().take(TOP).cloned().collect::<Vec<_>>();
    let mut out = report.clone();
    for key in ["projects", "sessions", "refused"] {
        out[key] = json!(top(key));
    }
    out["projectsTotal"] = json!(report["projects"].as_array().map_or(0, Vec::len));
    out
}

fn drop_percent(value: &mut Value) {
    match value {
        Value::Object(map) => {
            map.remove("percentOfWeek");
            map.values_mut().for_each(drop_percent);
        }
        Value::Array(rows) => rows.iter_mut().for_each(drop_percent),
        _ => {}
    }
}

fn client(name: &str) -> String {
    if name.is_empty() { "unknown client".to_owned() } else { format!("client {name}") }
}

fn notes(unpriced: &BTreeSet<&str>, rough: &BTreeSet<&str>) -> Vec<String> {
    let list = |models: &BTreeSet<&str>| models.iter().copied().collect::<Vec<_>>().join(", ");
    let mut out = vec![
        "Requests, tokens, models and times are measured. percentOfWeek is worked out from the tokens.".to_owned(),
        "limit.usedPercent is the provider's own figure for the whole current week. What it has above counted.percentOfWeek (for a period since the reset) was used where nothing is recorded: chats and Dots on chatgpt.com or claude.ai, and other machines. session_list with instance_ref lists the chats without their use.".to_owned(),
    ];
    if !rough.is_empty() {
        out.push(format!("Rough share of the week, never measured: {}.", list(rough)));
    }
    if !unpriced.is_empty() {
        out.push(format!("No price known, counted as 0: {}.", list(unpriced)));
    }
    out
}

#[cfg(test)]
#[path = "report_tests.rs"]
mod tests;
