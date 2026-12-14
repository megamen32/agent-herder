use super::*;

pub fn resume_journal(journal: &Journal, source_changed: bool, rerun: &[String]) -> Journal {
    let rerun_step = |key: &str| {
        key.split('/').any(|part| {
            rerun.iter().any(|name| {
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
pub(super) fn native_resume_journal(
    journal: &Journal,
    has_native_work: bool,
    source_changed: bool,
    rerun: &[String],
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
    Ok(resume_journal(journal, source_changed, rerun))
}

