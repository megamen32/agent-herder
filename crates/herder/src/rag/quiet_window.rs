//! Monotonic quiet-window observation for an opaque word-index revision
//! without a real change timestamp. No source body, checkpoint or permit.
use super::{indexing::STABLE_MS, scope::DiscoveredSource};
use std::time::Duration;

#[path = "quiet_retention.rs"]
pub(super) mod retention;

/// One previously observed candidate only; the future caller owns its
/// retention budget. No map, global state, filesystem or durable assumption.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Observation {
    checkpoint_scope: String,
    source_scope: String,
    digest: String,
    first_seen: Duration,
    last_seen: Duration,
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum QuietDecision {
    Waiting,
    ObservedQuiet,
    // Preserve the existing actual-timestamp and missing-revision policies.
    ExistingTimestamp,
    MissingRevision,
    InvalidWitness,
}

fn valid_digest(value: &str) -> bool {
    value.len() == 64 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Only an already scoped, discovered candidate can be observed. A caller
/// may apply this as an additional scheduler predicate after the ordinary
/// due/receipt decision. ObservedQuiet is NOT authorization, a fresh
/// revision check, or a claim that the source has been indexed.
pub(super) fn observe(
    previous: Option<Observation>,
    source: &DiscoveredSource,
    now: Duration,
) -> (Option<Observation>, QuietDecision) {
    let Some(fp) = &source.fingerprint else {
        return (None, QuietDecision::MissingRevision);
    };
    if fp.last_changed_ms < 0
        || !valid_digest(&fp.digest)
        || !valid_digest(&source.checkpoint_scope)
        || !valid_digest(&source.source_scope)
    {
        return (None, QuietDecision::InvalidWitness);
    }
    // Zero is the current word-index witness's explicit lack of a clock.
    // Do not reinterpret it as evidence that the revision is old.
    if fp.last_changed_ms > 0 {
        return (None, QuietDecision::ExistingTimestamp);
    }
    let mut observation = match previous {
        Some(old)
            if old.checkpoint_scope == source.checkpoint_scope
                && old.source_scope == source.source_scope
                && old.digest == fp.digest
                && now >= old.last_seen =>
        {
            old
        }
        _ => Observation {
            checkpoint_scope: source.checkpoint_scope.clone(),
            source_scope: source.source_scope.clone(),
            digest: fp.digest.clone(),
            first_seen: now,
            last_seen: now,
        },
    };
    observation.last_seen = now;
    let quiet = now
        .checked_sub(observation.first_seen)
        .is_some_and(|age| age >= Duration::from_millis(STABLE_MS as u64));
    let decision = if quiet {
        QuietDecision::ObservedQuiet
    } else {
        QuietDecision::Waiting
    };
    (Some(observation), decision)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rag::{scope::IndexSource, source::SourceFingerprint};
    use std::path::PathBuf;

    fn candidate(digest: char) -> DiscoveredSource {
        DiscoveredSource {
            source: IndexSource {
                harness: "codex".into(),
                source: "fictional".into(),
            },
            fingerprint: Some(SourceFingerprint {
                digest: digest.to_string().repeat(64),
                last_changed_ms: 0,
            }),
            checkpoint_scope: "1".repeat(64),
            source_scope: "2".repeat(64),
            checkpoints: PathBuf::from("/fictional/not-read"),
            partial: false,
        }
    }

    fn at(seconds: u64) -> Duration {
        Duration::from_secs(seconds)
    }

    #[test]
    fn opaque_revision_waits_exactly_ten_minutes_after_observation() {
        let source = candidate('a');
        let (old, first) = observe(None, &source, at(1));
        assert_eq!(first, QuietDecision::Waiting);
        let (old, near) = observe(old, &source, at(600));
        assert_eq!(near, QuietDecision::Waiting);
        let (old, just_before) = observe(old, &source, Duration::from_millis(600_999));
        assert_eq!(just_before, QuietDecision::Waiting);
        let (old, boundary) = observe(old, &source, Duration::from_millis(601_000));
        assert_eq!(boundary, QuietDecision::ObservedQuiet);
        let (_, after) = observe(old, &source, Duration::from_millis(601_001));
        assert_eq!(after, QuietDecision::ObservedQuiet);
    }

    #[test]
    fn changed_revision_or_identity_never_inherits_a_quiet_window() {
        let source = candidate('a');
        let (old, _) = observe(None, &source, at(1));
        let changed = candidate('b');
        let (old, decision) = observe(old, &changed, at(700));
        assert_eq!(decision, QuietDecision::Waiting);
        let (old, decision) = observe(old, &changed, at(1300));
        assert_eq!(decision, QuietDecision::ObservedQuiet);
        let mut other_owner = changed;
        other_owner.checkpoint_scope = "3".repeat(64);
        let (old, decision) = observe(old, &other_owner, at(1400));
        assert_eq!(decision, QuietDecision::Waiting);
        other_owner.source_scope = "4".repeat(64);
        let (_, decision) = observe(old, &other_owner, at(2100));
        assert_eq!(decision, QuietDecision::Waiting);
    }

    #[test]
    fn rewind_restart_missing_and_invalid_witnesses_do_not_claim_quiet() {
        let mut source = candidate('a');
        let (old, _) = observe(None, &source, at(10));
        let (old, _) = observe(old, &source, at(700));
        let (old, rewind) = observe(old, &source, at(699));
        assert_eq!(rewind, QuietDecision::Waiting);
        assert_eq!(observe(None, &source, at(5000)).1, QuietDecision::Waiting);
        source.fingerprint = None;
        assert_eq!(
            observe(old, &source, at(2000)),
            (None, QuietDecision::MissingRevision)
        );
        let mut source = candidate('a');
        source.fingerprint.as_mut().unwrap().last_changed_ms = 42;
        assert_eq!(
            observe(None, &source, at(2000)),
            (None, QuietDecision::ExistingTimestamp)
        );
        source.fingerprint.as_mut().unwrap().last_changed_ms = -1;
        assert_eq!(
            observe(None, &source, at(2000)),
            (None, QuietDecision::InvalidWitness)
        );
        source.fingerprint.as_mut().unwrap().last_changed_ms = 0;
        source.source_scope = "invalid".into();
        assert_eq!(
            observe(None, &source, at(2000)),
            (None, QuietDecision::InvalidWitness)
        );
    }
}
