//! Decisions only; no polling or requests are started by this module.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Backoff { pub failures: u32, pub until_ms: u64 }

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Poll { Now, Pause(u64) }

pub fn rate_limited(state: Backoff, now_ms: u64, base_ms: u64, cap_ms: u64, jitter_ms: u64) -> Backoff {
    let multiplier = 1u64.checked_shl(state.failures).unwrap_or(u64::MAX);
    let delay = base_ms.saturating_mul(multiplier).saturating_add(jitter_ms).min(cap_ms);
    Backoff { failures: state.failures.saturating_add(1), until_ms: now_ms.saturating_add(delay) }
}

pub fn success(_: Backoff) -> Backoff { Backoff::default() }

pub fn poll(state: Backoff, now_ms: u64) -> Poll {
    if now_ms >= state.until_ms { Poll::Now } else { Poll::Pause(state.until_ms - now_ms) }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn autopilot_success_resets_all_states() {
        for state in [Backoff::default(), Backoff { failures: 3, until_ms: 999 }, Backoff { failures: u32::MAX, until_ms: u64::MAX }] {
            assert_eq!(success(state), Backoff::default());
        }
    }

    #[test]
    fn autopilot_backoff_increases_caps_jitters_and_resets() {
        let mut state = Backoff::default();
        for (now, jitter, expected_until) in [(0, 0, 1000), (1000, 200, 3200), (3200, 900, 7200), (7200, 0, 11200)] {
            state = rate_limited(state, now, 1000, 4000, jitter);
            assert_eq!(state.until_ms, expected_until);
            assert_eq!(poll(state, now), Poll::Pause(expected_until - now));
            assert_eq!(poll(state, expected_until), Poll::Now);
        }
        assert_eq!(success(state), Backoff::default());
        assert_eq!(poll(success(state), 0), Poll::Now);
        assert_eq!(rate_limited(success(state), 0, 1000, 4000, 0).until_ms, 1000);
    }
}
