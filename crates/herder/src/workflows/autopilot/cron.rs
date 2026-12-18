//! Cron discovery tick. Gate and backoff decisions are pure; the edge only calls the
//! read-only discovery path, which observes already-open chatgpt.com/c/{id} tabs.
//! It never creates a tab, navigates, or sends its own requests.
use super::{backoff::{self, Backoff}, discovery, executor};
use crate::adapters::cdp::CdpTargetIdentity;
use crate::adapters::chatgpt::passive::{ConversationSnapshot, PassiveError};
use crate::application::browser_chat_parent::BrowserMcp;
use std::sync::Arc;

pub const RATE_BASE_MS: u64 = 60_000;
pub const RATE_CAP_MS: u64 = 900_000;
pub const FLAG_ENV: &str = "AGENT_HERDER_AUTOPILOT_DISCOVERY";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Gate {
    Off,
    Wait { until_ms: u64 },
    Run,
}

/// Off unless the flag is on; otherwise run only when the stored backoff has passed.
pub fn gate(enabled: bool, state: Backoff, now_ms: u64) -> Gate {
    match (enabled, executor::gate(state, now_ms)) {
        (false, _) => Gate::Off,
        (true, None) => Gate::Run,
        (true, Some(remaining)) => Gate::Wait { until_ms: now_ms.saturating_add(remaining) },
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reading {
    Read,
    Absent,
    RateLimited,
    Failed,
}

pub fn reading(result: &Result<Option<ConversationSnapshot>, PassiveError>) -> Reading {
    match result {
        Ok(Some(_)) => Reading::Read,
        Ok(None) => Reading::Absent,
        Err(PassiveError::RateLimited) => Reading::RateLimited,
        Err(_) => Reading::Failed,
    }
}

/// Any 429 escalates the exponential delay; a sweep with a successful read resets it;
/// a sweep made only of other failures keeps the previous state.
pub fn next_backoff(state: Backoff, now_ms: u64, readings: &[Reading], jitter_ms: u64) -> Backoff {
    if readings.contains(&Reading::RateLimited) {
        backoff::rate_limited(state, now_ms, RATE_BASE_MS, RATE_CAP_MS, jitter_ms)
    } else if readings.iter().any(|r| matches!(r, Reading::Read | Reading::Absent)) {
        backoff::success(state)
    } else {
        state
    }
}

#[derive(Debug)]
pub struct Found {
    pub profile: String,
    /// None when the account-level listing itself failed.
    pub chat: Option<String>,
    pub result: Result<Option<ConversationSnapshot>, PassiveError>,
}

#[derive(Debug)]
pub struct Sweep {
    pub backoff: Backoff,
    pub found: Vec<Found>,
}

/// Edge: one sweep over the configured (profile, account) pairs, only when due.
pub async fn run_if_due(
    enabled: bool,
    state: Backoff,
    now_ms: u64,
    jitter_ms: u64,
    mcp: Arc<dyn BrowserMcp + Send + Sync>,
    identity: CdpTargetIdentity,
    accounts: &[(String, String)],
) -> Option<Sweep> {
    if gate(enabled, state, now_ms) != Gate::Run {
        return None;
    }
    let mut found = Vec::new();
    for (profile, account) in accounts {
        match discovery::discover(mcp.clone(), identity.clone(), profile, account).await {
            Ok(chats) => found.extend(chats.into_iter().map(|(chat, result)| Found {
                profile: profile.clone(),
                chat: Some(chat),
                result,
            })),
            Err(error) => found.push(Found { profile: profile.clone(), chat: None, result: Err(error) }),
        }
    }
    let readings: Vec<Reading> = found.iter().map(|item| reading(&item.result)).collect();
    Some(Sweep { backoff: next_backoff(state, now_ms, &readings, jitter_ms), found })
}

/// Edge: the flag is read once at the process edge; absent or other values keep it off.
pub fn flag_from_env() -> bool {
    executor::discovery_enabled(std::env::var(FLAG_ENV).ok().as_deref())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> ConversationSnapshot {
        ConversationSnapshot { messages: Vec::new(), omitted: None, contiguous_tail_start: None }
    }

    #[test]
    fn autopilot_cron_gate_table() {
        let due = Backoff { failures: 1, until_ms: 1000 };
        let cases = [
            (false, Backoff::default(), 0, Gate::Off),
            (false, due, 5000, Gate::Off),
            (true, Backoff::default(), 0, Gate::Run),
            (true, due, 999, Gate::Wait { until_ms: 1000 }),
            (true, due, 1000, Gate::Run),
        ];
        for (enabled, state, now, expected) in cases {
            assert_eq!(gate(enabled, state, now), expected, "enabled={enabled} now={now}");
        }
    }

    #[test]
    fn autopilot_cron_reading_table() {
        let cases: [(Result<Option<ConversationSnapshot>, PassiveError>, Reading); 6] = [
            (Ok(Some(snapshot())), Reading::Read),
            (Ok(None), Reading::Absent),
            (Err(PassiveError::RateLimited), Reading::RateLimited),
            (Err(PassiveError::Transport), Reading::Failed),
            (Err(PassiveError::Duplicate), Reading::Failed),
            (Err(PassiveError::AccountChanged), Reading::Failed),
        ];
        for (result, expected) in cases {
            assert_eq!(reading(&result), expected, "{result:?}");
        }
    }

    #[test]
    fn autopilot_cron_backoff_table() {
        let idle = Backoff::default();
        let escalated = backoff::rate_limited(idle, 0, RATE_BASE_MS, RATE_CAP_MS, 0);
        let cases: [(Backoff, &[Reading], Backoff); 6] = [
            (idle, &[Reading::RateLimited], Backoff { failures: 1, until_ms: RATE_BASE_MS }),
            (escalated, &[Reading::Read, Reading::RateLimited], Backoff { failures: 2, until_ms: 2 * RATE_BASE_MS + 0 }),
            (escalated, &[Reading::Read], Backoff::default()),
            (escalated, &[Reading::Absent, Reading::Failed], Backoff::default()),
            (escalated, &[Reading::Failed, Reading::Failed], escalated),
            (escalated, &[], escalated),
        ];
        for (state, readings, expected) in cases {
            assert_eq!(next_backoff(state, 0, readings, 0), expected, "{readings:?}");
        }
    }

    #[test]
    fn autopilot_cron_backoff_caps_and_stays_off_without_flag() {
        let mut state = Backoff::default();
        for _ in 0..20 {
            state = next_backoff(state, 0, &[Reading::RateLimited], 0);
        }
        assert_eq!(state.until_ms, RATE_CAP_MS);
        assert_eq!(gate(false, Backoff::default(), 0), Gate::Off);
        assert!(!executor::discovery_enabled(None));
    }
}
