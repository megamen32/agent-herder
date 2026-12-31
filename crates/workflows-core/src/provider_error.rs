//! Pure classification of provider/ask errors: transient, quota or permanent.

use serde_json::Value;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AskError {
    Transient,
    Quota,
    Permanent,
    /// The harness ended the turn because the provider refused the sign-in: nobody is at the
    /// work any more, and the next place of the route may take it.
    SignIn,
}

/// The words a harness puts before the failure that ended its turn.
const TURN_FAILURE: &str = "turn reported an error:";

/// The words the workflow runtime puts before a thrown error.
const THROWN: &str = "Error: ";
/// A diagnostic safe to forward: never embed raw provider credential errors.
pub const SIGN_IN_REFUSAL: &str = r#"{"kind":"auth","message":"Provider sign-in refused"}"#;

/// A typed adapter/catalog fault; a bare HTTP status or free text is not enough.
pub fn declared_sign_in_refusal(failure: &Value) -> bool {
    failure["cause"] == "auth" || failure["kind"] == "auth" || failure["code"] == "auth"
}

/// Pure: whether the adapter reports a sign-in fault, not a worker quoting one.
pub fn sign_in_refused(error: &str) -> bool {
    let payload = error.trim().strip_prefix(THROWN).unwrap_or(error.trim());
    let payload = payload.split_once(TURN_FAILURE).map_or(payload, |(_, failure)| failure);
    serde_json::from_str::<Value>(payload.trim())
        .ok()
        .is_some_and(|failure| declared_sign_in_refusal(&failure))
}

pub fn has_status(error: &str, status: &str) -> bool {
    error
        .split(|c: char| !c.is_ascii_alphanumeric())
        .any(|part| part == status)
}

pub fn session_is_gone(error: &str) -> bool {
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

/// OpenAI refused the request as cyber abuse. Asking again, also on another GPT
/// account, endangers the account (a warning came after 24 such refusals).
pub fn cyber_policy(error: &str) -> bool {
    error.to_ascii_lowercase().contains("cyber_policy")
}

pub fn classify(error: &str) -> AskError {
    if sign_in_refused(error) {
        return AskError::SignIn;
    }
    let error = error.to_ascii_lowercase();
    let contains = |markers: &[&str]| markers.iter().any(|marker| error.contains(marker));
    if cyber_policy(&error) {
        AskError::Permanent
    } else if error.starts_with("code: model_catalog_unavailable") {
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
            "limit exhausted",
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

pub fn quota_reset_ms(error: &str) -> Option<u64> {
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
            // Quotes, brackets and braces of the message around it are no part of a time.
            let parts: Vec<_> = after
                .split_whitespace()
                .map(|part| part.trim_matches(|c: char| !c.is_ascii_alphanumeric()))
                .collect();
            parts.iter().enumerate().find_map(|(index, timestamp)| {
                chrono::DateTime::parse_from_rfc3339(timestamp)
                    .ok()
                    .and_then(|at| at.timestamp_millis().try_into().ok())
                    .or_else(|| {
                        let time = parts.get(index + 1)?;
                        chrono::NaiveDateTime::parse_from_str(
                            &format!("{timestamp} {time}"),
                            "%Y-%m-%d %H:%M:%S",
                        )
                        .ok()
                        // Provider errors omit the zone; their reset clock is UTC.
                        .and_then(|at| at.and_utc().timestamp_millis().try_into().ok())
                    })
            })
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classification_preserves_quota_permanent_and_transient() {
        for (error, expected) in [("quota exhausted", AskError::Quota), ("[1310][Weekly/Monthly Limit Exhausted. Your limit will reset at 2026-10-24 02:06:22]", AskError::Quota), ("unauthorized 401", AskError::Permanent), ("network timeout", AskError::Transient)] {
            assert!(classify(error) == expected, "{error}");
        }
        for (error, expected) in [("reset_at: absent", None), (r#"{\"resetAt\":1700000000}"#, None)] {
            assert_eq!(quota_reset_ms(error), expected);
        }
        for tail in ["", ".", "]", "]\"}", r#"\"}"#] {
            let error = format!("[Weekly Limit Exhausted. Your limit will reset at 2026-10-24 02:06:22{tail}");
            assert_eq!(quota_reset_ms(&error), Some(1_792_807_582_000), "{error}");
        }
    }

    #[test]
    fn only_a_work_ended_by_a_refused_sign_in_is_a_sign_in_refusal() {
        for (error, expected) in [
            (r#"OpenCode turn reported an error: {"cause":"auth","class":null,"httpStatus":401,"message":"x"}"#, AskError::SignIn),
            (r#"turn reported an error: {"cause":"auth","httpStatus":403}"#, AskError::SignIn),
            // The ask died at once: the adapter's auth refusal, thrown to the workflow.
            (r#"Error: {"kind":"auth","message":"auth: the CLI sign-in refused: 401"}"#, AskError::SignIn),
            (r#"Error: {"cause":"auth","class":null,"httpStatus":401,"message":"x"}"#, AskError::SignIn),
            (r#"{"kind":"auth","message":"auth: the CLI sign-in refused: 401"}"#, AskError::SignIn),
            (r#"turn reported an error: {"cause":"other","class":"provider.free-limit","httpStatus":429}"#, AskError::Transient),
            (r#"turn reported an error: {"cause":"other","httpStatus":400,"message":"invalid_request"}"#, AskError::Permanent),
            (r#"turn reported an error: {"cause":"other","httpStatus":503}"#, AskError::Transient),
            (r#"turn reported an error: not json, cause auth"#, AskError::Permanent),
            ("unauthorized 401", AskError::Permanent),
            (r#"failure {"cause":"auth"}"#, AskError::Permanent),
            (r#"Error: {"kind":"quota","message":"the day is over"}"#, AskError::Permanent),
        ] {
            assert_eq!(classify(error), expected, "{error}");
        }
    }

    #[test]
    fn a_cyber_policy_refusal_is_never_asked_again() {
        let error = r#"Codex turn reported an error: {"class":"cyber_policy","httpStatus":400,"message":"This request was flagged"}"#;
        assert!(cyber_policy(error));
        assert_eq!(classify(error), AskError::Permanent);
        assert!(!cyber_policy("Codex turn reported an error: {\"class\":\"server_error\"}"));
    }

    #[test]
    fn missing_session_markers_are_case_insensitive() {
        for (message, expected) in [("THREAD NOT FOUND", true), ("Thread Is Archived", true), ("thread archived", true), ("Session Not Found", true), ("network timeout", false)] {
            assert_eq!(session_is_gone(message), expected, "{message}");
        }
    }
}
