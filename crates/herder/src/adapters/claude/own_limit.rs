//! A limit of the owner's own, below the provider's: from it on herder treats
//! Claude as used up, exactly as after a refusal. Pure, except `read`.
//! Section `ownLimits` of the runtime settings document, docs/limit-handoff.md.

use crate::{adapters::limit_resets::usage, workflows::autopilot::settings};
use serde_json::Value;
use std::{collections::HashSet, sync::{Mutex, OnceLock}};

#[derive(Debug, Clone, Copy, PartialEq)]
pub(super) struct OwnLimit {
    session: f64,
    weekly: f64,
    until: i64,
}

/// One window of the account: its provider name, used percent and reset.
pub(super) type Window = (&'static str, f64, i64);

/// It needs an end in time, so a forgotten one never locks Claude for good.
fn parse(section: &Value, now: i64) -> (Option<OwnLimit>, Vec<(String, String)>) {
    let Some(row) = section.get("claude") else { return (None, Vec::new()); };
    if row.is_null() { return (None, Vec::new()); }
    if !row.is_object() { return (None, vec![("claude".into(), row.to_string())]); }
    let Some(value) = row.get("until") else { return (None, vec![("until".into(), "missing".into())]); };
    let Some(until) = value.as_str().and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok()).map(|date| date.timestamp_millis()) else {
        return (None, vec![("until".into(), value.to_string())]);
    };
    if until <= now { return (None, Vec::new()); }
    let mut invalid = Vec::new();
    let percent = |name: &str, invalid: &mut Vec<(String, String)>| {
        let Some(value) = row.get(name) else { return 100.0 };
        match value.as_f64().filter(|p| (1.0..=100.0).contains(p)) {
            Some(percent) => percent,
            None => { invalid.push((name.to_owned(), value.to_string())); 100.0 }
        }
    };
    let limit = OwnLimit { session: percent("session", &mut invalid), weekly: percent("weekly", &mut invalid), until };
    (Some(limit), invalid)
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
        Ok(section) => {
            let (limit, invalid) = parse(&section, now);
            static SAID: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
            let mut said = SAID.get_or_init(|| Mutex::new(HashSet::new())).lock().unwrap_or_else(|e| e.into_inner());
            for (field, value) in invalid {
                let line = format!("ownLimits.claude.{field}={value}");
                if said.insert(line.clone()) { crate::qlog!("{line}: invalid; expected ownLimits.claude to be an object with percent fields and an RFC3339 until date"); }
            }
            limit
        }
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
        assert_eq!(parse(&row(json!("1970-01-01T00:00:02Z")), 1999).0, Some(OwnLimit { until: 2000, ..of(90.0, 100.0) }));
        assert_eq!(parse(&row(json!("1970-01-01T03:00:02+03:00")), 1999).0, Some(OwnLimit { until: 2000, ..of(90.0, 100.0) }));
        for (section, now) in [(row(json!("1970-01-01T00:00:02Z")), 2000), (row(Value::Null), 0), (row(json!("soon")), 0), (Value::Null, 0)] {
            assert_eq!(parse(&section, now).0, None, "{section}");
        }
    }

    #[test]
    fn invalid_values_keep_the_other_window_and_expiry_is_silent() {
        let row = |session: Value, weekly: Value, until: Value| json!({"claude":{"session":session,"weekly":weekly,"until":until}});
        for (section, now, expected, issues) in [
            (row(json!(0), json!(80), json!("1970-01-01T00:00:02Z")), 1999, Some(OwnLimit { until: 2000, ..of(100.0, 80.0) }), vec![("session".into(), "0".into())]),
            (row(json!("90"), json!(80), json!("1970-01-01T00:00:02Z")), 1999, Some(OwnLimit { until: 2000, ..of(100.0, 80.0) }), vec![("session".into(), "\"90\"".into())]),
            (row(json!(90), json!(101), json!("1970-01-01T00:00:02Z")), 1999, Some(OwnLimit { until: 2000, ..of(90.0, 100.0) }), vec![("weekly".into(), "101".into())]),
            (row(json!(0), json!(80), json!("1970-01-01T00:00:01Z")), 1999, None, vec![]),
            (row(json!(90), json!(80), Value::Null), 1999, None, vec![("until".into(), "null".into())]),
            (json!({"claude":90}), 1999, None, vec![("claude".into(), "90".into())]),
            (json!({}), 1999, None, vec![]),
            (json!({"claude":null}), 1999, None, vec![]),
            (json!({"claude":{"session":90}}), 1999, None, vec![("until".into(), "missing".into())]),
        ] {
            let (limit, invalid) = parse(&section, now);
            assert_eq!(limit, expected, "{section}");
            assert_eq!(invalid, issues, "{section}");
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
