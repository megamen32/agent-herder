//! Pure fit of how much of a subscription limit each model takes per dollar of API price.
//!
//! Input is a list of steps: how many percent of the limit moved, how many hours the step
//! lasted and how many tokens each model spent in it (`[input without cached, output,
//! cache_read, cache_write]`). Prices are dollars per 1M tokens in the same order.
//! The percent of a step is modelled as `sum(weight_model * dollars_model) + weight_time *
//! hours`, all weights non-negative. The time term stands for use that no log shows (chats
//! on the web, another computer). Confidence comes from a bootstrap over whole steps driven
//! by a small generator seeded by the caller, so the same input always gives the same output.
//! No I/O, clock or global randomness here; reading the data and showing it live happen elsewhere.
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Tokens or prices in the order `[input without cached, output, cache_read, cache_write]`.
pub type Tokens = [f64; 4];

/// Bootstrap rounds behind every interval.
pub const ROUNDS: usize = 400;
/// A model below this share of all dollars is not fitted: it gets the account's common rate.
pub const MINOR_SHARE: f64 = 0.05;
/// The time term is kept only when it explains more than this share of the percent.
pub const OUTSIDE_MIN: f64 = 0.10;
/// Outside use above this share caps every level at `rough`.
pub const OUTSIDE_CAP: f64 = 0.25;
/// A model whose dollars the other columns explain up to this unexplained share cannot be
/// told apart from them (for example, it always comes in the same mix with another model).
pub const SEPARABLE_MIN: f64 = 0.01;
const MAX_SWEEPS: usize = 5000;
const TOLERANCE: f64 = 1e-12;
/// Key of the time term among the weights of a round; cannot clash with a model name.
const TIME: &str = "\u{0}time";

