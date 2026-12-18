//! Retry deadline policy for failed asks.

use crate::{
    digest::digest,
    model::PendingCall,
    provider_error::{AskError, quota_reset_ms},
};

pub const RETRY_CAP_MS: u64 = 300_000;

pub fn retry_at(
    call: &PendingCall,
    class: AskError,
    error: &str,
    now: u64,
    entropy: &str,
) -> Option<u64> {
    let attempt = call.args["attempt"].as_u64().unwrap_or(1);
    match class {
        AskError::Quota if call.args["has_fallback"] != true => Some(
            quota_reset_ms(error)
                .filter(|time| *time > now)
                .unwrap_or_else(|| now.saturating_add(RETRY_CAP_MS)),
        ),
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
            Some(now.saturating_add(jitter))
        }
        _ => None,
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
}
