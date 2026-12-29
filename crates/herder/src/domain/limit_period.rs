//! How much of a limit's period has passed: the thin mark on a limit bar.
//!
//! Pure: the clock is the argument `now` (unix seconds). No forecast from the
//! current speed: only the share of time passed beside the share used.
use serde_json::{Value, json};

pub const SESSION_SECONDS: u64 = 5 * 3600;
pub const WEEK_SECONDS: u64 = 7 * 86400;
/// Use ahead of time by more than this many points turns the bar amber.
pub const AHEAD_POINTS: f64 = 10.;
/// From this share used the bar is red whatever the time.
pub const RED_PERCENT: f64 = 95.;

/// Length of a window: the provider's own `limit_window_seconds` when given,
/// else 5 hours for a session or an interval, 7 days for a week, else unknown.
pub fn length_seconds(window: &str, limit_window_seconds: Option<u64>) -> Option<u64> {
    limit_window_seconds.filter(|s| *s > 0).or(match window {
        "session" | "interval" => Some(SESSION_SECONDS),
        "weekly" => Some(WEEK_SECONDS),
        _ => None,
    })
}

/// The length of a window object as read by `read_plans`.
pub fn window_length(window: &Value) -> Option<u64> {
    length_seconds(
        window["window"].as_str().unwrap_or_default(),
        window["limit_window_seconds"].as_u64(),
    )
}

/// Whose week ends at `reset`: weeks of one account end at the same moment of
/// the week, seconds apart between answers. Names without a moment never fit.
pub fn same_week<'a>(reset: i64, names: impl IntoIterator<Item = (&'a str, i64)>) -> Option<&'a str> {
    const WEEK: i64 = WEEK_SECONDS as i64;
    names
        .into_iter()
        .filter(|(_, end)| *end > 0)
        .map(|(name, end)| {
            let apart = (reset - end).rem_euclid(WEEK);
            (apart.min(WEEK - apart), name)
        })
        .filter(|(apart, _)| *apart <= 60)
        .min_by_key(|(apart, _)| *apart)
        .map(|(_, name)| name)
}

/// Share of the period passed, 0..=1. A reset in the past, a missing reset or
/// an unknown length gives None.
pub fn passed_share(reset_at: Option<i64>, length_seconds: Option<u64>, now: i64) -> Option<f64> {
    let (reset, length) = (reset_at?, length_seconds.filter(|l| *l > 0)? as f64);
    if reset <= now {
        return None;
    }
    let left = (reset - now) as f64;
    Some((1. - left / length).clamp(0., 1.))
}

/// Share of time passed minus share used, in points of 100. Positive: use is
/// behind the time (room to spare); negative: use is ahead of the time.
pub fn behind(used_percent: f64, reset_at: Option<i64>, length_seconds: Option<u64>, now: i64) -> Option<f64> {
    used_percent
        .is_finite()
        .then_some(())
        .and_then(|_| passed_share(reset_at, length_seconds, now))
        .map(|share| share * 100. - used_percent)
}

/// Colour of a bar: red from 95 % used, amber when use is ahead of the time
/// by more than 10 points, otherwise neutral.
pub fn tone(used_percent: f64, behind: Option<f64>) -> &'static str {
    if used_percent >= RED_PERCENT {
        "red"
    } else if behind.is_some_and(|b| b < -AHEAD_POINTS) {
        "amber"
    } else {
        "neutral"
    }
}

fn hours_minutes(seconds: u64) -> String {
    let (h, m) = (seconds / 3600, seconds % 3600 / 60);
    match (h, m) {
        (0, m) => format!("{m} мин"),
        (h, 0) => format!("{h} ч"),
        (h, m) => format!("{h} ч {m} мин"),
    }
}

