//! The connection's own calls. A call checks the runner out and speaks to it (recovery.rs). A read that may overtake a call in flight is answered on the side.
use super::{
    AhapClient, AhapError, ReadFailure, StateLease, call_budget::CallBudget, read_failure::safe_read, side,
};
use serde_json::Value;
use std::{
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

impl AhapClient {
    pub(super) fn checkout(&self, deadline: Instant) -> Result<StateLease<'_>, AhapError> {
        let slot = self.state.lock().map_err(|_| AhapError::Unavailable)?;
        let (mut slot, _) = self
            .available
            .wait_timeout_while(
                slot,
                deadline.saturating_duration_since(Instant::now()),
                |state| state.is_none(),
            )
            .map_err(|_| AhapError::Unavailable)?;
        if slot.is_none() || Instant::now() >= deadline {
            // This caller has not written anything. The in-flight caller keeps
            // ownership of the runner and its outcome is left untouched.
            return Err(AhapError::BeforeSend);
        }
        Ok(StateLease {
            client: self,
            state: slot.take(),
        })
    }

    /// The side's answer, or None when the read has to queue behind the call in flight.
    fn try_side_read(&self, method: &str, params: &Value, timeout: Duration, bounded_list: bool) -> Option<Result<Value, AhapError>> {
        let checked_out = self.state.try_lock().is_ok_and(|slot| slot.is_none());
        if !side::overtakes(method) || !checked_out {
            return None;
        }
        let before = self.live();
        if !before.concurrent_reads {
            return None;
        }
        let read = before.side.begin()?;
        // A swap sets the flag before it waits for reads in flight, and publishes the new runner
        // before it clears the flag. A read that passes both checks is on the live runner.
        if self.swapping.load(Ordering::SeqCst) || !Arc::ptr_eq(&before, &self.live()) {
            return None;
        }
        let result = before.side.read(method, params.clone(), timeout, bounded_list.then_some(self.timeout));
        drop(read);
        Some(result)
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value, AhapError> {
        self.call_with_budget(method, params, false)
    }

    /// Only public session listings get the short budget, and only when the
    /// runner supports side reads whose late reply cannot poison the connection.
    pub fn call_bounded_listing(&self, params: Value) -> Result<Value, AhapError> {
        self.call_with_budget("listSessions", params, true)
    }

    fn call_with_budget(&self, method: &str, params: Value, bound_list: bool) -> Result<Value, AhapError> {
        if !self.supports(method) {
            return Err(AhapError::Unsupported);
        }
        let live = self.live();
        let bounded = bound_list && live.concurrent_reads;
        let first_list = bound_list
            && live
                .listing_state
                .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire)
                .is_ok();
        let timeout = listing_timeout(self.timeout, bounded, first_list);
        if let Some(result) = self.try_side_read(method, &params, timeout, bounded) {
            if result.is_ok() && bound_list {
                live.listing_state.store(2, Ordering::Release);
            }
            return result;
        }
        let started = Instant::now();
        let budget = CallBudget::for_method(method, timeout);
        let mut lease = self.checkout(started + budget.queue_timeout()).map_err(|e| match e {
            AhapError::BeforeSend if safe_read(method) => {
                AhapError::Read(ReadFailure::QueueTimeout)
            }
            e => e,
        })?;
        if bounded && !self.live().concurrent_reads {
            return Err(AhapError::Read(ReadFailure::Unavailable));
        }
        let checked_out = Instant::now();
        let deadline = checked_out + budget.preflight_timeout(checked_out.saturating_duration_since(started));
        let s = lease.state.as_mut().expect("checked out AHAP state");
        let result = self.call_checked_out(s, method, params, deadline, &budget, bounded);
        if result.is_ok() && bound_list {
            live.listing_state.store(2, Ordering::Release);
        }
        result
    }
}

fn listing_timeout(configured: Duration, bounded: bool, first_list: bool) -> Duration {
    if !bounded {
        configured
    } else if first_list {
        configured.min(Duration::from_secs(10))
    } else {
        configured.min(Duration::from_secs(3))
    }
}

#[test]
fn bounded_listing_never_extends_a_deadline_or_changes_other_calls() {
    for (seconds, bounded, first_list, expected) in [
        (120, true, true, 10),
        (120, true, false, 3),
        (1, true, true, 1),
        (1, true, false, 1),
        (120, false, true, 120),
        (120, false, false, 120),
    ] {
        assert_eq!(
            listing_timeout(Duration::from_secs(seconds), bounded, first_list),
            Duration::from_secs(expected)
        );
    }
}

#[test]
fn first_list_gets_one_extended_budget_then_short_budget() {
    assert_eq!(
        listing_timeout(Duration::from_secs(12), true, true),
        Duration::from_secs(10)
    );
    assert_eq!(
        listing_timeout(Duration::from_secs(12), true, false),
        Duration::from_secs(3)
    );
}
