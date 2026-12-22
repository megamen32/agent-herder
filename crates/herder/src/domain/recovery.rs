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

impl RecoveryBoundary {
    /// An old session is left to its owner: its context is stale.
    pub(crate) fn worked_within(&self, minutes: u64, now_ms: u64) -> bool {
        self.last_work_at_ms
            .is_some_and(|at| now_ms.saturating_sub(at) <= minutes.saturating_mul(60_000))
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
    Retryable,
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
            let got = boundary(last_work).worked_within(minutes, now);
            assert_eq!(got, expected, "{last_work:?} within {minutes} min");
        }
    }
}
