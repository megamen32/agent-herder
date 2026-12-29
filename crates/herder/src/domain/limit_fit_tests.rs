use super::*;

const FIXTURE: &str = include_str!("../../tests/fixtures/limit-steps-2026-12-28.json");
const SOL: &str = "gpt-6.2-sol";
const ASTRA: &str = "gpt-6.3-astra";
const A_PRICE: Tokens = [2.0, 10.0, 0.1, 2.0];
const B_PRICE: Tokens = [8.0, 40.0, 0.4, 8.0];

fn fixture_prices() -> BTreeMap<String, Tokens> {
    [
        (SOL, [2.0, 10.0, 0.1, 2.0]),
        (ASTRA, [8.0, 40.0, 0.4, 8.0]),
        ("gpt-6-luna", [0.1, 0.5, 0.01, 0.1]),
        ("gpt-6.1-terra", [1.0, 5.0, 0.05, 1.0]),
    ]
    .into_iter()
    .map(|(m, p)| (m.to_string(), p))
    .collect()
}

fn ab_prices() -> BTreeMap<String, Tokens> {
    [("a".to_string(), A_PRICE), ("b".to_string(), B_PRICE)]
        .into_iter()
        .collect()
}

fn rate<'a>(fit: &'a Fit, model: &str) -> &'a ModelRate {
    fit.models
        .iter()
        .find(|r| r.model == model)
        .expect("model in the fit")
}

fn unit(state: u64) -> (u64, f64) {
    let (next, z) = splitmix(state);
    (next, (z >> 11) as f64 / (1u64 << 53) as f64)
}

/// Usage in small chunks with known weights; a step is written each time the cumulative
/// percent crosses a whole percent, so percent is always whole, as the provider shows it.
/// The mix changes every 25 chunks (only `a`, only `b`, both) unless `constant`, where `b`
/// always spends exactly twice the tokens of `a`.
fn synthetic(
    seed: u64,
    chunks: usize,
    wa: f64,
    wb: f64,
    per_hour: f64,
    constant: bool,
) -> Vec<Step> {
    struct State {
        rng: u64,
        cum: f64,
        last: f64,
        a: Tokens,
        b: Tokens,
        hours: f64,
        steps: Vec<Step>,
    }
    let add = |x: Tokens, y: Tokens| -> Tokens { std::array::from_fn(|i| x[i] + y[i]) };
    let start = State {
        rng: seed,
        cum: 0.0,
        last: 0.0,
        a: [0.0; 4],
        b: [0.0; 4],
        hours: 0.0,
        steps: Vec::new(),
    };
    let end = (0..chunks).fold(start, |s, chunk| {
        let (rng, u1) = unit(s.rng);
        let (rng, u2) = unit(rng);
        let (rng, u3) = unit(rng);
        let (rng, u4) = unit(rng);
        let (rng, u5) = unit(rng);
        let regime = if constant { 2 } else { (chunk / 25) % 3 };
        let ta = if regime != 1 {
            [u1 * 200_000.0, u1 * 20_000.0, u2 * 4e6, 0.0]
        } else {
            [0.0; 4]
        };
        let tb = match (regime, constant) {
            (0, _) => [0.0; 4],
            (_, true) => ta.map(|x| 2.0 * x),
            _ => [u3 * 100_000.0, u3 * 10_000.0, u4 * 2e6, 0.0],
        };
        let h = u5 * 0.05;
        let cum = s.cum + wa * dollars(&ta, &A_PRICE) + wb * dollars(&tb, &B_PRICE) + per_hour * h;
        let (a, b, hours) = (add(s.a, ta), add(s.b, tb), s.hours + h);
        if cum.floor() > s.last {
            let tokens = [("a", a), ("b", b)]
                .into_iter()
                .filter(|(_, t)| t.iter().any(|v| *v > 0.0))
                .map(|(m, t)| (m.to_string(), t.map(f64::round)))
                .collect();
            let step = Step {
                percent: cum.floor() - s.last,
                hours,
                tokens,
            };
            let steps = s.steps.into_iter().chain([step]).collect();
            State {
                rng,
                cum,
                last: cum.floor(),
                a: [0.0; 4],
                b: [0.0; 4],
                hours: 0.0,
                steps,
            }
        } else {
            State {
                rng,
                cum,
                a,
                b,
                hours,
                ..s
            }
        }
    });
    end.steps
}

