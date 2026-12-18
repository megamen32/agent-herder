//! Pure OmniRoute quota decisions over persisted cache rows (no I/O).

use chrono::{DateTime, TimeDelta, Utc};
use serde_json::Value;

pub(super) const MAX_AGE: TimeDelta = TimeDelta::minutes(5);
pub(super) const STANDARD_WINDOWS: [&str; 2] = ["session", "weekly"];
pub(super) const SPARK_WINDOWS: [&str; 2] =
    ["gpt_5_3_codex_spark_session", "gpt_5_3_codex_spark_weekly"];

pub(super) fn codex_model_id(model: &str) -> Option<&str> {
    let id = crate::adapters::ahap_dispatch::manifest::quota_model(model)?;
    (!id.is_empty()
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b"._-".contains(&b)))
    .then_some(id)
}

pub(super) fn timestamp(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

pub(super) fn quota_decision(
    cache: &Value,
    model_id: &str,
    reserve: u8,
    now: DateTime<Utc>,
) -> Option<bool> {
    let fetched_at = timestamp(cache["fetchedAt"].as_str()?)?;
    let source = &cache["source"];
    let model_quotas = &cache["modelQuotas"];
    let quota_groups = &cache["quotaGroups"];
    if fetched_at > now
        || now - fetched_at > MAX_AGE
        || !observed(cache)
        || !cache["rateLimitReachedType"].is_null()
        || !(source.is_null() || matches!(source.as_str(), Some("manual" | "scheduled")))
        || !(model_quotas.is_null() || model_quotas.as_object().is_some_and(|data| data.is_empty()))
        || !(quota_groups.is_null() || quota_groups.as_array().is_some_and(Vec::is_empty))
    {
        return None;
    }

    // OmniRoute maps Spark to a separate quota pool. Reserve and code-review
    // windows are excluded from normal Codex routing quota by the gateway.
    let (windows, limit_flag) = if model_id.contains("spark") || model_id.contains("bengalfox") {
        (SPARK_WINDOWS, "sparkLimitReached")
    } else {
        (STANDARD_WINDOWS, "limitReached")
    };
    let reached = match cache[limit_flag] {
        Value::Null => false,
        Value::Bool(reached) => reached,
        _ => return None,
    };
    let quotas = cache["quotas"].as_object()?;
    if quotas.keys().any(|name| {
        let name = name.as_str();
        !STANDARD_WINDOWS.contains(&name)
            && !SPARK_WINDOWS.contains(&name)
            && !matches!(
                name,
                "reserve_session" | "reserve_weekly" | "code_review" | "code_review_weekly"
            )
    }) {
        return None;
    }

    let mut remaining: Option<f64> = None;
    for window in windows.iter().filter_map(|name| quotas.get(*name)) {
        let percent = remaining_percent(window, now)?;
        remaining = Some(remaining.map_or(percent, |lowest| lowest.min(percent)));
    }
    Some(!reached && remaining? > f64::from(reserve))
}

pub(super) fn observed(value: &Value) -> bool {
    value.is_object()
        && ["message", "error", "_staleSince"]
            .iter()
            .all(|key| value[*key].is_null())
        // The Codex cache binds accounts by the SQLite key and models by
        // fixed window names. Extra scope labels are outside that contract.
        && ["accountId", "connectionId", "model", "modelId", "modelIds", "scope"]
            .iter()
            .all(|key| value[*key].is_null())
        && ["estimated", "isEstimated", "stale", "_stale", "modelDependent"]
            .iter()
            .all(|key| matches!(value[*key], Value::Null | Value::Bool(false)))
}

pub(super) fn remaining_percent(window: &Value, now: DateTime<Utc>) -> Option<f64> {
    if !observed(window)
        || !matches!(window["unlimited"], Value::Null | Value::Bool(false))
        || timestamp(window["resetAt"].as_str()?)? <= now
    {
        return None;
    }
    // The Codex usage cache records consumed percentages with a total of 100.
    let used = window["used"].as_f64()?;
    if window["total"].as_f64()? != 100.0 || !(0.0..=100.0).contains(&used) {
        return None;
    }
    let remaining = 100.0 - used;
    if let Some(reported) = window.get("remaining")
        && (reported.as_f64()? - remaining).abs() > 1e-12
    {
        return None;
    }
    Some(remaining)
}
