//! Pure: the spans between two moments at which the used percent changed,
//! with the tokens spent in each span.
use super::{Reading, Spent, Step, minute, weeks};
use std::collections::{BTreeMap, BTreeSet};

/// A change seen only after a longer gap in the readings has no known moment.
pub const GAP_MS: i64 = 5 * 60_000;

struct Span {
    reset_at: i64,
    percent: f64,
    first_ms: i64,
    last_ms: i64,
}

enum Mark {
    /// The percent rose; `sharp` when its moment is known.
    Change { at_ms: i64, percent: f64, sharp: bool },
    /// A new week or a free reset: no step across it.
    Break,
}

fn spans(readings: &[Reading], breaks: &[i64]) -> Vec<Span> {
    // Steps are measured on the longest window the account has (the week).
    let longest = readings.iter().map(|r| r.period_s).max().unwrap_or_default();
    let mut rows: Vec<&Reading> = readings.iter().filter(|r| r.period_s == longest).collect();
    rows.sort_by_key(|r| (r.first_ms, r.last_ms));
    let mut out: Vec<Span> = Vec::new();
    for row in rows {
        match out.last_mut() {
            // Several sources (plan answers, rollouts) may see the same value.
            Some(last) if weeks::same_value(last.reset_at, last.percent, row.reset_at, row.percent)
                && !crosses_break(breaks, last.first_ms, row.first_ms) => {
                last.last_ms = last.last_ms.max(row.last_ms);
            }
            _ => out.push(Span { reset_at: row.reset_at, percent: row.percent, first_ms: row.first_ms, last_ms: row.last_ms }),
        }
    }
    out
}

fn marks(spans: &[Span], breaks: &[i64]) -> Vec<Mark> {
    spans
        .windows(2)
        .filter_map(|pair| {
            let (a, b) = (&pair[0], &pair[1]);
            if !weeks::continues(a.reset_at, a.percent, b.reset_at, b.percent) || crosses_break(breaks, a.first_ms, b.first_ms) {
                return Some(Mark::Break);
            }
            (b.percent > a.percent).then(|| Mark::Change {
                at_ms: b.first_ms,
                percent: b.percent,
                sharp: b.first_ms - a.last_ms <= GAP_MS,
            })
        })
        .collect()
}

fn tokens(spent: &[Spent], from_ms: i64, to_ms: i64) -> BTreeMap<String, super::Tokens> {
    let (from, to) = (minute(from_ms), minute(to_ms));
    let mut sums: BTreeMap<String, super::Tokens> = BTreeMap::new();
    for row in spent.iter().filter(|row| (from..to).contains(&row.minute_ms)) {
        let sum = sums.entry(row.model.clone()).or_default();
        for (x, y) in sum.iter_mut().zip(row.tokens) {
            *x += y;
        }
    }
    sums
}

/// The steps that begin at or after `from_ms`. A change with an unknown
/// moment joins the neighbouring spans until both ends are sharp. Tokens
/// belong to a step by the minute they were spent in.
pub fn steps(readings: &[Reading], spent: &[Spent], from_ms: i64) -> Vec<Step> {
    steps_with_breaks(readings, spent, from_ms, &[])
}

/// A discontinuity discovered in other, unmeasured observations. Break
/// timestamps are sorted; never use the excluded observation's percentage.
pub(crate) fn crosses_break(breaks: &[i64], from: i64, to: i64) -> bool {
    breaks.get(breaks.partition_point(|at| *at <= from)).is_some_and(|at| *at <= to)
}

pub(crate) fn steps_with_breaks(readings: &[Reading], spent: &[Spent], from_ms: i64, breaks: &[i64]) -> Vec<Step> {
    let mut out = Vec::new();
    let mut anchor: Option<(i64, f64)> = None;
    for mark in marks(&spans(readings, breaks), breaks) {
        match mark {
            Mark::Break => anchor = None,
            Mark::Change { sharp: false, .. } => {}
            Mark::Change { at_ms, percent, sharp: true } => {
                if let Some((start, base)) = anchor.filter(|(start, _)| *start >= from_ms) {
                    out.push(Step {
                        percent: percent - base,
                        hours: ((at_ms - start) as f64 / 3_600_000. * 10_000.).round() / 10_000.,
                        tokens: tokens(spent, start, at_ms),
                    });
                }
                anchor = Some((at_ms, percent));
            }
        }
    }
    out
}

/// The accounts whose readings and tokens belong to `account`: itself, the
/// Codex weeks (`codex@<reset_at>`) whose reset moment is one of its own
/// week ends or up to three weeks before one, and the accounts `links`
/// names for it (an OpenCode route or a Claude Code folder).
pub fn members(account: &str, readings: &[Reading], candidates: &[String], links: &BTreeMap<String, String>) -> BTreeSet<String> {
    let weeks_of: Vec<(i64, i64)> = readings
        .iter()
        .filter(|r| r.account == account && r.reset_at > 0)
        .map(|r| (r.reset_at, r.period_s))
        .collect();
    let codex_week = |candidate: &str| {
        let Some(reset) = candidate.strip_prefix("codex@").and_then(|r| r.parse::<i64>().ok()) else {
            return false;
        };
        weeks_of.iter().any(|(own, period)| {
            let back = if *period >= 6 * 86_400 { 3 } else { 0 };
            (0..=back).any(|k| weeks::same_week(*own - k * period, reset))
        })
    };
    let mut out: BTreeSet<String> = candidates
        .iter()
        .filter(|c| links.get(*c).is_some_and(|to| to == account) || (account.starts_with("codex:") && codex_week(c.as_str())))
        .cloned()
        .collect();
    out.insert(account.to_owned());
    out
}

#[cfg(test)]
#[path = "steps_tests.rs"]
mod tests;
