//! Metadata-only scheduling and fresh-witness binding. This can only defer
//! work; the ordinary SourcePermit remains the sole source read authority.
use super::{
    quiet_window::retention::{RetainedStatus, Retention},
    scope::DiscoveredSource,
    source::SourceFingerprint,
};
use std::time::Duration;

pub(super) const QUIET_WAIT: &str = "RAG source quiet period";
pub(super) const QUIET_UNKNOWN: &str = "RAG quiet observation unavailable";

#[derive(Debug, PartialEq, Eq)]
pub(super) enum CandidateDue {
    Current,
    Due,
    Waiting(&'static str),
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Schedule {
    Current,
    Waiting(&'static str),
    Ready(BackgroundGate),
}

/// Only a matching fresh fingerprint and scoped identity may proceed. This
/// is an additional wait condition, never a permit or a revision authority.
#[derive(Debug, PartialEq, Eq)]
pub(super) enum BackgroundGate {
    ExistingPolicy,
    ObservedQuiet {
        checkpoint_scope: String,
        source_scope: String,
        digest: String,
    },
}

pub(super) fn schedule(
    retention: &mut Retention,
    row: &DiscoveredSource,
    due: CandidateDue,
    now: Duration,
) -> Schedule {
    match due {
        CandidateDue::Current => {
            retention.forget(row);
            Schedule::Current
        }
        CandidateDue::Waiting(reason) => {
            retention.forget(row);
            Schedule::Waiting(reason)
        }
        CandidateDue::Due => match retention.observe(row, now) {
            RetainedStatus::Waiting => Schedule::Waiting(QUIET_WAIT),
            RetainedStatus::Unknown => Schedule::Waiting(QUIET_UNKNOWN),
            RetainedStatus::ExistingTimestamp | RetainedStatus::MissingRevision => {
                Schedule::Ready(BackgroundGate::ExistingPolicy)
            }
            RetainedStatus::EligibleObserved => {
                let Some(fp) = &row.fingerprint else {
                    return Schedule::Waiting(QUIET_UNKNOWN);
                };
                Schedule::Ready(BackgroundGate::ObservedQuiet {
                    checkpoint_scope: row.checkpoint_scope.clone(),
                    source_scope: row.source_scope.clone(),
                    digest: fp.digest.clone(),
                })
            }
        },
    }
}

impl BackgroundGate {
    pub(super) fn verify_fresh(
        &self,
        checkpoint: &str,
        scope: &str,
        fingerprint: Option<&SourceFingerprint>,
    ) -> Result<(), &'static str> {
        match (self, fingerprint) {
            (Self::ExistingPolicy, None) => Ok(()),
            (Self::ExistingPolicy, Some(fp)) if fp.last_changed_ms > 0 => Ok(()),
            (
                Self::ObservedQuiet {
                    checkpoint_scope,
                    source_scope,
                    digest,
                },
                Some(fp),
            ) if checkpoint_scope == checkpoint
                && source_scope == scope
                && digest == &fp.digest
                && fp.last_changed_ms == 0 =>
            {
                Ok(())
            }
            // Discovery is stale or no opaque revision was observed. Do not
            // open a body under a different fresh revision, even if due.
            _ => Err(QUIET_WAIT),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rag::{scope::IndexSource, source::SourceFingerprint};
    use std::path::PathBuf;

    fn row(digest: char, timestamp: i64) -> DiscoveredSource {
        DiscoveredSource {
            source: IndexSource {
                harness: "codex".into(),
                source: "fictional".into(),
            },
            fingerprint: Some(SourceFingerprint {
                digest: digest.to_string().repeat(64),
                last_changed_ms: timestamp,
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
    fn due_opaque_waits_and_only_exact_fresh_witness_may_proceed() {
        let mut retention = Retention::new();
        let source = row('a', 0);
        assert_eq!(
            schedule(&mut retention, &source, CandidateDue::Due, at(0)),
            Schedule::Waiting(QUIET_WAIT)
        );
        assert_eq!(
            schedule(&mut retention, &source, CandidateDue::Due, at(599)),
            Schedule::Waiting(QUIET_WAIT)
        );
        let Schedule::Ready(gate) = schedule(&mut retention, &source, CandidateDue::Due, at(600))
        else {
            panic!("observed quiet expected");
        };
        assert_eq!(
            gate.verify_fresh(
                &source.checkpoint_scope,
                &source.source_scope,
                source.fingerprint.as_ref()
            ),
            Ok(())
        );
        assert_eq!(
            gate.verify_fresh(
                &source.checkpoint_scope,
                &source.source_scope,
                row('b', 0).fingerprint.as_ref()
            ),
            Err(QUIET_WAIT)
        );
        assert_eq!(
            gate.verify_fresh("wrong", &source.source_scope, source.fingerprint.as_ref()),
            Err(QUIET_WAIT)
        );
        assert_eq!(
            gate.verify_fresh(
                &source.checkpoint_scope,
                "wrong",
                source.fingerprint.as_ref()
            ),
            Err(QUIET_WAIT)
        );
        assert_eq!(
            gate.verify_fresh(&source.checkpoint_scope, &source.source_scope, None),
            Err(QUIET_WAIT)
        );
    }

    #[test]
    fn current_waiting_and_existing_policies_are_distinct() {
        let mut retention = Retention::new();
        let mut source = row('a', 0);
        assert_eq!(
            schedule(&mut retention, &source, CandidateDue::Due, at(0)),
            Schedule::Waiting(QUIET_WAIT)
        );
        assert_eq!(
            schedule(&mut retention, &source, CandidateDue::Current, at(600)),
            Schedule::Current
        );
        assert_eq!(
            schedule(&mut retention, &source, CandidateDue::Due, at(601)),
            Schedule::Waiting(QUIET_WAIT)
        );
        assert_eq!(
            schedule(
                &mut retention,
                &source,
                CandidateDue::Waiting("receipt unavailable"),
                at(900)
            ),
            Schedule::Waiting("receipt unavailable")
        );
        source.fingerprint = None;
        assert_eq!(
            schedule(&mut retention, &source, CandidateDue::Due, at(1000)),
            Schedule::Ready(BackgroundGate::ExistingPolicy)
        );
        let actual = row('b', 123);
        assert_eq!(
            schedule(&mut retention, &actual, CandidateDue::Due, at(1000)),
            Schedule::Ready(BackgroundGate::ExistingPolicy)
        );
        assert_eq!(
            BackgroundGate::ExistingPolicy.verify_fresh("", "", None),
            Ok(())
        );
        assert_eq!(
            BackgroundGate::ExistingPolicy.verify_fresh("", "", actual.fingerprint.as_ref()),
            Ok(())
        );
        assert_eq!(
            BackgroundGate::ExistingPolicy.verify_fresh("", "", row('a', 0).fingerprint.as_ref()),
            Err(QUIET_WAIT)
        );
        let mut invalid = row('a', 0);
        invalid.source_scope = "bad".into();
        assert_eq!(
            schedule(&mut retention, &invalid, CandidateDue::Due, at(2000)),
            Schedule::Waiting(QUIET_UNKNOWN)
        );
    }
}