fn near(value: f64, truth: f64, share: f64) -> bool {
    (value - truth).abs() <= truth * share
}

#[test]
fn fixture_matches_the_hand_check() {
    let steps: Vec<Step> = serde_json::from_str(FIXTURE).expect("fixture parses");
    let fit = fit(&steps, &fixture_prices(), 42);
    let sol = rate(&fit, SOL);
    let astra = rate(&fit, ASTRA);
    let sol_dollars = sol.dollars_per_percent.expect("sol rate");
    let astra_dollars = astra.dollars_per_percent.expect("astra rate");
    assert!(
        (10.0..=10.8).contains(&sol_dollars),
        "sol ${sol_dollars} per 1 %"
    );
    assert!(
        (21.7..=22.7).contains(&astra_dollars),
        "astra ${astra_dollars} per 1 %"
    );
    assert_eq!(
        (sol.level, astra.level),
        (Level::Good, Level::Good),
        "{sol:?} {astra:?}"
    );
    assert!(!sol.estimated && !astra.estimated);
    assert_eq!(fit.account.steps, 29);
    assert_eq!(fit.account.outside_use, 0.0);
    let luna = rate(&fit, "gpt-6-luna");
    assert!(luna.estimated && luna.level != Level::Good, "{luna:?}");
    let ratio = ratio(&fit, ASTRA, SOL).expect("ratio");
    assert!((1.80..=1.96).contains(&ratio.value), "{ratio:?}");
    let band = ratio.interval.expect("ratio interval");
    assert!(band.low <= 1.87 && 1.87 <= band.high, "{ratio:?}");
    let tokens = sol.tokens_per_percent.expect("tokens per 1 %");
    assert!(tokens > 0.0 && sol.tokens_per_percent_interval.is_some());
}

#[test]
fn same_input_same_output() {
    let steps: Vec<Step> = serde_json::from_str(FIXTURE).expect("fixture parses");
    assert_eq!(
        fit(&steps, &fixture_prices(), 7),
        fit(&steps, &fixture_prices(), 7)
    );
}

#[test]
fn known_weights_survive_whole_percent_rounding() {
    let steps = synthetic(7, 600, 0.1, 0.045, 0.0, false);
    assert!(steps.len() >= 30 && steps.iter().all(|s| s.percent.fract() == 0.0));
    let fit = fit(&steps, &ab_prices(), 1);
    let (a, b) = (rate(&fit, "a"), rate(&fit, "b"));
    assert!(near(a.percent_per_dollar, 0.1, 0.05), "{a:?}");
    assert!(near(b.percent_per_dollar, 0.045, 0.05), "{b:?}");
    assert!(a.percent_per_dollar_interval.low <= 0.1 && 0.1 <= a.percent_per_dollar_interval.high);
    assert!(
        b.percent_per_dollar_interval.low <= 0.045 && 0.045 <= b.percent_per_dollar_interval.high
    );
    assert_eq!((a.level, b.level), (Level::Good, Level::Good));
    assert_eq!(fit.account.outside_use, 0.0);
    let ratio = ratio(&fit, "b", "a").expect("ratio");
    assert!(near(ratio.value, 0.045 * 4.0 / 0.1, 0.08), "{ratio:?}");
}

#[test]
fn constant_mix_is_not_good() {
    let steps = synthetic(7, 600, 0.1, 0.045, 0.0, true);
    let fit = fit(&steps, &ab_prices(), 1);
    for model in ["a", "b"] {
        let r = rate(&fit, model);
        assert!(matches!(r.level, Level::Rough | Level::None), "{r:?}");
    }
}

