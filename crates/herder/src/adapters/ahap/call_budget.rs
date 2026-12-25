//! Pure timing policy: queued ZCode creation has distinct admission and RPC budgets.
use std::time::Duration;

const ZCODE_CREATE_QUEUE_MIN: Duration = Duration::from_secs(30);

pub(super) struct CallBudget {
    timeout: Duration,
    separate_create: bool,
}

impl CallBudget {
    pub(super) fn for_method(harness: &str, method: &str, timeout: Duration) -> Self {
        Self {
            timeout,
            separate_create: harness == "zcode"
                && matches!(method, "createSession" | "createSessionWithOptions"),
        }
    }

    pub(super) fn queue_timeout(&self) -> Duration {
        if self.separate_create {
            self.timeout.max(ZCODE_CREATE_QUEUE_MIN)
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
    fn only_zcode_creation_gets_a_distinct_bounded_queue_and_rpc_budget() {
        for (harness, method, timeout, queue, preflight, rpc) in [
            ("zcode", "createSession", 10, 30, 10, 10),
            ("zcode", "createSessionWithOptions", 10, 30, 10, 10),
            ("zcode", "createSession", 45, 45, 45, 45),
            ("zcode", "sendMessage", 10, 10, 0, 0),
            ("opencode", "createSession", 10, 10, 0, 0),
            ("codex", "createSessionWithOptions", 10, 10, 0, 0),
            ("zcode", "listSessions", 10, 10, 0, 0),
        ] {
            let budget = CallBudget::for_method(harness, method, Duration::from_secs(timeout));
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
}
