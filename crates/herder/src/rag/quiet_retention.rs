//! Bounded process-local retention for already scoped quiet observations.
//! No worker call site, persistent state, source body or indexing permission.
use super::{observe, valid_digest, Observation, QuietDecision};
use crate::rag::scope::DiscoveredSource;
use std::{
    collections::{BTreeMap, BTreeSet},
    time::Duration,
};

const MAX_OBSERVATIONS: usize = 8192;
const RETENTION_TTL: Duration = Duration::from_secs(30 * 60);

// Fixed-size keys cannot grow with untrusted input. Both existing scope
// witnesses bind owner/registration/generation; the digest is checked by
// Observation and binds the project and revision as well.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Key {
    checkpoint: [u8; 64],
    source: [u8; 64],
}

impl Key {
    fn from_source(source: &DiscoveredSource) -> Option<Self> {
        if !valid_digest(&source.checkpoint_scope) || !valid_digest(&source.source_scope) {
            return None;
        }
        Some(Self {
            checkpoint: source.checkpoint_scope.as_bytes().try_into().ok()?,
            source: source.source_scope.as_bytes().try_into().ok()?,
        })
    }
}

/// Eligibility is only the observation predicate, never a current index,
/// permit, receipt or complete-coverage claim.
#[derive(Debug, PartialEq, Eq)]
pub(in super::super) enum RetainedStatus {
    Waiting,
    EligibleObserved,
    ExistingTimestamp,
    MissingRevision,
    Unknown,
}

/// Two bounded indexes, with exactly one recency key for each observation.
/// Ordered oldest-first expiry/eviction costs O(log capacity) per removal;
/// equal timestamps have a deterministic exact-key tie break.
pub(in super::super) struct Retention {
    observations: BTreeMap<Key, Observation>,
    recency: BTreeSet<(Duration, Key)>,
    last_now: Option<Duration>,
    capacity: usize,
    ttl: Duration,
}

impl Retention {
    pub(in super::super) fn new() -> Self {
        Self::with_limits(MAX_OBSERVATIONS, RETENTION_TTL)
    }

    fn with_limits(capacity: usize, ttl: Duration) -> Self {
        Self {
            observations: BTreeMap::new(),
            recency: BTreeSet::new(),
            last_now: None,
            capacity: capacity.min(MAX_OBSERVATIONS),
            ttl,
        }
    }

    fn clear(&mut self) {
        self.observations.clear();
        self.recency.clear();
    }

    fn take(&mut self, key: Key) -> Option<Observation> {
        let old = self.observations.remove(&key)?;
        if !self.recency.remove(&(old.last_seen, key)) {
            // Inconsistent retention can never be evidence of a quiet period.
            self.clear();
            return None;
        }
        Some(old)
    }

    fn evict_oldest(&mut self) -> bool {
        let Some((_, key)) = self.recency.first().copied() else {
            // Fail closed on any inconsistent state.
            self.clear();
            return false;
        };
        if self.take(key).is_some() {
            true
        } else {
            self.clear();
            false
        }
    }

    pub(in super::super) fn advance(&mut self, now: Duration) {
        if self.last_now.is_some_and(|last| now < last) {
            // All prior elapsed-time observations belong to the old clock.
            self.clear();
        }
        self.last_now = Some(now);
        while let Some((seen, _)) = self.recency.first().copied() {
            match now.checked_sub(seen) {
                Some(age) if age < self.ttl => break,
                Some(_) => {
                    if !self.evict_oldest() {
                        break;
                    }
                }
                None => {
                    self.clear();
                    break;
                }
            }
        }
    }

    /// Not-due/disabled candidates must not consume retention capacity.
    pub(in super::super) fn forget(&mut self, source: &DiscoveredSource) {
        if let Some(key) = Key::from_source(source) {
            self.take(key);
        }
    }

