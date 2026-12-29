//! Sessions folded into the numbers of the page. All pure. The shape is `AgentActivityStatistics` in
//! `src/web-ui/quota-panel.tsx`; `tests/fixtures/activity-statistics.json` holds both sides to it.
use super::{DAY_MS, session::Session};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashMap};

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Source {
    Codex,
    Opencode,
    Zcode,
}

impl Source {
    pub(super) const ALL: [Self; 3] = [Self::Codex, Self::Opencode, Self::Zcode];
    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Opencode => "opencode",
            Self::Zcode => "zcode",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum State {
    Ready,
    Partial,
    Unavailable,
    Pending,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Progress {
    pub harness: Source,
    pub processed: usize,
    pub total: usize,
}

/// How the reading of a source went.
pub(super) enum Seen {
    Whole,
    Partial(String),
    Unavailable(String),
}

impl Seen {
    pub fn read(unread: usize, total: usize) -> Self {
        if unread == 0 { Self::Whole } else { Self::Partial(format!("Не прочитано сессий: {unread} из {total}")) }
    }
}

macro_rules! shape {
    ($($name:ident { $($(#[$attr:meta])* $field:ident: $kind:ty),+ $(,)? })+) => {$(
        #[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
        #[serde(rename_all = "camelCase")]
        pub struct $name { $($(#[$attr])* pub $field: $kind),+ }
    )+};
}

shape! {
    Report {
        schema_version: u32,
        generated_at: String,
        window_days: u32,
        source: Origin,
        sample: Sample,
        activity_gaps: Distribution,
        same_file_revisits: Distribution,
        recommendation: Recommendation,
        deep: Deep,
        by_harness: Vec<Harness>,
    }
    Origin { caveat_ru: String }
    Harness {
        harness: Source,
        source: HarnessState,
        sample: Sample,
        activity_gaps: Distribution,
        same_file_revisits: Distribution,
        deep: Deep,
    }
    HarnessState { state: State, #[serde(skip_serializing_if = "Option::is_none", default)] reason: Option<String> }
    Sample {
        session_files: usize,
        sessions_with_patches: usize,
        tool_calls: usize,
        patch_calls: usize,
        path_write_events: usize,
        repeated_file_series: usize,
    }
    Recommendation { inactivity_lease_sec: u32 }
    Distribution { count: usize, percentiles_sec: Percentiles, coverage: Vec<Coverage>, histogram: Vec<Bucket> }
    Percentiles { p50: f64, p75: f64, p90: f64, p95: f64, p99: f64 }
    Coverage { seconds: u32, percent: f64 }
    Bucket { label: String, percent: f64 }
    Deep {
        sessions: usize,
        token_coverage_percent: f64,
        model_coverage_percent: f64,
        duration_coverage_percent: f64,
        tokens: Numbers,
        duration_sec: Numbers,
        models: Vec<Ranked>,
        sessions_by_day: Vec<Day>,
    }
    Numbers { count: usize, mean: f64, median: f64, p95: f64 }
    Ranked { name: String, count: usize }
    Day { day: String, count: usize }
}

/// The samples of one harness inside a period.
#[derive(Clone, Default)]
struct Tally {
    sessions: usize,
    with_patches: usize,
    tool_calls: usize,
    patch_calls: usize,
    writes: usize,
    repeated_files: usize,
    gaps: Vec<f64>,
    revisits: Vec<f64>,
    tokens: Vec<f64>,
    durations: Vec<f64>,
    models: BTreeMap<String, usize>,
    days: BTreeMap<String, usize>,
}

/// One period of a report being counted.
pub(super) struct Window {
    days: u32,
    now_ms: i64,
    pub since_ms: i64,
    harnesses: BTreeMap<Source, (Tally, HarnessState)>,
}

impl Window {
    pub fn new(days: u32, now_ms: i64) -> Self {
        let blank = || (Tally::default(), HarnessState { state: State::Pending, reason: None });
        Self { days, now_ms, since_ms: now_ms - i64::from(days) * DAY_MS, harnesses: Source::ALL.map(|source| (source, blank())).into() }
    }

    pub fn source(&mut self, source: Source, seen: &Seen) {
        let (state, reason) = match seen {
            Seen::Whole => (State::Ready, None),
            Seen::Partial(reason) => (State::Partial, Some(reason.clone())),
            Seen::Unavailable(reason) => (State::Unavailable, Some(reason.clone())),
        };
        if let Some(entry) = self.harnesses.get_mut(&source) {
            entry.1 = HarnessState { state, reason };
        }
    }

    /// A session belongs to the period of its last activity; of its calls only those of the period count.
    pub fn add(&mut self, source: Source, session: &Session) {
        let since_ms = self.since_ms;
        let Some((last_ms, (tally, _))) = session.last_ms.filter(|last| *last >= since_ms).zip(self.harnesses.get_mut(&source)) else {
            return;
        };
        tally.sessions += 1;
        *tally.days.entry(day(last_ms)).or_default() += 1;
        tally.tokens.extend(session.tokens.map(|tokens| tokens as f64));
        tally.durations.extend(session.first_ms.map(|first| (last_ms - first).max(0) as f64 / 1000.));
        if let Some(model) = session.model.as_ref().filter(|model| !model.starts_with('<')) {
            *tally.models.entry(model.clone()).or_default() += 1;
        }
        let mut calls = Vec::new();
        let mut files: HashMap<&str, Vec<i64>> = HashMap::new();
        for event in session.events.iter().filter(|event| event.at_ms >= since_ms) {
            calls.push(event.at_ms);
            tally.patch_calls += usize::from(!event.paths.is_empty());
            tally.writes += event.paths.len();
            for path in &event.paths {
                files.entry(path).or_default().push(event.at_ms);
            }
        }
        tally.tool_calls += calls.len();
        tally.with_patches += usize::from(!files.is_empty());
        tally.gaps.extend(gaps(calls));
        for times in files.into_values() {
            let returns = gaps(times);
            tally.repeated_files += usize::from(!returns.is_empty());
            tally.revisits.extend(returns);
        }
    }

    pub fn report(self) -> Report {
        let mut all = Tally::default();
        let mut by_harness = Vec::new();
        for (harness, (tally, source)) in self.harnesses {
            all.join(&tally);
            let (sample, activity_gaps, same_file_revisits, deep) = tally.numbers();
            by_harness.push(Harness { harness, source, sample, activity_gaps, same_file_revisits, deep });
        }
        let (sample, activity_gaps, same_file_revisits, deep) = all.numbers();
        Report {
            schema_version: 3,
            generated_at: iso(self.now_ms),
            window_days: self.days,
            source: Origin {
                caveat_ru: "Статистика объединяет успешно завершённые вызовы инструментов Codex, OpenCode и ZCode. Недоступный источник не считается нулевой активностью.".into(),
            },
            recommendation: Recommendation { inactivity_lease_sec: lease(activity_gaps.percentiles_sec.p95) },
            sample,
            activity_gaps,
            same_file_revisits,
            deep,
            by_harness,
        }
    }
}

/// A report with nothing counted yet.
pub fn empty(days: u32, now_ms: i64) -> Report {
    Window::new(days, now_ms).report()
}

impl Tally {
    fn join(&mut self, other: &Self) {
        self.sessions += other.sessions;
        self.with_patches += other.with_patches;
        self.tool_calls += other.tool_calls;
        self.patch_calls += other.patch_calls;
        self.writes += other.writes;
        self.repeated_files += other.repeated_files;
        self.gaps.extend(&other.gaps);
        self.revisits.extend(&other.revisits);
        self.tokens.extend(&other.tokens);
        self.durations.extend(&other.durations);
        for (into, from) in [(&mut self.models, &other.models), (&mut self.days, &other.days)] {
            for (name, count) in from {
                *into.entry(name.clone()).or_default() += count;
            }
        }
    }

    fn numbers(self) -> (Sample, Distribution, Distribution, Deep) {
        let known = |count: usize| percent(count, self.sessions);
        let mut models: Vec<_> = self.models.iter().map(|(name, count)| Ranked { name: name.clone(), count: *count }).collect();
        models.sort_by_key(|model| std::cmp::Reverse(model.count));
        let deep = Deep {
            sessions: self.sessions,
            token_coverage_percent: known(self.tokens.len()),
            model_coverage_percent: known(self.models.values().sum()),
            duration_coverage_percent: known(self.durations.len()),
            tokens: numbers(self.tokens),
            duration_sec: numbers(self.durations),
            models,
            sessions_by_day: self.days.into_iter().map(|(day, count)| Day { day, count }).collect(),
        };
        let sample = Sample {
            session_files: self.sessions,
            sessions_with_patches: self.with_patches,
            tool_calls: self.tool_calls,
            patch_calls: self.patch_calls,
            path_write_events: self.writes,
            repeated_file_series: self.repeated_files,
        };
        (sample, distribution(self.gaps), distribution(self.revisits), deep)
    }
}

fn iso(at_ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(at_ms).unwrap_or_default().format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

fn day(at_ms: i64) -> String {
    iso(at_ms)[..10].to_owned()
}

/// Seconds between neighbours. Things of one moment are one.
pub(super) fn gaps(times: Vec<i64>) -> Vec<f64> {
    let times: Vec<i64> = times.into_iter().collect::<BTreeSet<_>>().into_iter().collect();
    times.windows(2).map(|pair| (pair[1] - pair[0]) as f64 / 1000.).collect()
}

fn percent(part: usize, whole: usize) -> f64 {
    if whole == 0 { 0. } else { part as f64 * 100. / whole as f64 }
}

/// The value at a share of a sorted list, between its neighbours when it falls there.
pub(super) fn percentile(sorted: &[f64], share: f64) -> f64 {
    let Some(last) = sorted.len().checked_sub(1) else { return 0. };
    let at = last as f64 * share;
    let (low, high) = (sorted[at.floor() as usize], sorted[at.ceil() as usize]);
    low + (high - low) * at.fract()
}

fn numbers(mut values: Vec<f64>) -> Numbers {
    values.sort_by(f64::total_cmp);
    Numbers {
        count: values.len(),
        mean: if values.is_empty() { 0. } else { values.iter().sum::<f64>() / values.len() as f64 },
        median: percentile(&values, 0.5),
        p95: percentile(&values, 0.95),
    }
}

const BUCKETS: [(&str, f64); 8] = [
    ("≤30 с", 30.),
    ("30–60 с", 60.),
    ("1–2 мин", 120.),
    ("2–3 мин", 180.),
    ("3–5 мин", 300.),
    ("5–15 мин", 900.),
    ("15–60 мин", 3600.),
    (">60 мин", f64::INFINITY),
];

pub(super) fn distribution(mut values: Vec<f64>) -> Distribution {
    values.sort_by(f64::total_cmp);
    let within = |seconds: f64| values.partition_point(|value| *value <= seconds);
    let mut below = 0;
    let histogram = BUCKETS
        .iter()
        .map(|(label, up_to)| {
            let count = within(*up_to) - below;
            below += count;
            Bucket { label: (*label).into(), percent: percent(count, values.len()) }
        })
        .collect();
    let at = |share| percentile(&values, share);
    Distribution {
        count: values.len(),
        percentiles_sec: Percentiles { p50: at(0.5), p75: at(0.75), p90: at(0.9), p95: at(0.95), p99: at(0.99) },
        coverage: [30, 60, 120, 180, 300].map(|seconds| Coverage { seconds, percent: percent(within(seconds.into()), values.len()) }).into(),
        histogram,
    }
}

/// The advised silence before a lease ends: p95 in steps of 15 s, from one minute to three.
fn lease(p95: f64) -> u32 {
    ((p95 / 15.).ceil() as u32).saturating_mul(15).clamp(60, 180)
}
