//! Retry deadline policy for failed asks.

use crate::{
    digest::digest,
    model::PendingCall,
    provider_error::{AskError, quota_reset_ms},
};

pub const RETRY_CAP_MS: u64 = 300_000;
pub const QUOTA_WAIT_CAP_MS: u64 = 60 * 60 * 1_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RetryDecision {
    RetryAt(u64),
    ReleaseLongQuota(u64),
    None,
}

pub fn retry_decision(
    call: &PendingCall,
    class: AskError,
    error: &str,
    now: u64,
    entropy: &str,
) -> RetryDecision {
    let attempt = call.args["attempt"].as_u64().unwrap_or(1);
    match class {
        // A hand-out records each place's deadline, then relinquishes the item.
        AskError::Quota if call.args["route_quota"] == true => quota_reset_ms(error)
            .filter(|time| *time > now)
            .map_or(RetryDecision::None, RetryDecision::ReleaseLongQuota),
        AskError::Quota if call.args["has_fallback"] != true => {
            match quota_reset_ms(error).filter(|time| *time > now) {
                Some(time) if time.saturating_sub(now) <= QUOTA_WAIT_CAP_MS => {
                    RetryDecision::RetryAt(time)
                }
                Some(time) if call.args["release_long_quota"] == true => {
                    RetryDecision::ReleaseLongQuota(time)
                }
                Some(time) => RetryDecision::RetryAt(time),
                None => RetryDecision::RetryAt(now.saturating_add(RETRY_CAP_MS)),
            }
        }
        AskError::Transient
            if call.args["retries"]
                .as_u64()
                .is_none_or(|cap| attempt <= cap) =>
        {
            let base = call.args["backoff_ms"].as_u64().unwrap_or(10_000);
            let ceiling = base
                .saturating_mul(1 << attempt.saturating_sub(1).min(30))
                .min(RETRY_CAP_MS);
            let random = u64::from_str_radix(
                &digest(format!("{entropy}:{}:{now}", call.key).as_bytes())[..16],
                16,
            )
            .unwrap_or(0);
            // Each recorded failure chooses once. The durable deadline is replayed with the journal.
            let jitter = random % (ceiling + 1);
            RetryDecision::RetryAt(now.saturating_add(jitter))
        }
        _ => RetryDecision::None,
    }
}

pub fn retry_at(
    call: &PendingCall,
    class: AskError,
    error: &str,
    now: u64,
    entropy: &str,
) -> Option<u64> {
    match retry_decision(call, class, error, now, entropy) {
        RetryDecision::RetryAt(time) => Some(time),
        RetryDecision::ReleaseLongQuota(_) | RetryDecision::None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn retries_use_fixed_time_entropy_and_quota_reset() {
        let call = PendingCall { key:"key".into(), kind:"agent.ask".into(), args:json!({"attempt":1,"backoff_ms":100}), issued_rev:0 };
        for (class, error, expected) in [(AskError::Permanent, "failure", None), (AskError::Quota, "quota", Some(301_000))] {
            assert_eq!(retry_at(&call, class, error, 1_000, "fixed"), expected);
        }
        let first = retry_at(&call, AskError::Transient, "timeout", 1_000, "fixed").unwrap();
        assert!((1_000..=1_100).contains(&first));
        assert_eq!(retry_at(&call, AskError::Transient, "timeout", 1_000, "fixed"), Some(first));
    }

    #[test]
    fn quota_retry_waits_at_most_an_hour() {
        let call = PendingCall {
            key: "key".into(),
            kind: "agent.ask".into(),
            args: json!({"attempt":1,"backoff_ms":100,"release_long_quota":true}),
            issued_rev: 0,
        };
        for (reset, expected) in [
            (3_600_000u64, Some(3_600_000)),
            (3_600_001, None),
            (86_400_000, None),
        ] {
            let error = format!(r#"{{"reset_at_ms":{reset}}}"#);
            assert_eq!(
                retry_at(&call, AskError::Quota, &error, 0, "fixed"),
                expected,
                "reset={reset}"
            );
        }
        let other_workflow = PendingCall { args: json!({"attempt":1,"backoff_ms":100}), ..call };
        assert_eq!(
            retry_at(
                &other_workflow,
                AskError::Quota,
                r#"{"reset_at_ms":86400000}"#,
                0,
                "fixed"
            ),
            Some(86_400_000)
        );
    }

    #[test]
    fn quota_retry_decision_releases_a_long_hand_out_wait() {
        let call = PendingCall {
            key: "key".into(),
            kind: "agent.ask".into(),
            args: json!({"attempt":1,"release_long_quota":true}),
            issued_rev: 0,
        };
        for (reset, expected) in [
            (1_800_000, RetryDecision::RetryAt(1_800_000)),
            (3_600_000, RetryDecision::RetryAt(3_600_000)),
            (3_600_001, RetryDecision::ReleaseLongQuota(3_600_001)),
            (86_400_000, RetryDecision::ReleaseLongQuota(86_400_000)),
        ] {
            let error = format!(r#"{{"reset_at_ms":{reset}}}"#);
            assert_eq!(retry_decision(&call, AskError::Quota, &error, 0, "fixed"), expected);
        }
    }
}

#[cfg(test)]
#[test]
fn hand_out_reports_quota_without_waiting_even_with_a_fallback() {
    for (has_fallback, reset, expected) in [
        (true, 4_102_444_800_000u64, RetryDecision::ReleaseLongQuota(4_102_444_800_000)),
        (false, 4_102_444_800_000, RetryDecision::ReleaseLongQuota(4_102_444_800_000)),
        (false, 1_798_000_000_000, RetryDecision::None),
    ] {
        let call = PendingCall {
            key: "ask".into(), kind: "agent.ask".into(), issued_rev: 0,
            args: serde_json::json!({"route_quota":true, "has_fallback":has_fallback}),
        };
        let error = format!(r#"usage limit reached {{"reset_at_ms":{reset}}}"#);
        assert_eq!(retry_decision(&call, AskError::Quota, &error, 1_799_000_000_000, "run"), expected);
    }
}
