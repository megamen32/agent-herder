//! The connection's own calls. A call checks the runner out and speaks to it (recovery.rs). A read that may overtake a call in flight is answered on the side.
use super::{
    AhapClient, AhapError, ReadFailure, StateLease, call_budget::CallBudget, read_failure::safe_read, side,
};
use serde_json::Value;
use std::{
    sync::{Arc, atomic::Ordering},
    time::Instant,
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
    fn try_side_read(&self, method: &str, params: &Value) -> Option<Result<Value, AhapError>> {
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
        let result = before.side.read(method, params.clone(), self.timeout);
        drop(read);
        Some(result)
    }

    pub fn call(&self, method: &str, params: Value) -> Result<Value, AhapError> {
        if !self.supports(method) {
            return Err(AhapError::Unsupported);
        }
        if let Some(result) = self.try_side_read(method, &params) {
            return result;
        }
        let started = Instant::now();
        let budget = CallBudget::for_method(&self.harness, method, self.timeout);
        let mut lease = self.checkout(started + budget.queue_timeout()).map_err(|e| match e {
            AhapError::BeforeSend if safe_read(method) => {
                AhapError::Read(ReadFailure::QueueTimeout)
            }
            e => e,
        })?;
        let checked_out = Instant::now();
        let deadline = checked_out + budget.preflight_timeout(checked_out.saturating_duration_since(started));
        let s = lease.state.as_mut().expect("checked out AHAP state");
        self.call_checked_out(s, method, params, deadline, &budget)
    }
}