#[test]
fn hourly_background_is_outside_use_and_keeps_weights() {
    let steps = synthetic(7, 600, 0.1, 0.045, 3.0, false);
    let fit = fit(&steps, &ab_prices(), 1);
    let (a, b) = (rate(&fit, "a"), rate(&fit, "b"));
    assert!(near(a.percent_per_dollar, 0.1, 0.10), "{a:?}");
    assert!(near(b.percent_per_dollar, 0.045, 0.10), "{b:?}");
    assert!(fit.account.outside_use > 0.25, "{:?}", fit.account);
    assert!(
        a.level != Level::Good && b.level != Level::Good,
        "outside use caps at rough"
    );
}

#[test]
fn zero_or_two_steps_give_none() {
    let empty = fit(&[], &ab_prices(), 1);
    assert_eq!(empty.account.steps, 0);
    assert!(empty.models.is_empty());
    assert_eq!(ratio(&empty, "a", "b"), None);
    let two: Vec<Step> = synthetic(7, 600, 0.1, 0.045, 0.0, false)
        .into_iter()
        .take(2)
        .collect();
    let fit = fit(&two, &ab_prices(), 1);
    assert_eq!(fit.account.steps, 2);
    assert!(!fit.models.is_empty());
    assert!(
        fit.models.iter().all(|r| r.level == Level::None),
        "{:?}",
        fit.models
    );
}

#[test]
fn model_that_costs_nothing_does_not_crash() {
    let prices: BTreeMap<String, Tokens> =
        [("a".to_string(), A_PRICE), ("free".to_string(), [0.0; 4])]
            .into_iter()
            .collect();
    let steps: Vec<Step> = (0..10_i32)
        .map(|i| Step {
            percent: 1.0,
            hours: 0.2,
            tokens: [
                (
                    "a".to_string(),
                    [50_000.0 * f64::from(i + 1), 0.0, 0.0, 0.0],
                ),
                ("free".to_string(), [1e6, 1e5, 0.0, 0.0]),
            ]
            .into_iter()
            .collect(),
        })
        .collect();
    let fit = fit(&steps, &prices, 3);
    let free = rate(&fit, "free");
    assert!(free.estimated && free.level == Level::None, "{free:?}");
    assert_eq!(free.tokens_per_percent, None);
    assert!(fit.models.iter().all(|r| r.percent_per_dollar.is_finite()));
    assert!(serde_json::to_string(&fit).is_ok());
}

#[test]
fn unpriced_models_and_tokenless_steps_are_outside_use() {
    let unpriced = Step {
        percent: 2.0,
        hours: 1.0,
        tokens: [("mystery".to_string(), [1e6, 1e5, 0.0, 0.0])]
            .into_iter()
            .collect(),
    };
    let tokenless = Step {
        percent: 3.0,
        hours: 1.0,
        tokens: BTreeMap::new(),
    };
    let steps: Vec<Step> = synthetic(7, 600, 0.1, 0.045, 0.0, false)
        .into_iter()
        .chain([unpriced, tokenless])
        .collect();
    let fit = fit(&steps, &ab_prices(), 1);
    let total = fit.account.percent_covered;
    assert!(
        fit.account.outside_use >= 5.0 / total - 1e-9,
        "{:?}",
        fit.account
    );
    assert_eq!(fit.account.unpriced, vec!["mystery".to_string()]);
    assert!(near(rate(&fit, "a").percent_per_dollar, 0.1, 0.05));
}

#[test]
fn mixed_priced_and_unpriced_steps_count_as_outside_use() {
    let mixed = Step {
        percent: 4.0,
        hours: 0.5,
        tokens: [
            ("a".to_string(), [1e6, 0.0, 0.0, 0.0]),
            ("mystery".to_string(), [1e6, 1e5, 0.0, 0.0]),
        ]
        .into_iter()
        .collect(),
    };
    let steps = synthetic(7, 600, 0.1, 0.045, 0.0, false)
        .into_iter()
        .chain([mixed])
        .collect::<Vec<_>>();
    let fit = fit(&steps, &ab_prices(), 1);
    assert!(
        fit.account.outside_use >= 4.0 / fit.account.percent_covered - 1e-9,
        "{:?}",
        fit.account
    );
    assert!(near(rate(&fit, "a").percent_per_dollar, 0.1, 0.05));
}
