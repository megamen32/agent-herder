//! A limit of the owner's own, below the provider's: from it on herder treats
//! Claude as used up, exactly as after a refusal. Pure, except `read`.
//! Section `ownLimits` of the runtime settings document, docs/limit-handoff.md.

use crate::{adapters::limit_resets::usage, workflows::autopilot::settings};
use serde_json::Value;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct OwnLimit {
    session: f64,
    weekly: f64,
    until: i64,
}

/// One window of the account: its provider name, used percent and reset.
pub(super) type Window = (&'static str, f64, i64);

/// It needs an end in time, so a forgotten one never locks Claude for good.
fn parse(section: &Value, now: i64) -> Option<OwnLimit> {
    let row = &section["claude"];
    let until = chrono::DateTime::parse_from_rfc3339(row["until"].as_str()?).ok()?.timestamp_millis();
    let percent = |name: &str| row[name].as_f64().filter(|p| *p > 0.0).unwrap_or(100.0);
    (until > now).then(|| OwnLimit { session: percent("session"), weekly: percent("weekly"), until })
}

/// The window that holds work back longest, when one is used up to the own limit.
/// Its reset is the moment Claude is free again: the setting's end, if that is sooner.
pub(super) fn reached(limit: OwnLimit, windows: &[Window], now: i64) -> Option<Window> {
    let full = |w: &&Window| w.2 > now && w.1 >= if w.0 == "seven_day" { limit.weekly } else { limit.session };
    windows.iter().filter(full).max_by_key(|w| w.2)
        .map(|w| (w.0, w.1, w.2.min(limit.until)))
}

/// The windows named in a `rate_limit_event`.
pub(super) fn of_event(event: &Value) -> Vec<Window> {
    let Ok(usage) = usage::claude(&event.to_string()) else { return vec![] };
    [("five_hour", usage.session), ("seven_day", usage.weekly)].into_iter()
        .filter_map(|(name, meter)| meter.and_then(|m| Some((name, m.used, m.resets_at_ms?))))
        .collect()
}

/// The windows of a stored plan reading (`worker::cached_plan`).
pub(super) fn of_plan(plan: &Value) -> Vec<Window> {
    plan["windows"].as_array().into_iter().flatten().filter_map(|w| {
        let name = if w["window"] == "weekly" { "seven_day" } else { "five_hour" };
        Some((name, w["used_percent"].as_f64()?, w["reset_at"].as_i64()?.checked_mul(1000)?))
    }).collect()
}

/// Edge: the setting now. Unreadable settings hold nothing back.
pub(super) fn read(now: i64) -> Option<OwnLimit> {
    let path = settings::document_path()?;
    match settings::read_section(&path, "ownLimits") {
        Ok(section) => parse(&section, now),
        Err(error) => {
            eprintln!("own limits unreadable, none applied: {error}");
            None
        }
    }
}

#[cfg(test)]
pub(super) fn of(session: f64, weekly: f64) -> OwnLimit {
    OwnLimit { session, weekly, until: i64::MAX }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_setting_counts_only_with_an_end_ahead() {
        let row = |until: Value| json!({"claude":{"session":90,"until":until}});
        assert_eq!(parse(&row(json!("1970-01-01T00:00:02Z")), 1999), Some(OwnLimit { until: 2000, ..of(90.0, 100.0) }));
        assert_eq!(parse(&row(json!("1970-01-01T03:00:02+03:00")), 1999), Some(OwnLimit { until: 2000, ..of(90.0, 100.0) }));
        for (section, now) in [(row(json!("1970-01-01T00:00:02Z")), 2000), (row(Value::Null), 0), (row(json!("soon")), 0), (Value::Null, 0)] {
            assert_eq!(parse(&section, now), None, "{section}");
        }
    }

    #[test]
    fn the_longest_full_window_holds() {
        let (session, week) = (("five_hour", 92.0, 10), ("seven_day", 71.0, 50));
        for (limit, now, expected) in [
            (of(90.0, 100.0), 1, Some(session)), (of(92.0, 100.0), 1, Some(session)), (of(93.0, 100.0), 1, None),
            (of(90.0, 70.0), 1, Some(week)), (of(100.0, 70.0), 1, Some(week)), (of(90.0, 100.0), 10, None),
        ] {
            assert_eq!(reached(limit, &[session, week], now), expected);
        }
        let ends = OwnLimit { until: 7, ..of(90.0, 70.0) };
        assert_eq!(reached(ends, &[session, week], 1), Some(("seven_day", 71.0, 7)));
    }

    #[test]
    fn both_readings_give_the_same_windows() {
        let event = json!({"type":"rate_limit_event","rate_limit_info":{"status":"allowed","unifiedWindows":{
            "five_hour":{"utilization":0.5,"resetsAt":7},"seven_day":{"utilization":0.25,"resetsAt":9}}}});
        let plan = json!({"windows":[{"window":"session","used_percent":50,"reset_at":7},{"window":"weekly","used_percent":25,"reset_at":9}]});
        assert_eq!(of_event(&event), vec![("five_hour", 50.0, 7000), ("seven_day", 25.0, 9000)]);
        assert_eq!(of_event(&event), of_plan(&plan));
        assert!(of_event(&Value::Null).is_empty() && of_plan(&Value::Null).is_empty());
    }
}