#[derive(Clone, Debug, Default, Deserialize, Serialize, PartialEq)]
pub struct Step {
    pub percent: f64,
    pub hours: f64,
    #[serde(default)]
    pub tokens: BTreeMap<String, Tokens>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Good,
    Rough,
    None,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Interval {
    pub low: f64,
    pub high: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct ModelRate {
    pub model: String,
    /// Steps in which the model spent anything.
    pub steps: usize,
    pub percent_per_dollar: f64,
    pub percent_per_dollar_interval: Interval,
    pub dollars_per_percent: Option<f64>,
    pub dollars_per_percent_interval: Option<Interval>,
    /// Tokens of all four kinds per 1 % at the real mix of this model on this account.
    pub tokens_per_percent: Option<f64>,
    pub tokens_per_percent_interval: Option<Interval>,
    /// The rate is the account's common rate, not fitted for this model.
    pub estimated: bool,
    pub level: Level,
}

#[derive(Clone, Debug, PartialEq, Deserialize, Serialize)]
pub struct Account {
    pub steps: usize,
    /// Steps containing both priced and unpriced models are covered by the
    /// readings but excluded from the fit, because their split is unknowable.
    pub excluded_steps: usize,
    /// Sum of percent over all steps: how much of the limit the data spans.
    pub percent_covered: f64,
    /// Share of the percent explained by use no log shows; 0 when none was found.
    pub outside_use: f64,
    /// Models seen in the steps without a price: their use counts as outside use.
    pub unpriced: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Fit {
    pub account: Account,
    pub models: Vec<ModelRate>,
    #[serde(skip)]
    point: BTreeMap<String, f64>,
    #[serde(skip)]
    rounds: Vec<BTreeMap<String, f64>>,
    #[serde(skip)]
    totals: BTreeMap<String, Tokens>,
    #[serde(skip)]
    prices: BTreeMap<String, Tokens>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Ratio {
    /// How many times more of the limit model `a` takes than model `b` at equal tokens.
    pub value: f64,
    /// From the same bootstrap rounds; `None` when too many rounds leave it undefined.
    pub interval: Option<Interval>,
}

fn finite(x: f64) -> f64 {
    if x.is_finite() {
        x.max(0.0)
    } else {
        0.0
    }
}

fn dollars(tokens: &Tokens, price: &Tokens) -> f64 {
    tokens
        .iter()
        .zip(price)
        .map(|(t, p)| finite(*t) * finite(*p))
        .sum::<f64>()
        / 1e6
}

/// One step of splitmix64: the next state and its output.
fn splitmix(state: u64) -> (u64, u64) {
    let next = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let z = (next ^ (next >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    (next, z ^ (z >> 31))
}

/// A number in `0..n` and the next state.
fn below(state: u64, n: usize) -> (u64, usize) {
    let (next, z) = splitmix(state);
    (next, ((u128::from(z) * n as u128) >> 64) as usize)
}

/// Linear interpolation between order statistics of already sorted values.
fn percentile(sorted: &[f64], p: f64) -> f64 {
    match sorted.len() {
        0 => 0.0,
        n => {
            let x = p * (n - 1) as f64;
            let lo = x.floor() as usize;
            let hi = (lo + 1).min(n - 1);
            sorted[lo] + (sorted[hi] - sorted[lo]) * (x - lo as f64)
        }
    }
}

fn interval(values: impl Iterator<Item = f64>) -> Interval {
    let mut sorted: Vec<f64> = values.collect();
    sorted.sort_by(f64::total_cmp);
    Interval {
        low: percentile(&sorted, 0.025),
        high: percentile(&sorted, 0.975),
    }
}

fn normal_equations(rows: &[Vec<f64>], y: &[f64]) -> (Vec<Vec<f64>>, Vec<f64>) {
    let k = rows.first().map_or(0, Vec::len);
    let a = (0..k)
        .map(|i| {
            (0..k)
                .map(|j| rows.iter().map(|r| r[i] * r[j]).sum())
                .collect()
        })
        .collect();
    let b = (0..k)
        .map(|i| rows.iter().zip(y).map(|(r, v)| r[i] * v).sum())
        .collect();
    (a, b)
}

/// Coordinate descent on the normal equations, clamped at zero when `nonneg`.
fn solve(a: &[Vec<f64>], b: &[f64], nonneg: bool) -> Vec<f64> {
    let k = b.len();
    let sweep = |w: Vec<f64>| {
        (0..k).fold((w, 0.0_f64), |(w, delta), j| {
            if a[j][j] <= 0.0 {
                return (w, delta);
            }
            let rest: f64 = (0..k).filter(|&i| i != j).map(|i| a[j][i] * w[i]).sum();
            let raw = (b[j] - rest) / a[j][j];
            let next = if nonneg { raw.max(0.0) } else { raw };
            let delta = delta.max((next - w[j]).abs());
            let w = w
                .iter()
                .enumerate()
                .map(|(i, v)| if i == j { next } else { *v })
                .collect();
            (w, delta)
        })
    };
    (0..MAX_SWEEPS)
        .try_fold(vec![0.0; k], |w, _| match sweep(w) {
            (w, delta) if delta <= TOLERANCE => Err(w),
            (w, _) => Ok(w),
        })
        .unwrap_or_else(|w| w)
}

fn nnls(rows: &[Vec<f64>], y: &[f64]) -> Vec<f64> {
    let (a, b) = normal_equations(rows, y);
    solve(&a, &b, true)
}

/// Share of column `j` that the other columns cannot explain (1 = independent, 0 = a
/// combination of them).
fn unexplained(rows: &[Vec<f64>], j: usize) -> f64 {
    let column: Vec<f64> = rows.iter().map(|r| r[j]).collect();
    let norm: f64 = column.iter().map(|v| v * v).sum();
    if norm <= 0.0 {
        return 0.0;
    }
    let others: Vec<Vec<f64>> = rows
        .iter()
        .map(|r| {
            r.iter()
                .enumerate()
                .filter(|(i, _)| *i != j)
                .map(|(_, v)| *v)
                .collect()
        })
        .collect();
    let (a, b) = normal_equations(&others, &column);
    let beta = solve(&a, &b, false);
    let explained: f64 = beta.iter().zip(&b).map(|(x, y)| x * y).sum();
    ((norm - explained) / norm).clamp(0.0, 1.0)
}

/// Resampled row indices of every round, one stream from the seed shared by all rounds.
fn resamples(seed: u64, n: usize, rounds: usize) -> Vec<Vec<usize>> {
    if n == 0 {
        return vec![Vec::new(); rounds];
    }
    (0..rounds)
        .scan(seed, |state, _| {
            let picks = (0..n)
                .map(|_| {
                    let (next, i) = below(*state, n);
                    *state = next;
                    i
                })
                .collect::<Vec<usize>>();
            Some(picks)
        })
        .collect()
}

/// Everything the fit needs, derived once from the input.
struct Prepared {
    fitted: Vec<String>,
    minor: Vec<String>,
    /// Dollars of each priced model per step that has any priced dollars.
    rows: Vec<BTreeMap<String, f64>>,
    percent: Vec<f64>,
    hours: Vec<f64>,
    /// Percent left after the minor models' part at the common rate.
    target: Vec<f64>,
    all_percent: f64,
    tokenless_percent: f64,
    excluded_steps: usize,
    totals_dollars: BTreeMap<String, f64>,
}

fn prepare(steps: &[Step], prices: &BTreeMap<String, Tokens>) -> Prepared {
    let priced: Vec<(f64, f64, BTreeMap<String, f64>, bool)> = steps
        .iter()
        .map(|s| {
            let row = s
                .tokens
                .iter()
                .filter_map(|(m, t)| prices.get(m).map(|p| (m.clone(), dollars(t, p))))
                .collect();
            let has_unpriced = s.tokens.keys().any(|m| !prices.contains_key(m));
            (finite(s.percent), finite(s.hours), row, has_unpriced)
        })
        .collect();
    let all_percent: f64 = priced.iter().map(|(p, _, _, _)| p).sum();
    let has_dollars = |row: &BTreeMap<String, f64>| row.values().sum::<f64>() > 0.0;
    let tokenless_percent = priced
        .iter()
        .filter(|(_, _, r, unpriced)| !*unpriced && !has_dollars(r))
        .map(|(p, _, _, _)| p)
        .sum();
    let excluded_steps = priced.iter().filter(|(_, _, _, unpriced)| *unpriced).count();
    let used: Vec<_> = priced
        .into_iter()
        .filter(|(_, _, r, unpriced)| !unpriced && has_dollars(r))
        .collect();
    let spent_on = |m: &String| {
        used.iter()
            .map(|(_, _, r, _)| r.get(m).copied().unwrap_or(0.0))
            .sum::<f64>()
    };
    let totals_dollars: BTreeMap<String, f64> = steps
        .iter()
        .flat_map(|s| s.tokens.keys())
        .filter(|m| prices.contains_key(*m))
        .map(|m| (m.clone(), spent_on(m)))
        .collect();
    let all_dollars: f64 = totals_dollars.values().sum();
    let used_percent: f64 = used.iter().map(|(p, _, _, _)| p).sum();
    let common = if all_dollars > 0.0 {
        used_percent / all_dollars
    } else {
        0.0
    };
    let major = |m: &String| all_dollars > 0.0 && totals_dollars[m] / all_dollars >= MINOR_SHARE;
    let fitted: Vec<String> = totals_dollars
        .keys()
        .filter(|m| major(m))
        .cloned()
        .collect();
    let minor: Vec<String> = totals_dollars
        .keys()
        .filter(|m| !major(m))
        .cloned()
        .collect();
    let target = used
        .iter()
        .map(|(p, _, r, _)| {
            p - common
                * minor
                    .iter()
                    .map(|m| r.get(m).copied().unwrap_or(0.0))
                    .sum::<f64>()
        })
        .collect();
    Prepared {
        fitted,
        minor,
        percent: used.iter().map(|(p, _, _, _)| *p).collect(),
        hours: used.iter().map(|(_, h, _, _)| *h).collect(),
        rows: used.into_iter().map(|(_, _, r, _)| r).collect(),
        target,
        all_percent,
        tokenless_percent,
        excluded_steps,
        totals_dollars,
    }
}

impl Prepared {
    fn design(&self, with_time: bool) -> Vec<Vec<f64>> {
        self.rows
            .iter()
            .zip(&self.hours)
            .map(|(r, h)| {
                self.fitted
                    .iter()
                    .map(|m| r.get(m).copied().unwrap_or(0.0))
                    .chain(with_time.then_some(*h))
                    .collect()
            })
            .collect()
    }

    /// Common rate (percent per dollar) over the chosen rows.
    fn common(&self, picks: &[usize]) -> f64 {
        let percent: f64 = picks.iter().map(|&i| self.percent[i]).sum();
        let spent: f64 = picks
            .iter()
            .map(|&i| self.rows[i].values().sum::<f64>())
            .sum();
        if spent > 0.0 {
            percent / spent
        } else {
            0.0
        }
    }

    /// Weights of every priced model, and of the time term when the design has it.
    fn weights(&self, design: &[Vec<f64>], picks: &[usize]) -> BTreeMap<String, f64> {
        let rows: Vec<Vec<f64>> = picks.iter().map(|&i| design[i].clone()).collect();
        let y: Vec<f64> = picks.iter().map(|&i| self.target[i]).collect();
        let w = nnls(&rows, &y);
        let common = self.common(picks);
        let fitted = self.fitted.iter().cloned().zip(w.iter().copied());
        let minor = self.minor.iter().map(|m| (m.clone(), common));
        let time = w.get(self.fitted.len()).map(|t| (TIME.to_string(), *t));
        fitted.chain(minor).chain(time).collect()
    }
}

struct Run {
    design: Vec<Vec<f64>>,
    point: BTreeMap<String, f64>,
    rounds: Vec<BTreeMap<String, f64>>,
}

fn run(prep: &Prepared, seed: u64, with_time: bool) -> Run {
    let design = prep.design(with_time);
    let all: Vec<usize> = (0..design.len()).collect();
    let point = prep.weights(&design, &all);
    let rounds = resamples(seed, design.len(), ROUNDS)
        .iter()
        .map(|picks| prep.weights(&design, picks))
        .collect();
    Run {
        design,
        point,
        rounds,
    }
}

fn within(value: f64, band: Interval, share: f64) -> bool {
    value > 0.0 && band.low >= value * (1.0 - share) && band.high <= value * (1.0 + share)
}

fn invert(band: Interval) -> Option<Interval> {
    (band.low > 0.0).then(|| Interval {
        low: 1.0 / band.high,
        high: 1.0 / band.low,
    })
}

fn scale(band: Option<Interval>, factor: Option<f64>) -> Option<Interval> {
    band.zip(factor).map(|(b, f)| Interval {
        low: b.low * f,
        high: b.high * f,
    })
}

fn weight(w: &BTreeMap<String, f64>, key: &str) -> f64 {
    w.get(key).copied().unwrap_or(0.0)
}

fn level(
    separable: bool,
    spent: f64,
    used_in: usize,
    rate: f64,
    band: Interval,
    capped: bool,
) -> Level {
    let raw = if !separable || spent <= 0.0 {
        Level::None
    } else if used_in >= 15 && within(rate, band, 0.15) {
        Level::Good
    } else if used_in >= 6 && within(rate, band, 0.5) {
        Level::Rough
    } else {
        Level::None
    };
    if capped && raw == Level::Good {
        Level::Rough
    } else {
        raw
    }
}

fn token_totals(steps: &[Step], prices: &BTreeMap<String, Tokens>) -> BTreeMap<String, Tokens> {
    let names: BTreeSet<&String> = steps
        .iter()
        .flat_map(|s| s.tokens.keys())
        .filter(|m| prices.contains_key(*m))
        .collect();
    names
        .into_iter()
        .map(|m| {
            let sum = |i: usize| {
                steps
                    .iter()
                    .filter_map(|s| s.tokens.get(m))
                    .map(|t| finite(t[i]))
                    .sum()
            };
            (m.clone(), std::array::from_fn(sum))
        })
        .collect()
}

/// Fit the rates of every priced model on one account. Same input, same output.
pub fn fit(steps: &[Step], prices: &BTreeMap<String, Tokens>, seed: u64) -> Fit {
    let prep = prepare(steps, prices);
    let share = |part: f64| {
        if prep.all_percent > 0.0 {
            part / prep.all_percent
        } else {
            0.0
        }
    };
    let timed = run(&prep, seed, true);
    let time_low = interval(timed.rounds.iter().map(|r| weight(r, TIME))).low;
    let time_share = share(weight(&timed.point, TIME) * prep.hours.iter().sum::<f64>());
    let keep_time = time_low > 0.0 && time_share > OUTSIDE_MIN;
    let chosen = if keep_time {
        timed
    } else {
        run(&prep, seed, false)
    };
    let found_time = if keep_time { time_share } else { 0.0 };
    let outside_use = (found_time + share(prep.tokenless_percent)).clamp(0.0, 1.0);
    let totals = token_totals(steps, prices);
    let models = prep
        .totals_dollars
        .iter()
        .map(|(m, spent)| {
            let column = prep.fitted.iter().position(|f| f == m);
            let rate = weight(&chosen.point, m);
            let band = interval(chosen.rounds.iter().map(|r| weight(r, m)));
            let used_in = prep.rows.iter().filter(|r| weight(r, m) > 0.0).count();
            let separable = column.is_none_or(|j| unexplained(&chosen.design, j) >= SEPARABLE_MIN);
            let tokens: f64 = totals.get(m).map_or(0.0, |t| t.iter().sum());
            let tokens_per_dollar = (*spent > 0.0).then(|| tokens / spent);
            let dollars_per_percent = (rate > 0.0).then(|| 1.0 / rate);
            let dollars_band = invert(band);
            let capped = column.is_none() || outside_use > OUTSIDE_CAP;
            ModelRate {
                model: m.clone(),
                steps: used_in,
                percent_per_dollar: rate,
                percent_per_dollar_interval: band,
                dollars_per_percent,
                dollars_per_percent_interval: dollars_band,
                tokens_per_percent: dollars_per_percent
                    .zip(tokens_per_dollar)
                    .map(|(d, t)| d * t),
                tokens_per_percent_interval: scale(dollars_band, tokens_per_dollar),
                estimated: column.is_none(),
                level: level(separable, *spent, used_in, rate, band, capped),
            }
        })
        .collect();
    let unpriced: BTreeSet<String> = steps
        .iter()
        .flat_map(|s| s.tokens.keys())
        .filter(|m| !prices.contains_key(*m))
        .cloned()
        .collect();
    Fit {
        account: Account {
            steps: steps.len(),
            excluded_steps: prep.excluded_steps,
            percent_covered: prep.all_percent,
            outside_use,
            unpriced: unpriced.into_iter().collect(),
        },
        models,
        point: chosen.point,
        rounds: chosen.rounds,
        totals,
        prices: prices.clone(),
    }
}

/// How many times more of the limit model `a` takes than model `b` for the same tokens,
/// on the combined token mix of both on this account. The interval comes from the same
/// bootstrap rounds as the rates, so the two models' errors are not counted twice.
pub fn ratio(fit: &Fit, a: &str, b: &str) -> Option<Ratio> {
    let (ta, tb) = (fit.totals.get(a)?, fit.totals.get(b)?);
    let mix: Tokens = std::array::from_fn(|i| ta[i] + tb[i]);
    let pa = dollars(&mix, fit.prices.get(a)?);
    let pb = dollars(&mix, fit.prices.get(b)?);
    let at = |w: &BTreeMap<String, f64>| {
        let den = weight(w, b) * pb;
        if den > 0.0 {
            weight(w, a) * pa / den
        } else {
            f64::INFINITY
        }
    };
    let value = at(&fit.point);
    if !value.is_finite() {
        return None;
    }
    let band = interval(fit.rounds.iter().map(at));
    let known = band.high.is_finite() && !fit.rounds.is_empty();
    Some(Ratio {
        value,
        interval: known.then_some(band),
    })
}

#[cfg(test)]
#[path = "limit_fit_tests.rs"]
mod tests;
