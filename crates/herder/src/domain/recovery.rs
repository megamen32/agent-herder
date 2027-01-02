//! Native observations and bounded submission for existing-session recovery.

use super::{
    adapter::{Admission, ReadError, RequestKey, SendMode, SubmitError},
    address::{InstanceRef, SessionAddress},
};
use std::borrow::Cow;

/// Exact latest eligible failed or interrupted native turn and its input.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveryBoundary {
    pub turn_id: String,
    pub input_item_id: String,
    pub cwd: String,
    pub provider: String,
    pub model: Option<String>,
    pub started_at_ms: u64,
    /// Last human input or agent output. Failed recovery attempts do not count,
    /// so they cannot keep an old session young. `None`: none was found.
    pub last_work_at_ms: Option<u64>,
    pub failure: RecoveryFailure,
    /// Native parents, nearest first, verified against this turn's root.
    pub ancestors: Vec<RecoveryAncestor>,
}

/// How long after its last work a session may still be continued automatically.
pub const DEFAULT_RECOVER_WITHIN_MINUTES: u64 = 60;
/// Discovery reads the last 48 hours, so a longer limit would have no effect.
pub const MAX_RECOVER_WITHIN_MINUTES: u64 = 48 * 60;

/// Pause before the first, second and third attempt since the last work.
/// There is no fourth one.
const ATTEMPT_PAUSES_MS: [u64; 3] = [0, 2 * 60_000, 10 * 60_000];

/// The oldest eligible work timestamp, carried between live settings reads.
/// A larger window can retain newer work longer without bringing expired work back.
#[derive(Clone, Copy, Default)]
pub(crate) struct RecoveryWindow {
    oldest_work_ms: u64,
}

impl RecoveryWindow {
    pub(crate) fn observe(self, minutes: u64, now_ms: u64) -> Self {
        Self {
            oldest_work_ms: self
                .oldest_work_ms
                .max(now_ms.saturating_sub(minutes.saturating_mul(60_000))),
        }
    }

    pub(crate) fn admits(self, boundary: &RecoveryBoundary) -> bool {
        boundary
            .last_work_at_ms
            .is_some_and(|at| at >= self.oldest_work_ms)
    }
}

impl RecoveryBoundary {
    /// Whether one more attempt is due after those sent at `sent_at_ms`.
    /// A human message or agent output starts a new count. An overloaded service
    /// has its own growing pause in the adapter.
    pub(crate) fn attempt_due(&self, sent_at_ms: &[u64], now_ms: u64) -> bool {
        if self.failure == RecoveryFailure::Overloaded {
            return true;
        }
        // Send times are truncated to seconds.
        let since_work = sent_at_ms.iter().filter(|at| {
            self.last_work_at_ms
                .is_none_or(|work| at.saturating_add(1000) > work)
        });
        let last = since_work.clone().max().copied().unwrap_or(0);
        ATTEMPT_PAUSES_MS
            .get(since_work.count())
            .is_some_and(|pause| last.saturating_add(*pause) <= now_ms)
    }

