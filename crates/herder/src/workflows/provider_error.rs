use super::*;
#[cfg(test)]
#[path = "provider_error_tests.rs"]
mod tests;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AskError {
    Transient,
    Quota,
    Permanent,
}

pub(super) fn has_status(error: &str, status: &str) -> bool {
    error
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part == status)
}

pub(super) fn session_is_gone(error: &str) -> bool {
    let error = error.to_ascii_lowercase();
    [
        "thread not found",
        "thread is archived",
        "thread archived",
        "session not found",
    ]
    .iter()
    .any(|marker| error.contains(marker))
}

pub(super) fn classify(error: &str) -> AskError {
    let error = error.to_ascii_lowercase();
    let contains = |markers: &[&str]| markers.iter().any(|marker| error.contains(marker));
    if error.starts_with("code: model_catalog_unavailable") {
        AskError::Transient
    } else if error.starts_with("code: unsupported_model") {
        AskError::Permanent
    } else if error.trim() == "quota"
        || contains(&[
            "quota exhausted",
            "quota_exhausted",
            "insufficient_quota",
            "usage limit",
            "usage_limit",
            "usagelimit",
            "plan window",
        ])
    {
        AskError::Quota
    } else if contains(&[
        "invalid_request",
        "invalid request",
        "empty prompt",
        "unauthorized",
        "forbidden",
        "auth refused",
        "authentication",
        "model not found",
        "model_not_found",
        "schema_mismatch",
        "schema of the request",
        "request schema",
        "wall clock",
    ]) || has_status(&error, "401")
        || has_status(&error, "403")
    {
        AskError::Permanent
    } else if session_is_gone(&error)
        || contains(&[
            "rate limit",
            "rate_limit",
            "overload",
            "at capacity",
            "network",
            "connection reset",
            "connection refused",
            "connection closed",
            "broken pipe",
            "unexpected eof",
            "timed out",
            "timeout",
            "model_capacity",
            "provider_unreachable",
            "codex turn reported an error",
            "thread not found",
            "thread is archived",
            "child session reported failed",
            "child session reported error",
            "child session reported systemerror",
        ])
        || has_status(&error, "429")
        || error
            .split(|c: char| !c.is_ascii_alphanumeric())
            .filter_map(|part| part.parse::<u16>().ok())
            .any(|code| (500..600).contains(&code))
    {
        AskError::Transient
    } else {
        AskError::Permanent
    }
}

pub(super) fn quota_reset_ms(error: &str) -> Option<u64> {
    fn reset(value: &Value) -> Option<u64> {
        match value {
            Value::Object(fields) => {
                for key in [
                    "reset_at",
                    "resetAt",
                    "resets_at",
                    "resetsAt",
                    "reset_at_ms",
                    "resetAtMs",
                ] {
                    if let Some(value) = fields.get(key) {
                        let time = value.as_u64().or_else(|| value.as_str()?.parse().ok());
                        if let Some(time) = time {
                            return Some(
                                if !key.ends_with("Ms")
                                    && !key.ends_with("_ms")
                                    && time < 100_000_000_000
                                {
                                    time.saturating_mul(1000)
                                } else {
                                    time
                                },
                            );
                        }
                        if let Some(time) = value
                            .as_str()
                            .and_then(|text| chrono::DateTime::parse_from_rfc3339(text).ok())
                        {
                            return time.timestamp_millis().try_into().ok();
                        }
                    }
                }
                fields.values().find_map(reset)
            }
            Value::Array(values) => values.iter().find_map(reset),
            _ => None,
        }
    }
    error
        .find('{')
        .and_then(|start| serde_json::from_str(&error[start..]).ok())
        .as_ref()
        .and_then(reset)
        .or_else(|| {
            let (_, after) = error.split_once("reset")?;
            after.split_whitespace().find_map(|part| {
                let timestamp =
                    part.trim_matches(|c: char| matches!(c, ',' | ';' | ')' | '"' | '\''));
                chrono::DateTime::parse_from_rfc3339(timestamp)
                    .ok()?
                    .timestamp_millis()
                    .try_into()
                    .ok()
            })
        })
}

