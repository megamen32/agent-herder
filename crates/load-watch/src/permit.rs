//! Exceptions: "this one may, for now". Pure.

use serde::{Deserialize, Serialize};

pub const DEFAULT_TTL_MS: i64 = 24 * 3_600_000;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Permit {
    /// Part of the name of a service, session, build or project.
    pub pattern: String,
    /// `None` only when the owner asked for no end date.
    pub until_ms: Option<i64>,
    #[serde(default)]
    pub why: String,
}

impl Permit {
    pub fn active(&self, now_ms: i64) -> bool {
        self.until_ms.is_none_or(|until| now_ms < until)
    }

    fn covers(&self, who: &str, what: &str) -> bool {
        format!("{who} {what}").to_lowercase().contains(&self.pattern.to_lowercase())
    }
}

/// The permit that covers a load now; of several, the one that lasts longest.
pub fn covering<'a>(permits: &'a [Permit], who: &str, what: &str, now_ms: i64) -> Option<&'a Permit> {
    permits
        .iter()
        .filter(|p| p.active(now_ms) && p.covers(who, what))
        .max_by_key(|p| p.until_ms.unwrap_or(i64::MAX))
}

/// Replaces a permit for the same pattern and drops the expired ones.
pub fn granted(permits: &[Permit], new: Permit, now_ms: i64) -> Vec<Permit> {
    let mut kept = revoked(permits, &new.pattern);
    kept.retain(|p| p.active(now_ms));
    kept.push(new);
    kept
}

pub fn revoked(permits: &[Permit], pattern: &str) -> Vec<Permit> {
    permits.iter().filter(|p| p.pattern.to_lowercase() != pattern.to_lowercase()).cloned().collect()
}

/// "90m", "6h", "3d", "2w" in milliseconds.
pub fn parse_duration(text: &str) -> Option<i64> {
    let unit = text.chars().last()?;
    let number: i64 = text[..text.len() - unit.len_utf8()].parse().ok().filter(|n| *n > 0)?;
    let minutes = match unit {
        'm' | 'м' => 1,
        'h' | 'ч' => 60,
        'd' | 'д' => 24 * 60,
        'w' | 'н' => 7 * 24 * 60,
        _ => return None,
    };
    number.checked_mul(minutes)?.checked_mul(60_000)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn permit(pattern: &str, until_ms: Option<i64>) -> Permit {
        Permit { pattern: pattern.into(), until_ms, why: String::new() }
    }

    #[test]
    fn durations() {
        let table = [
            ("90m", Some(5_400_000)),
            ("6h", Some(21_600_000)),
            ("1d", Some(DEFAULT_TTL_MS)),
            ("3д", Some(3 * DEFAULT_TTL_MS)),
            ("0h", None),
            ("-1h", None),
            ("h", None),
            ("", None),
            ("99999999999999999d", None),
        ];
        for (text, want) in table {
            assert_eq!(parse_duration(text), want, "{text}");
        }
    }

    #[test]
    fn a_permit_stops_covering_the_moment_it_ends() {
        let list = [permit("Herder", Some(100))];
        assert!(covering(&list, "сервис agent-herder", "x", 99).is_some());
        assert!(covering(&list, "сервис agent-herder", "x", 100).is_none());
        assert!(covering(&list, "сервис falco", "x", 0).is_none());
    }

    #[test]
    fn a_new_permit_replaces_the_old_one_and_expired_ones_go() {
        let list = [permit("falco", Some(10)), permit("herder", Some(900)), permit("tg", None)];
        let after = granted(&list, permit("Herder", Some(500)), 50);
        assert_eq!(after, vec![permit("tg", None), permit("Herder", Some(500))]);
        assert_eq!(revoked(&after, "TG"), vec![permit("Herder", Some(500))]);
    }
}