/// «Сейчас: 7-й день из 7» for periods of whole days, else
/// «Сейчас: 1 ч 55 мин из 5 ч».
pub fn caption(reset_at: Option<i64>, length_seconds: Option<u64>, now: i64) -> Option<String> {
    passed_share(reset_at, length_seconds, now)?;
    let length = length_seconds?;
    // Whole seconds, not a float share: 1 h 55 min must not read 1 h 54 min.
    let passed = length.saturating_sub((reset_at? - now) as u64);
    Some(if length >= 2 * 86400 && length % 86400 == 0 {
        let days = length / 86400;
        format!("Сейчас: {}-й день из {days}", (passed / 86400 + 1).min(days))
    } else {
        format!("Сейчас: {} из {}", hours_minutes(passed), hours_minutes(length))
    })
}

/// How a period is named after «прошло 93 %»: «недели», «окна в 5 ч», «периода».
pub fn period_genitive(length_seconds: Option<u64>) -> String {
    match length_seconds {
        Some(WEEK_SECONDS) => "недели".into(),
        Some(l) if l < 86400 && l % 3600 == 0 => format!("окна в {} ч", l / 3600),
        _ => "периода".into(),
    }
}

fn round1(v: f64) -> f64 {
    (v * 10.).round() / 10.
}

/// Everything a limit bar shows beside its fill: the passed share, the
/// colour, the caption under the mark and the words for a screen reader.
pub fn mark(used_percent: f64, reset_at: Option<i64>, length_seconds: Option<u64>, now: i64) -> Value {
    let used = used_percent.clamp(0., 100.);
    let passed = passed_share(reset_at, length_seconds, now).map(|s| round1(s * 100.));
    let gap = behind(used, reset_at, length_seconds, now).map(round1);
    let caption = caption(reset_at, length_seconds, now);
    let aria = passed.zip(caption.as_ref()).map(|(p, c)| {
        format!("Прошло {p:.0} % {}. {c}", period_genitive(length_seconds))
    });
    json!({"usedPercent":round1(used),"periodSeconds":length_seconds,"passedPercent":passed,
        "behind":gap,"tone":tone(used, gap),"caption":caption,"aria":aria})
}

/// Adds `period_seconds` and `passed_percent` to one window of a plan reading.
pub fn annotate_window(window: &mut Value, now: i64) {
    if !window.is_object() {
        return;
    }
    let length = window_length(window);
    let passed = passed_share(window["reset_at"].as_i64(), length, now).map(|s| round1(s * 100.));
    window["period_seconds"] = json!(length);
    window["passed_percent"] = json!(passed);
}

