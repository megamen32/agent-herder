//! Evidence from the merge controller, not an inventory of mandatory controls.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

mod edge;
pub(super) use edge::run;

pub(self) const REPO: &str = "megamen32/agent-herder";
const SLOT: u64 = 300_000;
const DAYS: u64 = 30;
const WINDOW: u64 = DAYS * 86_400_000;
const MAX_RECORDS: usize = 12_000;
const LANES: [(u64, &str); 3] = [
    (452038392, "Architecture guard"),
    (407726374, "Rust affected crates (fast, herder)"),
    (407726374, "Rust affected crates (fast, others)"),
];

const OWNERS: [&str; 2] = ["megamen32", "bezrabot"];
static MERGE_WITHDRAWAL: std::sync::LazyLock<regex::Regex> = std::sync::LazyLock::new(|| {
    regex::Regex::new(
        r"(?i)\b(?:do[ -]not|don'?t|no)[ -]?merge\b|\bwip\b|не (?:сливать|вливать|мерж)",
    )
    .expect("static merge-withdrawal pattern")
});
static HOLD_LABEL: std::sync::LazyLock<regex::Regex> =
    std::sync::LazyLock::new(|| regex::Regex::new(r"(?i)\bhold\b").expect("static hold pattern"));

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Scan {
    at: u64,
    page_counts: Vec<usize>,
    disabled_repositories: Vec<String>,
    pulls: Vec<ObservedPull>,
}
impl Default for Scan {
    fn default() -> Self {
        Self {
            at: 0,
            page_counts: Vec::new(),
            disabled_repositories: Vec::new(),
            pulls: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ObservedPull {
    repo: String,
    number: u64,
    author: String,
    fork: bool,
    draft: bool,
    title: String,
    labels: Vec<String>,
    head: String,
    evidence: Option<Evidence>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct Evidence {
    head: Option<String>,
    total: Option<usize>,
    checks: Vec<ObservedCheck>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(rename_all = "camelCase", default)]
struct ObservedCheck {
    kind: Option<String>,
    id: Option<u64>,
    name: Option<String>,
    state: Option<String>,
    started_at: Option<String>,
    completed_at: Option<String>,
    app: Option<String>,
    run: Option<u64>,
    workflow: Option<u64>,
}

#[derive(Debug, Clone)]
struct Pull {
    number: u64,
    head: String,
    complete: bool,
    checks: Vec<Job>,
}

impl Scan {
    fn selected_pulls(&self) -> Vec<Pull> {
        self.pulls
            .iter()
            .filter(|pull| {
                pull.repo == REPO
                    && OWNERS.contains(&pull.author.as_str())
                    && !pull.fork
                    && !withdrawn(pull)
            })
            .map(|pull| {
                let (complete, checks) = pull
                    .evidence
                    .as_ref()
                    .map(|evidence| evidence.jobs_for(&pull.head))
                    .unwrap_or_default();
                Pull {
                    number: pull.number,
                    head: pull.head.clone(),
                    complete,
                    checks,
                }
            })
            .collect()
    }

    fn complete(&self) -> bool {
        let Some(expected) = self.page_counts.first().copied() else {
            return false;
        };
        let mut keys = BTreeSet::new();
        let unique = self
            .pulls
            .iter()
            .all(|pull| keys.insert((pull.repo.as_str(), pull.number)));
        let selected = self.selected_pulls();
        self.page_counts.iter().all(|count| *count == expected)
            && self.pulls.len() == expected
            && unique
            && !self.disabled_repositories.iter().any(|repo| repo == REPO)
            && selected.iter().all(|pull| pull.complete)
    }
}

impl Evidence {
    fn jobs_for(&self, head: &str) -> (bool, Vec<Job>) {
        let mut complete =
            self.head.as_deref() == Some(head) && self.total == Some(self.checks.len());
        let mut jobs = Vec::new();
        for check in &self.checks {
            if check.kind.as_deref() != Some("CheckRun")
                || check.app.as_deref() != Some("github-actions")
            {
                continue;
            }
            let Some(state) = check.state.as_deref() else {
                continue;
            };
            if !matches!(
                state,
                "SUCCESS"
                    | "FAILURE"
                    | "TIMED_OUT"
                    | "STARTUP_FAILURE"
                    | "ACTION_REQUIRED"
                    | "ERROR"
            ) {
                continue;
            }
            let (Some(id), Some(run), Some(workflow), Some(name), Some(completed_at)) = (
                check.id,
                check.run,
                check.workflow,
                check.name.as_deref(),
                check.completed_at.as_deref(),
            ) else {
                complete = false;
                continue;
            };
            let Some(end) = timestamp_ms(completed_at) else {
                complete = false;
                continue;
            };
            jobs.push(Job {
                id,
                run,
                workflow,
                name: name.to_owned(),
                state: state.to_owned(),
                start: check
                    .started_at
                    .as_deref()
                    .and_then(timestamp_ms)
                    .unwrap_or_default(),
                end,
            });
        }
        (complete, jobs)
    }
}

fn timestamp_ms(value: &str) -> Option<u64> {
    u64::try_from(
        chrono::DateTime::parse_from_rfc3339(value)
            .ok()?
            .timestamp_millis(),
    )
    .ok()
}

fn withdrawn(pull: &ObservedPull) -> bool {
    let text = format!("{}\n{}", pull.title, pull.labels.join("\n"));
    pull.draft
        || MERGE_WITHDRAWAL.is_match(&text)
        || pull.labels.iter().any(|label| HOLD_LABEL.is_match(label))
}
#[derive(Debug, Clone, Deserialize, Serialize)]
struct Job {
    id: u64,
    run: u64,
    workflow: u64,
    name: String,
    state: String,
    start: u64,
    end: u64,
}

#[derive(Default, Deserialize, Serialize)]
struct Ledger {
    last_scan: Option<u64>,
    // Start of the latest uninterrupted sequence of five-minute scans.
    since: Option<u64>,
    costs: BTreeMap<u64, Job>,
    stops: BTreeMap<String, Stop>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Stop {
    pr: u64,
    head: String,
    job: Job,
    seen: u64,
    green: Option<Green>,
    changed: Option<bool>,
    #[serde(default)]
    last_lookup: u64,
}
#[derive(Clone, Deserialize, Serialize)]
struct Green {
    head: String,
    run: u64,
    end: u64,
}

impl Ledger {
    fn record(&mut self, scan: Scan) {
        if self.last_scan.is_some_and(|last| scan.at <= last) {
            return; // safe after a cut and across overlapping looks
        }
        let complete = scan.complete();
        if !complete {
            self.since = None;
        } else if self.since.is_none()
            || self
                .last_scan
                .is_none_or(|last| scan.at / SLOT > last / SLOT + 1)
        {
            self.since = Some(scan.at);
        }
        self.last_scan = Some(scan.at);
        for pull in scan.selected_pulls() {
            let mut checks = pull.checks;
            checks.sort_by_key(|job| (job.state == "SUCCESS", job.end, job.id));
            for job in checks {
                let watched = LANES.contains(&(job.workflow, job.name.as_str()));
                if watched {
                    self.costs.insert(job.id, job.clone());
                }
                match job.state.as_str() {
                    "FAILURE" | "TIMED_OUT" | "STARTUP_FAILURE" | "ACTION_REQUIRED" | "ERROR" => {
                        let key = format!("{}:{}", pull.number, job.id);
                        self.stops.entry(key).or_insert_with(|| Stop {
                            pr: pull.number,
                            head: pull.head.clone(),
                            seen: scan.at,
                            job,
                            green: None,
                            changed: None,
                            last_lookup: 0,
                        });
                    }
                    "SUCCESS" => {
                        for stop in self.stops.values_mut().filter(|s| {
                            s.pr == pull.number
                                && s.job.workflow == job.workflow
                                && s.job.name == job.name
                                && s.job.end < job.end
                                && s.green.is_none()
                        }) {
                            stop.green = Some(Green {
                                head: pull.head.clone(),
                                run: job.run,
                                end: job.end,
                            });
                            if stop.head == pull.head {
                                stop.changed = Some(false);
                            }
                        }
                    }
                    _ => {}
                }
            }
        }
        let floor = scan.at.saturating_sub(WINDOW + SLOT);
        self.costs.retain(|_, job| job.end >= floor);
        self.stops
            .retain(|_, s| s.changed != Some(false) || s.seen >= floor);
        // Keep only the most recent *confirmed* catch per lane; retain unresolved stops.
        let mut latest = BTreeMap::new();
        for (key, s) in &self.stops {
            if s.changed == Some(true)
                && let Some(green) = &s.green
            {
                let order = (green.end, key.clone());
                let entry = latest
                    .entry((s.job.workflow, s.job.name.clone()))
                    .or_insert(order.clone());
                *entry = entry.clone().max(order);
            }
        }
        self.stops.retain(|key, s| {
            s.seen >= floor
                || s.changed != Some(true)
                || latest
                    .get(&(s.job.workflow, s.job.name.clone()))
                    .is_some_and(|(_, newest)| newest == key)
        });
        if self.stops.len() + self.costs.len() > MAX_RECORDS {
            // Don't silently truncate evidence to obtain a recommendation.
            self.since = None;
        }
    }

    fn reconcile(&mut self, facts: &[Lookup], now: u64) -> bool {
        let mut updated = false;
        for (key, fact) in facts {
            if let Some(stop) = self.stops.get_mut(key)
                && stop.changed.is_none()
                && stop.last_lookup < now
            {
                stop.last_lookup = now;
                if let Some((green, changed)) = fact
                    && (green.is_some() || stop.green.is_none())
                {
                    stop.green = green.clone();
                    stop.changed = Some(*changed);
                }
                updated = true;
            }
        }
        updated
    }

    fn report(&self, now: u64) -> String {
        let start = now.saturating_sub(WINDOW);
        if self.since.is_none_or(|since| since > start)
            || self
                .last_scan
                .is_none_or(|last| last > now || last / SLOT + 1 < now / SLOT)
        {
            return format!(
                "Затухание проверок: нет непрерывной записи за {DAYS} суток; кандидатов нет."
            );
        }
        let mut lines = Vec::new();
        let mut unknown = 0;
        for (workflow, name) in LANES {
            let stops: Vec<_> = self
                .stops
                .values()
                .filter(|s| s.job.workflow == workflow && s.job.name == name)
                .collect();
            if stops.iter().any(|s| s.changed.is_none()) {
                unknown += 1;
                continue;
            }
            let last = stops
                .iter()
                .filter(|s| s.changed == Some(true))
                .filter_map(|s| Some((s.green.as_ref()?.end, s)))
                .max_by_key(|(end, _)| *end);
            if last.is_some_and(|(at, _)| at >= start) {
                continue;
            }
            let mut runs = self.costs.values().filter(|j| {
                j.workflow == workflow && j.name == name && (start..=now).contains(&j.end)
            });
            let (n, millis) = runs
                .try_fold((0_u64, 0_u64), |(n, ms), j| {
                    (j.start > 0 && j.start <= j.end)
                        .then(|| (n + 1, ms.saturating_add(j.end - j.start)))
                })
                .unwrap_or_default();
            if n == 0 {
                continue;
            }
            let catch = last.map_or_else(
                || "нет подтверждённой в журнале".to_owned(),
                |(at, s)| {
                    let date = chrono::DateTime::from_timestamp_millis(at as i64)
                        .map(|t| t.format("%Y-%m-%d %H:%M UTC").to_string())
                        .unwrap_or_default();
                    format!(
                        "{date}, #{}, https://github.com/{REPO}/actions/runs/{}/job/{}",
                        s.pr, s.job.run, s.job.id
                    )
                },
            );
            lines.push(format!("- {name}: {:.1} мин работы CI / {n} наблюдаемых заданий за {DAYS} суток; последняя находка: {catch}.", millis as f64 / 60_000.0));
        }
        if lines.is_empty() {
            lines.push("Кандидатов нет.".to_owned());
        }
        if unknown > 0 {
            lines.push(format!(
                "Проверок с невыясненным исходом остановки: {unknown}."
            ));
        }
        format!(
            "Затухание проверок (наблюдения merge-green, {REPO}; ничего не выключено):\n{}",
            lines.join("\n")
        )
    }
}

mod follow;
use follow::{
    CheckRuns, Comparison, FollowObservation, FollowRequest, Lookup, PullHead, RunHead, advance,
};
#[cfg(test)]
use follow::{product_change, valid_sha};

#[cfg(test)]
mod tests;
