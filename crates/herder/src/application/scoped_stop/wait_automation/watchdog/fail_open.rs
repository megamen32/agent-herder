//! Fail open for a stall check whose page snapshot stays unavailable. The
//! decision is `domain::unobserved::decide`; this file only carries it out.
use super::auto_continue::{self, Readiness, Turn, continuation_key, record_readiness};
use super::*;
use crate::domain::auto_continue as policy;
use crate::domain::stall_watchdog::Status;
use crate::domain::unobserved::{self, Decision};

/// Shown to a person only when the watchdog cannot continue on its own.
const ASK: &str = "Снимок страницы ChatGPT недоступен несколько проверок подряд, а автопродолжение не может безопасно продолжить ход. Проверьте чат: как продолжить работу?";

/// What the check does after an unavailable snapshot.
pub(super) enum Step {
    /// Nothing decided: the ordinary backoff applies.
    Retry,
    /// Saved; deliver this continuation key now.
    Deliver(String),
    /// Saved; nothing to deliver until the next check.
    Saved,
}

/// Decides and persists before any continuation is delivered.
pub(super) fn step(
    turn: &Turn,
    writer: &Writer,
    s: &mut State,
    intent: &str,
    observed: Status,
    enabled: bool,
    busy: u32,
) -> Result<Step> {
    let actionable = enabled && s.auto.fresh && s.pending.is_none();
    if s.auto.blind_since == 0 {
        s.auto.blind_since = turn.now;
    }
    let blind = unobserved::blind_secs(s.auto.blind_since, turn.now);
    match unobserved::decide(unobserved::skips(s.failures, busy), observed, actionable, blind, s.auto.continued, unobserved::blind_budget(turn.max)) {
        Decision::Wait => Ok(Step::Retry),
        // One continuation per turn: after one, the next waits for the deadline (saved with the state).
        Decision::Continue if !policy::spaced(turn.now, s.auto.sent_at) => Ok(Step::Retry),
        Decision::Continue => {
            warn("snapshot_unobserved_continue");
            crate::application::log_queue::line(format!("INFO stall watchdog: continuation path=blind session=…{} answer=-", super::auto_continue::session_tail(&turn.session)));
            let key = continuation_key(turn, intent);
            // Debounce: the next blind continuation needs the full run of skips again.
            s.failures = 0;
            s.auto.blind_since = 0;
            s.auto.continued = s.auto.continued.saturating_add(1);
            s.auto.sent_at = turn.now;
            s.auto.attempts = 1;
            s.auto.waits = 0;
            s.pending = Some(key.clone());
            s.due = turn.now.saturating_add(policy::POLL);
            auto_continue::save(writer, &turn.scope, &turn.session, s, turn.now)?;
            Ok(Step::Deliver(key))
        }
        Decision::Ask => {
            if !s.auto.asked {
                warn("snapshot_unobserved_ask");
                record_readiness(
                    writer,
                    &turn.session,
                    intent,
                    turn.now,
                    Readiness::GaveUp(ASK),
                );
            }
            s.auto.asked = true;
            s.due = turn
                .now
                .saturating_add(policy::delay(true, false, turn.interval));
            auto_continue::save(writer, &turn.scope, &turn.session, s, turn.now)?;
            Ok(Step::Saved)
        }
    }
}

#[test]
fn ask_text_fits_the_callback_store() {
    assert!(ASK.len() <= 4096);
}
