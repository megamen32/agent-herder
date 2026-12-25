//! Resume frontier: which journal entries survive a resume or rerun.

use crate::journal::{Journal, JournalValue, journal_has_unconfirmed_effect};
use crate::step_key::StepKeyCodec;

pub fn resume_journal(journal: &Journal, source_changed: bool, rerun: &[String]) -> Journal {
    resume_journal_with_codec(journal, source_changed, rerun, StepKeyCodec::Legacy)
}

/// The codec is the immutable one recorded at the run's admission.
pub fn resume_journal_with_codec(
    journal: &Journal, source_changed: bool, rerun: &[String], codec: StepKeyCodec,
) -> Journal {
    let names: Vec<_> = rerun.iter().map(|name| codec.name_segment(name)).collect();
    let rerun_step = |key: &str| {
        key.split('/').any(|part| {
            names.iter().any(|name| {
                part.strip_prefix("step:")
                    .is_some_and(|path| path.starts_with(&format!("{name}#")))
            })
        })
    };
    let rerun_revision = journal
        .iter()
        .filter(|(key, _)| rerun_step(key))
        .map(|(_, value)| value.revision())
        .filter(|revision| *revision > 0)
        .min();
    let completed_steps: Vec<&str> = journal
        .iter()
        .filter(|(key, value)| key.starts_with("step:") && !key.contains('/') && value.is_ok())
        .filter(|(key, _)| !rerun_step(key))
        .map(|(key, _)| key.as_str())
        .collect();
    if source_changed {
        return journal
            .iter()
            .filter(|(key, value)| {
                value.is_ok()
                    && rerun_revision.is_none_or(|revision| value.revision() < revision)
                    && (completed_steps.contains(&key.as_str())
                        || completed_steps.iter().any(|step| {
                            key.strip_prefix(*step)
                                .is_some_and(|tail| tail.starts_with('/'))
                        }))
            })
            .map(|(key, value)| (key.clone(), value.clone()))
            .collect();
    }
    let error_revisions: Vec<u64> = journal
        .values()
        .filter(|value| !value.is_ok())
        .map(JournalValue::revision)
        .filter(|revision| *revision > 0)
        .collect();
    let legacy_error_position = error_revisions
        .is_empty()
        .then(|| {
            journal
                .iter()
                .filter(|(_, value)| !value.is_ok())
                .filter_map(|(key, _)| key.split(':').next()?.parse::<u64>().ok())
                .min()
        })
        .flatten();
    journal
        .iter()
        .filter(|(key, value)| {
            value.is_ok()
                && !rerun_step(key)
                && rerun_revision.is_none_or(|revision| value.revision() < revision)
                && !error_revisions
                    .iter()
                    .any(|rev| value.issued_revision() >= *rev)
                && !legacy_error_position.is_some_and(|failed| {
                    key.split(':')
                        .next()
                        .and_then(|position| position.parse::<u64>().ok())
                        .is_some_and(|position| position >= failed)
                })
        })
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect()
}
pub fn native_resume_journal(
    journal: &Journal,
    has_native_work: bool,
    source_changed: bool,
    rerun: &[String],
) -> Result<Journal, &'static str> {
    native_resume_journal_with_codec(journal, has_native_work, source_changed, rerun, StepKeyCodec::Legacy)
}

/// Versioned resume preserves the existing native/reconciliation barriers.
pub fn native_resume_journal_with_codec(
    journal: &Journal, has_native_work: bool, source_changed: bool, rerun: &[String], codec: StepKeyCodec,
) -> Result<Journal, &'static str> {
    if journal_has_unconfirmed_effect(journal) {
        return Err("workflow_resume_requires_reconciliation");
    }
    let has_receipts = journal.values().any(|value| value.native_receipt().is_some());
    if (has_native_work || has_receipts) && (source_changed || !rerun.is_empty()) {
        // A changed source/step dependency can allocate a new execution key for
        // an already performed effect. An explicit new run is required instead.
        return Err("exec_idempotency_conflict");
    }
    if journal.values().filter_map(JournalValue::native_receipt).any(|receipt| {
        receipt.error.as_ref().is_some_and(|error| error.code == "exec_reconcile_required")
    }) {
        return Err("exec_reconcile_required");
    }
    if has_native_work || has_receipts {
        // A caught error may have selected a dependency, branch or named step
        // key. Recomputing even a non-native prerequisite can allocate a fresh
        // native identity. Preserve every recorded causal decision, including
        // errors; arbitrary guest control flow has no smaller proven frontier.
        return Ok(journal.clone());
    }
    Ok(resume_journal_with_codec(journal, source_changed, rerun, codec))
}


