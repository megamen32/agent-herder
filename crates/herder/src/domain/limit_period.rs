//! How much of a limit's period has passed: the thin mark on a limit bar.
//!
//! Pure: the clock is the argument `now` (unix seconds). No forecast from the
//! current speed: only the share of time passed beside the share used. The
//! period ends at the next reset, the provider's or a held free reset herder
//! spends before it.
use chrono::Datelike;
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

/// The stretch the mark runs along: from the last reset to the next one.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Period {
    pub start: i64,
    /// The next reset: the provider's, or a held one spent before it.
    pub end: i64,
    /// The window's length when nothing cuts it.
    pub length: u64,
    /// A held free reset ends the period before the provider's reset.
    pub cut: bool,
}

/// `spend_at`: when a held free reset will be spent. It ends the period when
/// that is before `reset_at`; a spend that is due already waits at the end of
/// the bar until it happens. None: the period ended, or its length is unknown.
pub fn period(reset_at: Option<i64>, length_seconds: Option<u64>, spend_at: Option<i64>, now: i64) -> Option<Period> {
    let reset = reset_at.filter(|reset| *reset > now)?;
    let length = length_seconds.filter(|l| *l > 0)?;
    let spend = spend_at.map(|at| at.clamp(now, reset)).filter(|at| *at < reset);
    Some(Period { start: (reset - length as i64).min(now), end: spend.unwrap_or(reset), length, cut: spend.is_some() })
}

/// Share of the period passed, 0..=1.
pub fn passed_share(period: Period, now: i64) -> f64 {
    let total = period.end - period.start;
    if total <= 0 { 1. } else { ((now - period.start) as f64 / total as f64).clamp(0., 1.) }
}

/// Share of time passed minus share used, in points of 100. Positive: use is
/// behind the time (room to spare); negative: use is ahead of the time.
pub fn behind(used_percent: f64, period: Option<Period>, now: i64) -> Option<f64> {
    if !used_percent.is_finite() {
        return None;
    }
    period.map(|p| passed_share(p, now) * 100. - used_percent)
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

const MONTHS: [&str; 12] =
    ["января", "февраля", "марта", "апреля", "мая", "июня", "июля", "августа", "сентября", "октября", "ноября", "декабря"];
/// Moscow time, as the owner reads it.
const MSK: i64 = 3 * 3600;

/// «2 дн 3 ч»; under a day hours and minutes.
fn days_hours(seconds: i64) -> String {
    match (seconds / 86400, seconds % 86400 / 3600) {
        (0, _) => hours_minutes(seconds.max(0) as u64),
        (days, 0) => format!("{days} дн"),
        (days, hours) => format!("{days} дн {hours} ч"),
    }
}

/// «Сейчас: 7-й день из 7» for periods of whole days, else
/// «Сейчас: 1 ч 55 мин из 5 ч». A period a held reset cuts names the day that
/// reset comes: «Сейчас: 2 дн 3 ч из 6 дн 14 ч · сброс 6 января, сгорает».
pub fn caption(period: Option<Period>, now: i64) -> Option<String> {
    let period = period?;
    // Whole seconds, not a float share: 1 h 55 min must not read 1 h 54 min.
    let total = period.end - period.start;
    let passed = (now - period.start).clamp(0, total.max(0));
    if period.cut {
        let reset = chrono::DateTime::from_timestamp(period.end + MSK, 0)?;
        return Some(format!(
            "Сейчас: {} из {} · сброс {} {}, сгорает",
            days_hours(passed),
            days_hours(total),
            reset.day(),
            MONTHS[reset.month0() as usize]
        ));
    }
    Some(if period.length >= 2 * 86400 && period.length % 86400 == 0 {
        let days = (period.length / 86400) as i64;
        format!("Сейчас: {}-й день из {days}", (passed / 86400 + 1).min(days))
    } else {
        format!("Сейчас: {} из {}", hours_minutes(passed as u64), hours_minutes(period.length))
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
pub fn mark(used_percent: f64, period: Option<Period>, now: i64) -> Value {
    let used = used_percent.clamp(0., 100.);
    let passed = period.map(|p| round1(passed_share(p, now) * 100.));
    let gap = behind(used, period, now).map(round1);
    let caption = caption(period, now);
    let length = period.map(|p| p.length);
    let aria = passed.zip(caption.as_ref()).map(|(p, c)| {
        format!("Прошло {p:.0} % {}. {c}", period_genitive(length))
    });
    json!({"usedPercent":round1(used),"periodSeconds":length,"passedPercent":passed,"behind":gap,
        "tone":tone(used, gap),"caption":caption,"aria":aria,"endAt":period.map(|p| p.end)})
}

/// Adds `period_seconds` and `passed_percent` to one window of a plan reading.
pub fn annotate_window(window: &mut Value, now: i64) {
    if !window.is_object() {
        return;
    }
    let length = window_length(window);
    let passed = period(window["reset_at"].as_i64(), length, window["spend_at"].as_i64(), now)
        .map(|p| round1(passed_share(p, now) * 100.));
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
            let got = behind(used, period(reset, length, None, NOW), NOW);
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
            assert_eq!(caption(period(Some(reset), Some(length), None, NOW), NOW).as_deref(), expected);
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
        let m = mark(50., period(Some(NOW + 43200), Some(WEEK_SECONDS), None, NOW), NOW);
        assert_eq!(m["passedPercent"], 92.9);
        assert_eq!(m["tone"], "neutral");
        assert_eq!(m["aria"], "Прошло 93 % недели. Сейчас: 7-й день из 7");
        let unknown = mark(50., period(None, Some(WEEK_SECONDS), None, NOW), NOW);
        assert!(unknown["passedPercent"].is_null() && unknown["caption"].is_null());
    }

    #[test]
    fn a_held_reset_ends_the_period_when_it_is_spent() {
        let day = 86400;
        let held = period(Some(NOW + 6 * day), Some(WEEK_SECONDS), Some(NOW + 2 * day), NOW).unwrap();
        assert_eq!((held.start, held.end, held.cut), (NOW - day, NOW + 2 * day, true));
        for (now, expected) in [(NOW, 33.3), (NOW + 2 * day - 1, 100.), (NOW + 2 * day, 100.)] {
            assert!((round1(passed_share(held, now) * 100.) - expected).abs() < 0.05, "{now}");
        }
        assert_eq!(caption(Some(held), NOW).as_deref(), Some("Сейчас: 1 дн из 3 дн · сброс 17 января, сгорает"));
        // A spend after the provider's reset changes nothing; one that is due already waits at the end.
        let late = period(Some(NOW + 6 * day), Some(WEEK_SECONDS), Some(NOW + 9 * day), NOW).unwrap();
        assert_eq!((late.end, late.cut), (NOW + 6 * day, false));
        let due = period(Some(NOW + 6 * day), Some(WEEK_SECONDS), Some(NOW - 600), NOW).unwrap();
        assert_eq!((due.end, passed_share(due, NOW)), (NOW, 1.));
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
