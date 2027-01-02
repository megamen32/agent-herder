//! When a reset is spent, retried or given up, and when an account is read.
//! Pure: the clock and the journal come in as arguments.
use super::{
    Failure, Outcome, Reset,
    journal::{Account, Claim, State},
};
use sha2::{Digest, Sha256};

pub const MINUTE: i64 = 60_000;
pub const HOUR: i64 = 60 * MINUTE;
/// Two resets of one account spent together refill the limit once, so each
/// earlier one leaves a day to use what it refilled.
const STAGGER: i64 = 24 * HOUR;
const READ_EVERY: i64 = 6 * HOUR;
/// A little under the five minutes between two passes, so that each pass may retry.
pub(super) const RETRY: i64 = 4 * MINUTE;

/// One use of one reset, and when it is spent.
#[derive(Debug, Clone, PartialEq)]
pub struct Unit {
    /// The last use of a grant and the one before it are different units, so an
    /// attempt with an unknown outcome is repeated as the same unit.
    pub key: String,
    pub reset: Reset,
    pub due_ms: i64,
    pub expires_ms: i64,
}

/// Every use that can burn, the earliest first.
pub fn units(account: &str, resets: &[Reset], lead_ms: i64) -> Vec<Unit> {
    let mut dated: Vec<(i64, &Reset)> =
        resets.iter().filter_map(|reset| Some((reset.expires_at_ms?, reset))).collect();
    dated.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.id.cmp(&a.1.id)));
    let mut later: Option<i64> = None;
    let mut units = Vec::new();
    for (expires_ms, reset) in dated {
        for left in 1..=reset.left.min(16) {
            let due_ms = later.map_or(expires_ms - lead_ms, |due| (expires_ms - lead_ms).min(due - STAGGER));
            later = Some(due_ms);
            let key = format!("{account}/{}#{left}", reset.id);
            units.push(Unit { key, reset: reset.clone(), due_ms, expires_ms });
        }
    }
    units.reverse();
    units
}

/// Whether this unit is spent now. `wanted`: its limit is used up already.
/// Before its time a refusal is asked about again only once an hour.
pub fn spend_now(unit: &Unit, claim: Option<&Claim>, wanted: bool, now: i64) -> bool {
    let due = now >= unit.due_ms;
    let pause = match claim {
        Some(claim) if !due && claim.state == State::Refused => HOUR,
        _ => RETRY,
    };
    (due || wanted)
        && now < unit.expires_ms
        && claim.is_none_or(|claim| !claim.state.settled() && now - claim.last_at_ms >= pause)
}

/// The id a provider uses to answer a repeated request without spending twice.
/// It changes only after a clear refusal, so a lost answer is asked about again.
pub fn request_id(key: &str, refusals: u32) -> String {
    let hash = Sha256::digest(format!("herder-limit-reset:{key}:{refusals}").as_bytes());
    let hex: String = hash[..16].iter().map(|byte| format!("{byte:02x}")).collect();
    format!("{}-{}-4{}-8{}-{}", &hex[..8], &hex[8..12], &hex[13..16], &hex[17..20], &hex[20..])
}

/// The claim as it is written before the provider is asked.
pub fn started(claim: Option<&Claim>, expires_ms: i64, now: i64) -> Claim {
    let mut next = claim.cloned().unwrap_or_default();
    next.state = State::Unknown;
    next.detail = "no answer yet".into();
    next.last_at_ms = now;
    next.expires_ms = expires_ms;
    next.tries += 1;
    next
}

pub fn answered(mut claim: Claim, outcome: Outcome) -> Claim {
    (claim.state, claim.detail) = match outcome {
        Outcome::Done => (State::Done, String::new()),
        Outcome::Gone(why) => (State::Gone, why),
        Outcome::Unknown(why) => (State::Unknown, why),
        Outcome::Refused(why) => {
            claim.refusals += 1;
            (State::Refused, why)
        }
    };
    claim
}

/// A lost answer is settled by the next reading: the unit is no longer listed.
/// After the expiry that proves nothing, because an unused reset is gone too.
pub fn settle_missing(claim: &mut Claim, listed: bool, now: i64) {
    if claim.state == State::Unknown && !listed && now < claim.expires_ms {
        claim.state = State::Done;
        claim.detail = "no longer listed".into();
    }
}

/// Reads are rare; one more is made right before a reset is spent.
pub fn read_now(account: Option<&Account>, spending: bool, now: i64) -> bool {
    let Some(account) = account else { return true };
    if now < account.retry_at_ms {
        return false;
    }
    spending || account.failure.is_some() || now - account.read_at_ms >= READ_EVERY
}

/// The provider's own pause wins; otherwise the pause doubles from 30 minutes.
pub fn retry_at(failure: &Failure, failures: u32, now: i64) -> i64 {
    let own = (30 * MINUTE) << failures.min(4);
    now + failure.retry_after_ms.unwrap_or(own).clamp(MINUTE, READ_EVERY)
}

#[cfg(test)]
#[path = "plan_tests.rs"]
mod tests;