#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ok(rev: u64, issued_rev: u64) -> JournalValue {
        JournalValue::Ok { ok: true, value: json!(1), rev, issued_rev }
    }
    fn err(rev: u64) -> JournalValue {
        JournalValue::Err { ok: false, error: "x".into(), rev, issued_rev: 0 }
    }
    fn keys(journal: &Journal) -> Vec<&str> {
        journal.keys().map(String::as_str).collect()
    }

    #[test]
    fn resume_drops_results_issued_after_an_error() {
        let journal = Journal::from([
            ("a".into(), ok(1, 0)),
            ("b".into(), err(2)),
            ("c".into(), ok(3, 2)),
        ]);
        assert_eq!(keys(&resume_journal(&journal, false, &[])), ["a"]);
    }

    #[test]
    fn rerun_step_drops_it_and_later_entries() {
        let journal = Journal::from([
            ("step:one#1".into(), ok(1, 0)),
            ("step:two#1".into(), ok(2, 0)),
        ]);
        let resumed = resume_journal(&journal, false, &["two".into()]);
        assert_eq!(keys(&resumed), ["step:one#1"]);
    }

    #[test]
    fn source_change_keeps_only_completed_steps_and_children() {
        let journal = Journal::from([
            ("step:a#1".into(), ok(1, 0)),
            ("step:a#1/ask".into(), ok(2, 0)),
            ("loose".into(), ok(3, 0)),
        ]);
        assert_eq!(keys(&resume_journal(&journal, true, &[])), ["step:a#1", "step:a#1/ask"]);
    }

    #[test]
    fn encoded_rerun_name_matches_only_its_segment() {
        let journal = Journal::from([
            ("step:outer%231%40-%2Fstep%3Ainner#1@-".into(), ok(0, 0)),
            ("step:outer%231%40-%2Fstep%3Ainner#1@-/0:now".into(), ok(0, 0)),
            ("step:outer#1@-/step:inner#1@-".into(), ok(0, 0)),
            ("step:other#1@-".into(), ok(0, 0)),
        ]);
        let flat = resume_journal_with_codec(&journal, false, &["outer#1@-/step:inner".into()], StepKeyCodec::PercentEncodedV1);
        assert_eq!(keys(&flat), ["step:other#1@-", "step:outer#1@-/step:inner#1@-"]);
        let nested = resume_journal_with_codec(&journal, false, &["inner".into()], StepKeyCodec::PercentEncodedV1);
        assert_eq!(keys(&nested), ["step:other#1@-", "step:outer%231%40-%2Fstep%3Ainner#1@-",
            "step:outer%231%40-%2Fstep%3Ainner#1@-/0:now"]);
    }

    #[test]
    fn encoded_resume_keeps_the_native_effect_barrier() {
        let codec = StepKeyCodec::PercentEncodedV1;
        let unresolved = Journal::from([("step:a%2Fb#1@-/0:now".into(),
            JournalValue::Err { ok:false, error:crate::journal::UNCONFIRMED_EXTERNAL_EFFECT.into(), rev:1, issued_rev:0 })]);
        assert_eq!(native_resume_journal_with_codec(&unresolved, false, false, &[], codec),
            Err("workflow_resume_requires_reconciliation"));
        assert_eq!(native_resume_journal_with_codec(&Journal::new(), true, false, &["a/b".into()], codec),
            Err("exec_idempotency_conflict"));
    }

    #[test]
    fn native_resume_refuses_unconfirmed_effects_and_changes_with_receipts() {
        let unconfirmed = Journal::from([(
            "k".into(),
            JournalValue::Err { ok: false, error: crate::journal::UNCONFIRMED_EXTERNAL_EFFECT.into(), rev: 1, issued_rev: 0 },
        )]);
        assert_eq!(
            native_resume_journal(&unconfirmed, false, false, &[]),
            Err("workflow_resume_requires_reconciliation")
        );
        assert_eq!(native_resume_journal(&Journal::new(), true, true, &[]), Err("exec_idempotency_conflict"));
        let plain = Journal::from([("a".into(), ok(1, 0))]);
        assert_eq!(native_resume_journal(&plain, false, false, &[]).unwrap(), plain);
    }
}
