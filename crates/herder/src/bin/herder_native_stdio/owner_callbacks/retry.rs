use super::IndexEnrichment;
use std::{collections::HashMap, hash::Hash};

const MAX_RETRIES: u8 = 2;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CallbackStamp {
    pub native: i64,
    pub revision_conflicts: u8,
    pub busy_attempts: u8,
    pub retry_pending: bool,
}
impl CallbackStamp {
    pub(super) fn settled(native: i64) -> Self {
        Self { native, revision_conflicts: 0, busy_attempts: 0, retry_pending: false }
    }
}
pub(super) fn callback_stamp(previous: Option<CallbackStamp>, native: i64, enrichment: IndexEnrichment) -> CallbackStamp {
    match enrichment {
        IndexEnrichment::RevisionConflict => {
            let conflicts = previous.filter(|seen| seen.native == native)
                .map_or(0, |seen| seen.revision_conflicts).saturating_add(1);
            CallbackStamp { native, revision_conflicts: conflicts, busy_attempts: 0, retry_pending: conflicts <= MAX_RETRIES }
        }
        IndexEnrichment::Applied | IndexEnrichment::Unavailable => CallbackStamp::settled(native),
    }
}
pub(super) fn busy_stamp(previous: Option<CallbackStamp>, native: i64) -> CallbackStamp {
    let mut next = previous.filter(|seen| seen.native == native).unwrap_or_else(|| CallbackStamp::settled(native));
    next.busy_attempts = next.busy_attempts.saturating_add(1);
    next.retry_pending = next.busy_attempts <= MAX_RETRIES;
    next
}
pub(super) fn unchanged<K: Hash + Eq>(seen: &HashMap<K, CallbackStamp>, child: &K, stamp: Option<&i64>) -> bool {
    stamp.is_some_and(|stamp| seen.get(child).is_some_and(|seen| seen.native == *stamp && !seen.retry_pending))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn busy_retry_is_independent_and_bounded_per_native_stamp() {
        let conflict = callback_stamp(None, 7, IndexEnrichment::RevisionConflict);
        let busy = busy_stamp(Some(conflict), 7);
        assert_eq!((busy.revision_conflicts, busy.busy_attempts, busy.retry_pending), (1, 1, true));
        let second = busy_stamp(Some(busy), 7);
        assert!(second.retry_pending);
        assert!(!busy_stamp(Some(second), 7).retry_pending);
        assert_eq!(busy_stamp(Some(second), 8).busy_attempts, 1);
        assert_eq!(callback_stamp(Some(busy), 7, IndexEnrichment::Applied), CallbackStamp::settled(7));
    }
}