    /// Codex starts turns directly. Queued native recovery receipts identify the input.
    pub(crate) fn receipt_id(&self, harness: &str) -> &str {
        if crate::adapters::ahap_dispatch::manifest::caps(harness).turn_receipt {
            &self.turn_id
        } else {
            &self.input_item_id
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq, serde::Serialize)]
pub struct RecoveryAncestor {
    pub address: SessionAddress,
    pub cwd: String,
    pub turn_id: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum RecoveryFailure {
    Interrupted,
    Quota,
    Throttled,
    Overloaded,
    /// The account or the model is refused. Only a person can repair that.
    Refused,
    Retryable,
}

/// Statuses that name the account or the model, not the request or a passing outage.
pub(crate) fn refused_status(status: Option<u64>) -> bool {
    matches!(status, Some(401 | 403 | 404))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct RecoveryRoute {
    pub provider: String,
    pub model: Option<String>,
}

#[derive(Debug, Eq, PartialEq)]
pub enum SameRouteRetry {
    Hold,
    Ready,
    /// The saved route must follow its configured quota policy.
    UseQuotaPolicy,
}

/// Credential bound to a native provider endpoint. Only its digest crosses
/// the adapter boundary.
#[derive(Clone, Eq, PartialEq)]
pub struct RecoveryCredential {
    pub endpoint: String,
    pub sha256: String,
}

pub struct RecoveryQuotaProof<'a> {
    pub credential: &'a RecoveryCredential,
    pub still_available: &'a (dyn Fn() -> bool + Sync),
}

pub struct RecoveryPermit<'a> {
    pub reserve: u8,
    pub quota_proof: Option<RecoveryQuotaProof<'a>>,
    pub still_allowed: &'a (dyn Fn() -> bool + Sync),
}

pub trait RecoveryControl: Send + Sync {
    fn harness(&self) -> &'static str;
    fn instance(&self) -> &InstanceRef;
    fn mode(&self) -> SendMode;
    /// Match the latest failed input against the ID stored by this adapter's delivery receipt.
    fn receipt_id<'a>(&self, boundary: &'a RecoveryBoundary) -> Cow<'a, str> {
        Cow::Borrowed(boundary.receipt_id(self.harness()))
    }
    fn read_boundary(&self, target: &SessionAddress)
    -> Result<Option<RecoveryBoundary>, ReadError>;
    fn quota(&self, provider: &str, cwd: &str, reserve: u8) -> Option<bool>;
    fn credential(&self, provider: &str, model: &str, cwd: &str) -> Option<RecoveryCredential>;
    /// Recheck a terminal throttle if the adapter needs more evidence than its boundary.
    fn same_route_retry(
        &self,
        _target: &SessionAddress,
        _boundary: &RecoveryBoundary,
    ) -> SameRouteRetry {
        SameRouteRetry::Ready
    }
    fn supports_alternate(
        &self,
        _target: &SessionAddress,
        _boundary: &RecoveryBoundary,
        _route: &RecoveryRoute,
    ) -> bool {
        false
    }

    /// Submit at most once. If admission is uncertain, the owner reconciles
    /// the same request key without calling submit again.
    fn submit(
        &self,
        target: &SessionAddress,
        boundary: &RecoveryBoundary,
        route: &RecoveryRoute,
        permit: RecoveryPermit<'_>,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_account_and_model_statuses_are_refusals() {
        for (status, expected) in [
            (Some(401), true),
            (Some(403), true),
            (Some(404), true),
            (Some(400), false),
            (Some(408), false),
            (Some(429), false),
            (Some(503), false),
            (None, false),
        ] {
            assert_eq!(refused_status(status), expected, "{status:?}");
        }
    }

    #[test]
    fn three_attempts_with_growing_pauses_follow_one_piece_of_work() {
        const MIN: u64 = 60_000;
        let mut boundary = RecoveryBoundary {
            turn_id: "turn".into(),
            input_item_id: "input".into(),
            cwd: "/work".into(),
            provider: "provider".into(),
            model: None,
            started_at_ms: 100 * MIN,
            last_work_at_ms: Some(100 * MIN),
            failure: RecoveryFailure::Retryable,
            ancestors: vec![],
        };
        for (sent, now, expected) in [
            (vec![], 100, true),
            (vec![100], 101, false),
            (vec![100], 102, true),
            (vec![100, 102], 111, false),
            (vec![102, 100], 112, true),
            (vec![100, 102, 112], 150, false),
            // Attempts before the last work belong to an older failure.
            (vec![70, 72, 82], 100, true),
            (vec![70, 72, 82, 101], 102, false),
        ] {
            let sent_ms: Vec<u64> = sent.iter().map(|at| at * MIN).collect();
            let got = boundary.attempt_due(&sent_ms, now * MIN);
            assert_eq!(got, expected, "sent {sent:?}, now {now}");
        }
        boundary.failure = RecoveryFailure::Overloaded;
        assert!(boundary.attempt_due(&[100 * MIN; 5], 100 * MIN));
    }

    #[test]
    fn only_recent_work_may_be_continued() {
        let hour = 60 * 60_000;
        let boundary = |last_work_at_ms| RecoveryBoundary {
            turn_id: "turn".into(),
            input_item_id: "input".into(),
            cwd: "/work".into(),
            provider: "provider".into(),
            model: None,
            // The turn itself is fresh: a failed recovery started it.
            started_at_ms: 10 * hour,
            last_work_at_ms,
            failure: RecoveryFailure::Retryable,
            ancestors: vec![],
        };
        let now = 10 * hour;
        for (last_work, minutes, expected) in [
            (Some(now), 60, true),
            (Some(now - hour), 60, true),
            (Some(now - hour - 1), 60, false),
            (Some(now - hour - 1), 61, true),
            (Some(now + 5), 60, true),
            (None, 60, false),
        ] {
            let got = RecoveryWindow::default()
                .observe(minutes, now)
                .admits(&boundary(last_work));
            assert_eq!(got, expected, "{last_work:?} within {minutes} min");
        }

        let initial = RecoveryWindow::default().observe(60, now);
        let expanded = initial.observe(90, now + 60_000);
        let later = expanded.observe(90, now + hour);
        let narrowed = expanded.observe(30, now + 60_000);
        for (window, expected) in [
            (initial, [false, true, true, true]),
            (expanded, [false, true, true, true]),
            (later, [false, false, true, true]),
            (narrowed, [false, false, true, true]),
        ] {
            // At the later observation, the third row is 75 min old: the new
            // 90 min window keeps it, whereas a 60 min window would drop it.
            let work = [now - hour - 1, now - hour, now - hour / 4, now]
                .map(|at| boundary(Some(at)));
            assert_eq!(work.map(|boundary| window.admits(&boundary)), expected);
        }
    }
}
