//! Pure timing policy: queued creation has distinct admission and RPC budgets.
use std::time::Duration;

const CREATE_QUEUE_MIN: Duration = Duration::from_secs(30);

pub(super) struct CallBudget {
    timeout: Duration,
    separate_create: bool,
}

impl CallBudget {
    pub(super) fn for_method(method: &str, timeout: Duration) -> Self {
        Self {
            timeout,
            separate_create: matches!(method, "createSession" | "createSessionWithOptions"),
        }
    }

    pub(super) fn queue_timeout(&self) -> Duration {
        if self.separate_create {
            self.timeout.max(CREATE_QUEUE_MIN)
        } else {
            self.timeout
        }
    }

    pub(super) fn preflight_timeout(&self, queued: Duration) -> Duration {
        // For ordinary methods the queue, lazy init and RPC still share one deadline.
        if self.separate_create {
            self.timeout
        } else {
            self.timeout.saturating_sub(queued)
        }
    }

    pub(super) fn rpc_timeout(&self, preflight_remaining: Duration) -> Duration {
        if self.separate_create {
            // No create has been written yet; don't spend its budget on the queue or init.
            self.timeout
        } else {
            preflight_remaining
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_creation_gets_a_distinct_bounded_queue_and_rpc_budget() {
        for (method, timeout, queue, preflight, rpc) in [
            ("createSession", 10, 30, 10, 10),
            ("createSessionWithOptions", 10, 30, 10, 10),
            ("createSession", 45, 45, 45, 45),
            ("sendMessage", 10, 10, 0, 0),
            ("getSessionMessages", 10, 10, 0, 0),
            ("listSessions", 10, 10, 0, 0),
        ] {
            let budget = CallBudget::for_method(method, Duration::from_secs(timeout));
            assert_eq!(budget.queue_timeout(), Duration::from_secs(queue));
            assert_eq!(
                budget.preflight_timeout(Duration::from_secs(12)),
                Duration::from_secs(preflight)
            );
            assert_eq!(
                budget.rpc_timeout(Duration::from_secs(preflight.saturating_sub(1))),
                Duration::from_secs(rpc)
            );
        }
    }

    #[test]
    fn ordinary_calls_keep_the_remaining_budget() {
        let budget = CallBudget::for_method("sendMessage", Duration::from_secs(10));
        assert_eq!(
            budget.preflight_timeout(Duration::from_secs(2)),
            Duration::from_secs(8)
        );
        assert_eq!(
            budget.rpc_timeout(Duration::from_secs(7)),
            Duration::from_secs(7)
        );
    }
}