/// Every window of every plan, its accounts and its router pool.
pub fn annotate_plans(plans: &mut Value, now: i64) {
    let windows = |row: &mut Value| {
        for w in row["windows"].as_array_mut().into_iter().flatten() {
            annotate_window(w, now);
        }
    };
    for plan in plans.as_array_mut().into_iter().flatten() {
        windows(plan);
        if plan["pool"].is_object() {
            windows(&mut plan["pool"]);
        }
        for account in plan["accounts"].as_array_mut().into_iter().flatten() {
            windows(account);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1_800_000_000;

    #[test]
    fn behind_is_time_passed_minus_use() {
        let day = 86400;
        // (used, reset in, length, expected)
        for (used, reset, length, expected) in [
            // The owner's example: half used on the 7th day of 7.
            (50., Some(NOW + day / 2), Some(WEEK_SECONDS), Some(42.857)),
            (50., Some(NOW + 7 * day / 2), Some(WEEK_SECONDS), Some(0.)),
            (80., Some(NOW + 6 * day), Some(WEEK_SECONDS), Some(-65.714)),
            (0., Some(NOW + 5 * 3600), Some(SESSION_SECONDS), Some(0.)),
            (10., Some(NOW + 3 * 3600 + 5 * 60), Some(SESSION_SECONDS), Some(28.333)),
            // A reset farther than the length counts as the period's start.
            (5., Some(NOW + 9 * day), Some(WEEK_SECONDS), Some(-5.)),
            (50., Some(NOW), Some(WEEK_SECONDS), None),
            (50., Some(NOW - 1), Some(WEEK_SECONDS), None),
            (50., None, Some(WEEK_SECONDS), None),
            (50., Some(NOW + day), None, None),
            (50., Some(NOW + day), Some(0), None),
            (f64::NAN, Some(NOW + day), Some(WEEK_SECONDS), None),
        ] {
            let got = behind(used, reset, length, NOW);
            match (got, expected) {
                (Some(g), Some(e)) => assert!((g - e).abs() < 0.001, "{used} {reset:?} {length:?}: {g} != {e}"),
                (g, e) => assert_eq!(g, e, "{used} {reset:?} {length:?}"),
            }
        }
    }

    #[test]
    fn length_follows_the_provider_then_the_name() {
        for (name, seconds, expected) in [
            ("primary_window", Some(18000), Some(18000)),
            ("secondary_window", Some(604800), Some(604800)),
            ("session", None, Some(SESSION_SECONDS)),
            ("interval", None, Some(SESSION_SECONDS)),
            ("weekly", None, Some(WEEK_SECONDS)),
            ("weekly", Some(0), Some(WEEK_SECONDS)),
            ("TOKENS_LIMIT", None, None),
            ("primary_window", None, None),
        ] {
            assert_eq!(length_seconds(name, seconds), expected, "{name}");
        }
    }

    #[test]
    fn captions_and_colours() {
        for (reset, length, expected) in [
            (NOW + 3600, WEEK_SECONDS, Some("Сейчас: 7-й день из 7")),
            (NOW + WEEK_SECONDS as i64, WEEK_SECONDS, Some("Сейчас: 1-й день из 7")),
            (NOW + 3 * 3600 + 5 * 60, SESSION_SECONDS, Some("Сейчас: 1 ч 55 мин из 5 ч")),
            (NOW + 5 * 3600 - 600, SESSION_SECONDS, Some("Сейчас: 10 мин из 5 ч")),
            (NOW + 3 * 3600, SESSION_SECONDS, Some("Сейчас: 2 ч из 5 ч")),
            (NOW - 5, SESSION_SECONDS, None),
        ] {
            assert_eq!(caption(Some(reset), Some(length), NOW).as_deref(), expected);
        }
        for (used, gap, expected) in [
            (50., Some(43.), "neutral"),
            (50., Some(-10.), "neutral"),
            (50., Some(-10.5), "amber"),
            (95., Some(5.), "red"),
            (30., None, "neutral"),
        ] {
            assert_eq!(tone(used, gap), expected);
        }
        let m = mark(50., Some(NOW + 43200), Some(WEEK_SECONDS), NOW);
        assert_eq!(m["passedPercent"], 92.9);
        assert_eq!(m["tone"], "neutral");
        assert_eq!(m["aria"], "Прошло 93 % недели. Сейчас: 7-й день из 7");
        let unknown = mark(50., None, Some(WEEK_SECONDS), NOW);
        assert!(unknown["passedPercent"].is_null() && unknown["caption"].is_null());
    }

    #[test]
    fn an_account_is_known_by_the_end_of_its_week() {
        let names = [("maha", NOW), ("pro100", NOW + 151), ("new", 0)];
        let week = WEEK_SECONDS as i64;
        for (reset, whose) in [
            (NOW, Some("maha")),
            (NOW - 3 * week + 60, Some("maha")),
            (NOW + week + 150, Some("pro100")),
            (NOW + 75, None),
            (0, None),
        ] {
            assert_eq!(same_week(reset, names), whose, "{reset}");
        }
    }

    #[test]
    fn plans_carry_period_and_passed_share() {
        let mut plans = json!([{"provider":"codex","windows":[
            {"window":"primary_window","limit_window_seconds":18000,"reset_at":NOW + 9000}],
            "accounts":[{"windows":[{"window":"weekly","reset_at":NOW - 1}]}],
            "pool":{"windows":[{"window":"session","reset_at":NOW + 18000}]}}]);
        annotate_plans(&mut plans, NOW);
        let plan = &plans[0];
        assert_eq!(plan["windows"][0]["period_seconds"], 18000);
        assert_eq!(plan["windows"][0]["passed_percent"], 50.);
        assert_eq!(plan["accounts"][0]["windows"][0]["period_seconds"], WEEK_SECONDS);
        assert!(plan["accounts"][0]["windows"][0]["passed_percent"].is_null());
        assert_eq!(plan["pool"]["windows"][0]["passed_percent"], 0.);
    }
}
