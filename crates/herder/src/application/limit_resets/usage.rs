//! How much of its limits an account has used, and when that is reason enough
//! to spend a reset before its last hour. Pure.
use super::plan::{HOUR, MINUTE};
use serde::{Deserialize, Serialize};

const DAY: i64 = 24 * HOUR;
/// Providers stop serving at 100; the last percent is not worth waiting for.
const FULL: f64 = 99.0;
/// An older reading says nothing about now.
const FRESH: i64 = 20 * MINUTE;

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Meter {
    pub used: f64,
    /// When the limit refills by itself.
    pub resets_at_ms: Option<i64>,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Usage {
    pub session: Option<Meter>,
    pub weekly: Option<Meter>,
}

/// Figures that were true at `at_ms`; shown to a person, never used to decide.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Known {
    pub at_ms: i64,
    pub usage: Usage,
}

/// The last look at an account's limits.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Look {
    pub at_ms: i64,
    pub usage: Option<Usage>,
    pub failure: Option<String>,
    pub failing_since_ms: Option<i64>,
    /// The last figures that were read, kept through failed looks.
    pub last: Option<Known>,
}

impl Look {
    pub fn after(previous: &Look, answer: Result<Usage, String>, now: i64) -> Look {
        match answer {
            Ok(usage) => Look {
                at_ms: now,
                last: Some(Known { at_ms: now, usage: usage.clone() }),
                usage: Some(usage),
                ..Look::default()
            },
            Err(failure) => Look {
                at_ms: now,
                usage: None,
                failure: Some(failure),
                failing_since_ms: Some(previous.failing_since_ms.unwrap_or(now)),
                last: previous.last.clone(),
            },
        }
    }
}

/// Whether the limit that this reset refills is used up. A limit that soon refills
/// by itself is waited for: spending a reset on it would waste nearly all of it.
/// A short limit is worth a full reset only on the reset's last day.
pub fn exhausted(window: &str, expires_ms: i64, look: &Look, now: i64) -> bool {
    let Some(usage) = look.usage.as_ref().filter(|_| now - look.at_ms < FRESH) else { return false };
    let hit = |meter: &Option<Meter>, soon: i64| {
        meter.as_ref().is_some_and(|meter| {
            meter.used >= FULL && meter.resets_at_ms.is_none_or(|at| at - now >= soon || at >= expires_ms)
        })
    };
    match window {
        "session" => hit(&usage.session, HOUR),
        "weekly" => hit(&usage.weekly, DAY),
        "full" => hit(&usage.weekly, DAY) || (expires_ms - now < DAY && hit(&usage.session, HOUR)),
        _ => false,
    }
}

/// When to look again. A look that costs a model turn is rare until the last day
/// of the reset.
pub fn look_now(look: &Look, costs_a_turn: bool, next_expiry_ms: Option<i64>, now: i64) -> bool {
    let Some(expires_ms) = next_expiry_ms.filter(|at| *at > now) else { return false };
    let every = if costs_a_turn && expires_ms - now > DAY { 2 * HOUR } else { 9 * MINUTE };
    now - look.at_ms >= every
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW: i64 = 1000 * HOUR;

    fn look(session: f64, weekly: f64, refills_in: i64) -> Look {
        let meter = |used| Some(Meter { used, resets_at_ms: Some(NOW + refills_in) });
        Look::after(&Look::default(), Ok(Usage { session: meter(session), weekly: meter(weekly) }), NOW)
    }

    #[test]
    fn a_reset_is_wanted_when_its_own_limit_is_used_up() {
        for (window, expires_in, session, weekly, refills_in, wanted) in [
            ("weekly", 9 * DAY, 0., 100., DAY, true),
            ("weekly", 9 * DAY, 0., 99., DAY, true),
            ("weekly", 9 * DAY, 100., 98.9, DAY, false),
            ("weekly", 9 * DAY, 0., 100., DAY - 1, false),
            ("weekly", HOUR / 3, 0., 100., HOUR / 2, true),
            ("session", 9 * DAY, 100., 0., 4 * HOUR, true),
            ("full", 9 * DAY, 100., 0., 4 * HOUR, false),
            ("full", 9 * DAY, 0., 100., 4 * HOUR, false),
            ("full", 9 * DAY, 0., 100., 4 * DAY, true),
            ("full", 5 * HOUR, 100., 0., 4 * HOUR, true),
            ("model", HOUR, 100., 100., 4 * HOUR, false),
        ] {
            let seen = look(session, weekly, refills_in);
            assert_eq!(exhausted(window, NOW + expires_in, &seen, NOW), wanted, "{window} {session} {weekly}");
            assert!(!exhausted(window, NOW + expires_in, &seen, NOW + FRESH), "an old look decides nothing");
        }
    }

    #[test]
    fn looks_need_a_reset_to_spend_and_are_rarer_when_they_cost_a_turn() {
        let look = Look { at_ms: NOW - 10 * MINUTE, ..Look::default() };
        assert!(look_now(&look, false, Some(NOW + 9 * DAY), NOW));
        assert!(!look_now(&look, true, Some(NOW + 9 * DAY), NOW));
        assert!(look_now(&look, true, Some(NOW + HOUR), NOW));
        assert!(!look_now(&look, false, None, NOW) && !look_now(&look, false, Some(NOW), NOW));
    }

    #[test]
    fn a_failed_look_remembers_since_when_it_is_blind() {
        let first = Look::after(&Look::default(), Err("auth".into()), NOW);
        let second = Look::after(&first, Err("auth".into()), NOW + HOUR);
        assert_eq!((second.at_ms, second.failing_since_ms), (NOW + HOUR, Some(NOW)));
        assert_eq!(Look::after(&second, Ok(Usage::default()), NOW).failing_since_ms, None);
    }

    #[test]
    fn a_failed_look_keeps_the_last_figures_for_the_page_but_decides_nothing_with_them() {
        let good = look(0., 100., DAY);
        let blind = Look::after(&good, Err("access_renewing".into()), NOW + HOUR);
        let known = blind.last.as_ref().expect("the last figures stay");
        assert_eq!((known.at_ms, known.usage.weekly.as_ref().map(|meter| meter.used)), (NOW, Some(100.)));
        assert_eq!(Look::after(&blind, Err("access_renewing".into()), NOW + 2 * HOUR).last, blind.last);
        assert!(!exhausted("weekly", NOW + 9 * DAY, &blind, NOW + HOUR));
        assert_eq!(Look::after(&Look::default(), Err("auth".into()), NOW).last, None);
    }
}
