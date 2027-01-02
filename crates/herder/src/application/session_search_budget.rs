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
    index_reserve: Duration,
}

impl SearchBudget {
    pub(crate) fn new(deadline: Instant) -> (watch::Sender<()>, Self) {
        let (caller, live) = watch::channel(());
        (
            caller,
            Self {
                deadline,
                caller: live,
                index_reserve: Duration::ZERO,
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
            index_reserve: self.index_reserve,
        }
    }

    /// The workflow caller reserves time for the already available index and
    /// the final access recheck. Ordinary admitted MCP searches keep their
    /// existing zero reserve.
    pub(crate) fn with_index_reserve(mut self, reserve: Duration) -> Self {
        self.index_reserve = reserve;
        self
    }

    pub fn optional_stage(&self, maximum: Duration) -> Self {
        let now = Instant::now();
        let slice = optional_slice(self.remaining(), maximum, self.index_reserve);
        self.capped_at(now + slice)
    }

    pub fn may_start_optional_work(&self) -> bool {
        !optional_slice(self.remaining(), Duration::MAX, self.index_reserve).is_zero()
    }
}

fn optional_slice(remaining: Option<Duration>, maximum: Duration, reserve: Duration) -> Duration {
    remaining
        .unwrap_or_default()
        .saturating_sub(reserve)
        .min(maximum)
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

    #[test]
    fn optional_refresh_cannot_spend_the_index_reserve() {
        let seconds = Duration::from_secs;
        for (remaining, cap, reserve, expected) in [
            (None, 8, 1, 0),
            (Some(0), 8, 1, 0),
            (Some(1), 8, 1, 0),
            (Some(4), 8, 1, 3),
            (Some(20), 8, 1, 8),
            (Some(4), 8, 0, 4),
        ] {
            assert_eq!(
                optional_slice(remaining.map(seconds), seconds(cap), seconds(reserve)),
                seconds(expected)
            );
        }
    }
}