    pub(in super::super) fn observe(
        &mut self,
        source: &DiscoveredSource,
        now: Duration,
    ) -> RetainedStatus {
        self.advance(now);
        let Some(key) = Key::from_source(source) else {
            return RetainedStatus::Unknown;
        };
        let previous = self.take(key);
        let (next, decision) = observe(previous, source, now);
        let status = match decision {
            QuietDecision::Waiting => RetainedStatus::Waiting,
            QuietDecision::ObservedQuiet => RetainedStatus::EligibleObserved,
            QuietDecision::ExistingTimestamp => RetainedStatus::ExistingTimestamp,
            QuietDecision::MissingRevision => RetainedStatus::MissingRevision,
            QuietDecision::InvalidWitness => RetainedStatus::Unknown,
        };
        let Some(next) = next else {
            // No revision observation is retained for these cases. The
            // existing timestamp/daily fallback policies remain separate.
            return status;
        };
        if self.capacity == 0 || self.ttl.is_zero() {
            return RetainedStatus::Unknown;
        }
        if self.observations.len() >= self.capacity && !self.evict_oldest() {
            return RetainedStatus::Unknown;
        }
        if !self.recency.insert((next.last_seen, key)) {
            self.clear();
            return RetainedStatus::Unknown;
        }
        self.observations.insert(key, next);
        status
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rag::{scope::IndexSource, source::SourceFingerprint};
    use std::path::PathBuf;

    fn at(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    fn candidate(owner: usize, registration: usize, digest: char) -> DiscoveredSource {
        DiscoveredSource {
            source: IndexSource {
                harness: "codex".into(),
                source: "fictional".into(),
            },
            fingerprint: Some(SourceFingerprint {
                digest: digest.to_string().repeat(64),
                last_changed_ms: 0,
            }),
            checkpoint_scope: format!("{owner:064x}"),
            source_scope: format!("{registration:064x}"),
            checkpoints: PathBuf::from("/fictional/not-read"),
            partial: false,
        }
    }

    fn invariant(retention: &Retention) {
        assert_eq!(retention.observations.len(), retention.recency.len());
        assert!(retention.observations.len() <= retention.capacity);
        for (key, observation) in &retention.observations {
            assert!(retention.recency.contains(&(observation.last_seen, *key)));
        }
    }

    #[test]
    fn interleaved_candidates_keep_independent_quiet_windows() {
        let mut retention = Retention::new();
        let a = candidate(1, 1, 'a');
        let b = candidate(2, 1, 'a');
        assert_eq!(retention.observe(&a, at(0)), RetainedStatus::Waiting);
        assert_eq!(retention.observe(&b, at(1)), RetainedStatus::Waiting);
        assert_eq!(
            retention.observe(&a, at(600)),
            RetainedStatus::EligibleObserved
        );
        assert_eq!(retention.observe(&b, at(600)), RetainedStatus::Waiting);
        assert_eq!(
            retention.observe(&b, at(601)),
            RetainedStatus::EligibleObserved
        );
        invariant(&retention);
    }

    #[test]
    fn exact_key_ties_evict_deterministically_without_inheriting_quiet() {
        let mut retention = Retention::with_limits(2, RETENTION_TTL);
        let a = candidate(1, 1, 'a');
        let b = candidate(2, 1, 'a');
        let c = candidate(3, 1, 'a');
        for source in [&b, &a, &c] {
            assert_eq!(retention.observe(source, at(0)), RetainedStatus::Waiting);
        }
        assert!(!retention
            .observations
            .contains_key(&Key::from_source(&a).unwrap()));
        assert!(retention
            .observations
            .contains_key(&Key::from_source(&b).unwrap()));
        assert_eq!(
            retention.observe(&b, at(600)),
            RetainedStatus::EligibleObserved
        );
        assert_eq!(retention.observe(&a, at(600)), RetainedStatus::Waiting);
        invariant(&retention);
    }

    #[test]
    fn exact_ttl_expiry_rewind_and_restart_clear_elapsed_evidence() {
        let mut retention = Retention::new();
        let a = candidate(1, 1, 'a');
        let b = candidate(2, 2, 'a');
        assert_eq!(retention.observe(&a, at(0)), RetainedStatus::Waiting);
        assert_eq!(
            retention.observe(&a, at(1799)),
            RetainedStatus::EligibleObserved
        );
        // TTL measures time since last seen, not first seen.
        assert_eq!(retention.observe(&a, at(3599)), RetainedStatus::Waiting);
        assert_eq!(retention.observe(&b, at(3600)), RetainedStatus::Waiting);
        assert_eq!(
            retention.observe(&a, at(4199)),
            RetainedStatus::EligibleObserved
        );
        assert_eq!(
            retention.observe(&b, at(4200)),
            RetainedStatus::EligibleObserved
        );
        assert_eq!(retention.observe(&a, at(4199)), RetainedStatus::Waiting);
        assert_eq!(retention.observe(&b, at(5000)), RetainedStatus::Waiting);
        assert_eq!(
            Retention::new().observe(&a, at(9000)),
            RetainedStatus::Waiting
        );
        invariant(&retention);
    }

    #[test]
    fn distinct_scope_and_changed_digest_cannot_reuse_elapsed_evidence() {
        let mut retention = Retention::new();
        let a = candidate(1, 1, 'a');
        let owner = candidate(2, 1, 'a');
        let generation_or_registration = candidate(1, 2, 'a');
        let changed = candidate(1, 1, 'b');
        assert_eq!(retention.observe(&a, at(0)), RetainedStatus::Waiting);
        assert_eq!(
            retention.observe(&a, at(600)),
            RetainedStatus::EligibleObserved
        );
        assert_eq!(retention.observe(&owner, at(600)), RetainedStatus::Waiting);
        assert_eq!(
            retention.observe(&generation_or_registration, at(600)),
            RetainedStatus::Waiting
        );
        assert_eq!(
            retention.observe(&changed, at(600)),
            RetainedStatus::Waiting
        );
        invariant(&retention);
    }

    #[test]
    fn missing_invalid_and_timestamp_cases_do_not_retain_or_claim_quiet() {
        let mut retention = Retention::new();
        let mut a = candidate(1, 1, 'a');
        assert_eq!(retention.observe(&a, at(0)), RetainedStatus::Waiting);
        a.fingerprint = None;
        assert_eq!(
            retention.observe(&a, at(600)),
            RetainedStatus::MissingRevision
        );
        assert!(retention.observations.is_empty());
        a = candidate(1, 1, 'a');
        assert_eq!(retention.observe(&a, at(700)), RetainedStatus::Waiting);
        a.fingerprint.as_mut().unwrap().last_changed_ms = 42;
        assert_eq!(
            retention.observe(&a, at(1400)),
            RetainedStatus::ExistingTimestamp
        );
        assert!(retention.observations.is_empty());
        a = candidate(1, 1, 'a');
        a.fingerprint.as_mut().unwrap().digest = "bad".into();
        assert_eq!(retention.observe(&a, at(1600)), RetainedStatus::Unknown);
        a.source_scope = "oversized".repeat(100);
        assert_eq!(retention.observe(&a, at(1601)), RetainedStatus::Unknown);
        assert!(retention.observations.is_empty());
        let mut disabled = Retention::with_limits(0, RETENTION_TTL);
        assert_eq!(
            disabled.observe(&candidate(1, 1, 'a'), at(0)),
            RetainedStatus::Unknown
        );
        invariant(&retention);
        invariant(&disabled);
    }

    #[test]
    fn hard_capacity_bounds_both_indexes_with_thousands_of_fictional_keys() {
        let mut retention = Retention::new();
        for n in 0..MAX_OBSERVATIONS + 8 {
            assert_eq!(
                retention.observe(&candidate(1, n, 'a'), at(0)),
                RetainedStatus::Waiting
            );
        }
        assert_eq!(retention.observations.len(), MAX_OBSERVATIONS);
        invariant(&retention);
        assert!(!retention
            .observations
            .contains_key(&Key::from_source(&candidate(1, 0, 'a')).unwrap()));
    }
}
