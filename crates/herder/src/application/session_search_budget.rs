//! Lifetime of one admitted metadata search. The caller owns the sender;
//! closing it stops asynchronous work and is visible at blocking read edges.
use std::time::{Duration, Instant};
use tokio::sync::watch;

tokio::task_local! {
    pub(crate) static SEARCH_BUDGET: SearchBudget;
}

#[derive(Clone)]
pub struct SearchBudget {
    deadline: Instant,
    caller: watch::Receiver<()>,
}

impl SearchBudget {
    pub(crate) fn new(deadline: Instant) -> (watch::Sender<()>, Self) {
        let (caller, live) = watch::channel(());
        (
            caller,
            Self {
                deadline,
                caller: live,
            },
        )
    }

    async fn caller_left(&mut self) {
        // Nothing is sent: the sender is solely a lifetime guard.
        let _ = self.caller.changed().await;
    }

    /// Drop an in-flight async read if the caller leaves or this stage expires.
    pub async fn run_while_live<T>(&self, read: impl std::future::Future<Output = T>) -> Option<T> {
        self.remaining()?;
        let mut caller = self.clone();
        tokio::select! {
            biased;
            _ = caller.caller_left() => None,
            _ = tokio::time::sleep_until(self.deadline.into()) => None,
            result = read => Some(result),
        }
    }

    pub(crate) fn stop_reason(&self) -> Option<&'static str> {
        stop_reason(
            Instant::now() >= self.deadline,
            self.caller.has_changed().is_err(),
        )
    }

    pub fn remaining(&self) -> Option<Duration> {
        if self.caller.has_changed().is_err() {
            return None;
        }
        let left = self.deadline.checked_duration_since(Instant::now())?;
        (!left.is_zero()).then_some(left)
    }

    pub fn capped_at(&self, deadline: Instant) -> Self {
        Self {
            deadline: self.deadline.min(deadline),
            caller: self.caller.clone(),
        }
    }
}

pub fn current() -> Option<SearchBudget> {
    SEARCH_BUDGET.try_with(Clone::clone).ok()
}

/// Cheap checkpoint before starting another piece of blocking search work.
pub fn checkpoint() -> Result<(), &'static str> {
    match current().and_then(|budget| budget.stop_reason()) {
        Some("read_deadline") => Err("owner_read_timeout"),
        Some(_) => Err("cancelled"),
        None => Ok(()),
    }
}

/// Pure policy for a SQLite busy retry. Missing or exhausted budgets stop;
/// an active budget sleeps for at most the configured slice.
pub(crate) fn retry_delay(remaining: Option<Duration>, max_delay: Duration) -> Option<Duration> {
    remaining.filter(|left| !left.is_zero()).map(|left| left.min(max_delay))
}

fn stop_reason(expired: bool, caller_left: bool) -> Option<&'static str> {
    match (expired, caller_left) {
        (true, _) => Some("read_deadline"),
        (false, true) => Some("caller_left"),
        (false, false) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sqlite_retry_policy_stops_without_a_live_budget_and_caps_active_waits() {
        let slice = Duration::from_millis(5);
        for (remaining, expected) in [
            (None, None),
            (Some(Duration::ZERO), None),
            (Some(Duration::from_millis(2)), Some(Duration::from_millis(2))),
            (Some(Duration::from_millis(20)), Some(slice)),
        ] {
            assert_eq!(retry_delay(remaining, slice), expected);
        }
    }

    #[test]
    fn distinguishes_abandonment_from_the_deadline() {
        for (expired, caller_left, expected) in [
            (false, false, None),
            (false, true, Some("caller_left")),
            (true, false, Some("read_deadline")),
            (true, true, Some("read_deadline")),
        ] {
            assert_eq!(stop_reason(expired, caller_left), expected);
        }
    }

    #[test]
    fn a_stage_cannot_extend_the_search_or_outlive_its_caller() {
        let now = Instant::now();
        let deadline = now + Duration::from_secs(60);
        let (caller, budget) = SearchBudget::new(deadline);
        assert_eq!(
            budget.capped_at(now + Duration::from_secs(90)).deadline,
            deadline
        );
        let slice = budget.capped_at(now + Duration::from_secs(30));
        assert_eq!(slice.deadline, now + Duration::from_secs(30));
        drop(caller);
        assert_eq!(slice.remaining(), None);
    }
}
