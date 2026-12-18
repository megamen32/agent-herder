use super::*;
#[cfg(test)]
#[path = "retry_tests.rs"]
mod tests;

pub(super) const RETRY_CAP_MS: u64 = 300_000;

pub(super) fn retry_at(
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

