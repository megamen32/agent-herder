//! Resume frontier: which journal entries survive a resume or rerun.

use crate::journal::{journal_has_unconfirmed_effect, Journal, JournalValue};

fn encode_step_name(name: &str) -> String {
    let mut encoded = String::with_capacity(name.len());
    for byte in name.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b' ') {
            encoded.push(char::from(byte));
        } else {
            use std::fmt::Write as _;
            write!(encoded, "%{byte:02X}").expect("String write");
        }
    }
    encoded
}

pub fn resume_journal(journal: &Journal, source_changed: bool, rerun: &[String]) -> Journal {
    let rerun_step = |key: &str| {
        key.split('/').any(|part| {
            rerun.iter().any(|name| {
                let encoded_name = encode_step_name(name);
                part.strip_prefix("step:")
                    .is_some_and(|path| path.starts_with(&format!("{encoded_name}#")))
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
    if journal_has_unconfirmed_effect(journal) {
        return Err("workflow_resume_requires_reconciliation");
    }
    let has_receipts = journal
        .values()
        .any(|value| value.native_receipt().is_some());
    if (has_native_work || has_receipts) && (source_changed || !rerun.is_empty()) {
        // A changed source/step dependency can allocate a new execution key for
        // an already performed effect. An explicit new run is required instead.
        return Err("exec_idempotency_conflict");
    }
    if journal
        .values()
        .filter_map(JournalValue::native_receipt)
        .any(|receipt| {
            receipt
                .error
                .as_ref()
                .is_some_and(|error| error.code == "exec_reconcile_required")
        })
    {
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

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn ok(rev: u64, issued_rev: u64) -> JournalValue {
        JournalValue::Ok {
            ok: true,
            value: json!(1),
            rev,
            issued_rev,
        }
    }
    fn err(rev: u64) -> JournalValue {
        JournalValue::Err {
            ok: false,
            error: "x".into(),
            rev,
            issued_rev: 0,
        }
    }
    fn keys(journal: &Journal) -> Vec<&str> {
        journal.keys().map(String::as_str).collect()
    }

    #[test]
    fn step_name_encoding_preserves_legacy_names_and_separates_reserved_characters() {
        for name in ["letters123", "with-dash_under.score", "two words"] {
            assert_eq!(encode_step_name(name), name);
        }
        let encoded = ["a%b", "a/b", "a#b", "a@b"].map(encode_step_name);
        assert_eq!(encoded, ["a%25b", "a%2Fb", "a%23b", "a%40b"]);
        let unique: std::collections::HashSet<_> = encoded.iter().collect();
        assert_eq!(unique.len(), encoded.len());
        assert_eq!(encode_step_name("a%2Fb"), "a%252Fb");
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
    fn rerun_matches_encoded_names_without_colliding_with_literal_escape_text() {
        let journal = Journal::from([
            ("step:a%25b#1@-".into(), ok(0, 0)),
            ("step:a%2Fb#1@-".into(), ok(0, 0)),
            ("step:a%23b#1@-".into(), ok(0, 0)),
            ("step:a%40b#1@-".into(), ok(0, 0)),
            ("step:a%252Fb#1@-".into(), ok(0, 0)),
        ]);
        for (name, expected) in [
            ("a%b", "step:a%25b#1@-"),
            ("a/b", "step:a%2Fb#1@-"),
            ("a#b", "step:a%23b#1@-"),
            ("a@b", "step:a%40b#1@-"),
        ] {
            let resumed = resume_journal(&journal, false, &[name.into()]);
            assert!(!resumed.contains_key(expected), "{name}");
            assert_eq!(resumed.len(), journal.len() - 1, "{name}");
        }
        let slash = resume_journal(&journal, false, &["a/b".into()]);
        assert!(slash.contains_key("step:a%252Fb#1@-"));
    }

    #[test]
    fn source_change_keeps_only_completed_steps_and_children() {
        let journal = Journal::from([
            ("step:a#1".into(), ok(1, 0)),
            ("step:a#1/ask".into(), ok(2, 0)),
            ("loose".into(), ok(3, 0)),
        ]);
        assert_eq!(
            keys(&resume_journal(&journal, true, &[])),
            ["step:a#1", "step:a#1/ask"]
        );
    }

    #[test]
    fn native_resume_refuses_unconfirmed_effects_and_changes_with_receipts() {
        let unconfirmed = Journal::from([(
            "k".into(),
            JournalValue::Err {
                ok: false,
                error: crate::journal::UNCONFIRMED_EXTERNAL_EFFECT.into(),
                rev: 1,
                issued_rev: 0,
            },
        )]);
        assert_eq!(
            native_resume_journal(&unconfirmed, false, false, &[]),
            Err("workflow_resume_requires_reconciliation")
        );
        assert_eq!(
            native_resume_journal(&Journal::new(), true, true, &[]),
            Err("exec_idempotency_conflict")
        );
        let plain = Journal::from([("a".into(), ok(1, 0))]);
        assert_eq!(
            native_resume_journal(&plain, false, false, &[]).unwrap(),
            plain
        );
    }
}
