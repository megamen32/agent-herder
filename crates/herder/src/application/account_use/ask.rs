//! Pure: which account and which period is asked for.
use super::{Name, Request};
use std::collections::BTreeSet;

const WEEK_S: i64 = 604_800;
const HOUR_MS: i64 = 3_600_000;

fn plain(text: &str) -> String {
    text.chars().filter(|c| c.is_alphanumeric()).flat_map(char::to_lowercase).collect()
}

/// The name of a `codex@<reset>` week: weeks of one account end at the same
/// moment of the week, seconds apart between answers.
fn week_name(reset: i64, names: &[Name]) -> Option<&str> {
    names
        .iter()
        .filter(|n| n.reset_at > 0)
        .map(|n| {
            let apart = (reset - n.reset_at).rem_euclid(WEEK_S);
            (apart.min(WEEK_S - apart), n)
        })
        .filter(|(apart, _)| *apart <= 60)
        .min_by_key(|(apart, _)| *apart)
        .map(|(_, n)| n.name.as_str())
}

/// The owner's name of a recorded account, or the record itself.
pub fn name_of(account: &str, names: &[Name]) -> String {
    let week = account.strip_prefix("codex@").and_then(|r| r.parse().ok()).and_then(|r| week_name(r, names));
    let routed = || {
        let label = account.strip_prefix("opencode:")?.rsplit_once(':')?.1;
        names.iter().find(|n| !n.label.is_empty() && n.label == label).map(|n| n.name.as_str())
    };
    week.or_else(routed).unwrap_or(account).to_owned()
}

/// Every account the records know.
pub fn known(requests: &[Request], names: &[Name]) -> BTreeSet<String> {
    requests.iter().map(|r| name_of(&r.account, names)).chain(names.iter().map(|n| n.name.clone())).collect()
}

/// The one known account the text means: the same name, else the only one
/// that contains it.
pub fn pick(text: &str, known: &BTreeSet<String>) -> Option<String> {
    let wanted = plain(text);
    if wanted.is_empty() {
        return None;
    }
    if let Some(same) = known.iter().find(|k| plain(k) == wanted) {
        return Some(same.clone());
    }
    let mut near = known.iter().filter(|k| plain(k).contains(&wanted));
    near.next().filter(|_| near.next().is_none()).cloned()
}

/// When the period begins. `week_ms` is the start of the account's current
/// week, `offset_s` the local time zone. `None`: the text says no period.
pub fn since(text: Option<&str>, now_ms: i64, week_ms: i64, offset_s: i64) -> Option<i64> {
    let text = text.map(str::trim).filter(|t| !t.is_empty()).unwrap_or("reset");
    let day = 24 * HOUR_MS;
    match text {
        "reset" | "week" => return Some(week_ms),
        "today" => {
            let local = now_ms + offset_s * 1000;
            return Some(local - local.rem_euclid(day) - offset_s * 1000);
        }
        _ => {}
    }
    for (unit, length) in [('h', HOUR_MS), ('d', day)] {
        if let Some(count) = text.strip_suffix(unit).and_then(|n| n.parse::<u32>().ok()) {
            return Some(now_ms - i64::from(count) * length);
        }
    }
    chrono::DateTime::parse_from_rfc3339(text).ok().map(|t| t.timestamp_millis())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names() -> Vec<Name> {
        [("maha", "main", 1_799_105_050), ("pro100", "p4", 1_799_105_201)]
            .map(|(name, label, reset_at)| Name { name: name.into(), label: label.into(), reset_at })
            .to_vec()
    }

    #[test]
    fn records_get_the_owners_name() {
        for (account, expected) in [
            ("codex@1799105050", "maha"),
            ("codex@1799105052", "maha"),
            ("codex@1799105201", "pro100"),
            // The week before and the week after.
            ("codex@1798500250", "maha"),
            ("codex@1799710001", "pro100"),
            ("codex@1799105125", "codex@1799105125"),
            ("codex@unknown", "codex@unknown"),
            ("opencode:opencodex:p4", "pro100"),
            ("opencode:opencodex:main", "maha"),
            ("opencode:zai", "opencode:zai"),
            ("claude:.claude-rc2", "claude:.claude-rc2"),
        ] {
            assert_eq!(name_of(account, &names()), expected, "{account}");
        }
    }

    #[test]
    fn a_text_means_one_known_account() {
        let known: BTreeSet<String> = ["maha", "pro100", "claude:.claude-rc2", "claude:.claude"].map(String::from).into();
        for (text, expected) in [
            ("maha", Some("maha")),
            (" Maha ", Some("maha")),
            ("Pro 100", Some("pro100")),
            ("rc2", Some("claude:.claude-rc2")),
            ("claude:.claude", Some("claude:.claude")),
            ("claude", None),
            ("nobody", None),
            ("", None),
        ] {
            assert_eq!(pick(text, &known).as_deref(), expected, "{text}");
        }
    }

    #[test]
    fn periods() {
        let now = 1_798_530_000_000; // 2026-12-29 10:40 in Moscow
        let week = 1_798_500_250_000;
        for (text, expected) in [
            (None, Some(week)),
            (Some("reset"), Some(week)),
            (Some("today"), Some(1_798_491_600_000)),
            (Some("36h"), Some(now - 36 * HOUR_MS)),
            (Some("3d"), Some(now - 72 * HOUR_MS)),
            (Some("2026-12-29T00:00:00+03:00"), Some(1_798_491_600_000)),
            (Some("lately"), None),
        ] {
            assert_eq!(since(text, now, week, 10_800), expected, "{text:?}");
        }
    }
}
