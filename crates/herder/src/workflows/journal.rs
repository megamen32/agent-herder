use super::*;
#[cfg(test)]
#[path = "journal_tests.rs"]
mod tests;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum JournalValue {
    Sequenced { settlement: JournalSettlement },
    Exec {
        native_exec: ExecJournal,
        #[serde(default)]
        rev: u64,
        #[serde(default)]
        issued_rev: u64,
    },
    Ok {
        ok: bool,
        value: Value,
        #[serde(default)]
        rev: u64,
        #[serde(default)]
        issued_rev: u64,
    },
    Err {
        ok: bool,
        error: String,
        #[serde(default)]
        rev: u64,
        #[serde(default)]
        issued_rev: u64,
    },
}

impl JournalValue {
    pub(super) fn revision(&self) -> u64 {
        match self {
            Self::Ok { rev, .. } | Self::Err { rev, .. } | Self::Exec { rev, .. } => *rev,
            Self::Sequenced { settlement } => settlement.result.revision(),
        }
    }

    pub(super) fn issued_revision(&self) -> u64 {
        match self {
            Self::Ok { issued_rev, .. } | Self::Err { issued_rev, .. } | Self::Exec { issued_rev, .. } => *issued_rev,
            Self::Sequenced { settlement } => settlement.result.issued_revision(),
        }
    }

    pub(super) fn is_ok(&self) -> bool {
        match self {
            Self::Sequenced { settlement } => settlement.result.is_ok(),
            Self::Exec { native_exec, .. } => native_exec.error.is_none(),
            Self::Ok { .. } => true,
            Self::Err { .. } => false,
        }
    }

    pub(super) fn native_receipt(&self) -> Option<&ExecJournal> {
        match self {
            Self::Sequenced { settlement } => settlement.result.native_receipt(),
            Self::Exec { native_exec, .. } => Some(native_exec),
            _ => None,
        }
    }
}

/// A durable completion order for runs admitted with native execution enabled.
/// Legacy journals keep their original representation and replay semantics.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JournalSettlement {
    pub(super) order: u64,
    pub(super) result: Box<JournalValue>,
}

pub(super) fn sequence_journal(journal: &mut Journal) {
    let mut next = journal
        .values()
        .filter_map(|value| match value {
            JournalValue::Sequenced { settlement } => Some(settlement.order),
            _ => None,
        })
        .max()
        .map_or(0, |order| order.saturating_add(1));
    for value in journal.values_mut() {
        if !matches!(value, JournalValue::Sequenced { .. }) {
            *value = JournalValue::Sequenced {
                settlement: JournalSettlement {
                    order: next,
                    result: Box::new(value.clone()),
                },
            };
            next = next.saturating_add(1);
        }
    }
}

pub(super) fn journal_response(
    answer: &JournalValue,
    args: &Value,
    native_loader: Option<&native_exec::ReplayLoader>,
) -> Value {
    match answer {
        JournalValue::Sequenced { settlement } => {
            let mut response = journal_response(&settlement.result, args, native_loader);
            response["ordered"] = json!(true);
            response["resolutionOrder"] = json!(settlement.order);
            response
        }
        JournalValue::Exec { native_exec: saved, .. } => {
            let loaded = if should_read_receipt(saved, args) {
                native_loader.map(|loader| loader(saved))
            } else { None };
            let transient = apply_loaded_receipt(saved, loaded);
            transient.guest_response(args)
        }
        JournalValue::Ok { value, .. } => json!({"done": true, "ok": true, "value": value}),
        JournalValue::Err { error, .. } => json!({"done": true, "ok": false, "error": error}),
    }
}
fn should_read_receipt(saved: &ExecJournal, args: &Value) -> bool {
    saved.options_hash == native_exec::options_hash(args) && saved.prepared.is_some()
}
fn apply_loaded_receipt(saved: &ExecJournal, loaded: Option<Result<Value, native_exec::ExecError>>) -> ExecJournal {
    let mut transient = saved.clone();
    match loaded {
        Some(Ok(value)) => { transient.value = Some(value); transient.error = None; }
        Some(Err(error)) => { transient.value = None; transient.error = Some(error); }
        None => {}
    }
    transient
}

pub(super) fn journal_revision(journal: &Journal) -> u64 {
    journal
        .values()
        .map(JournalValue::revision)
        .max()
        .unwrap_or(0)
}

pub(super) fn stamp_journal(journal: &mut Journal, call: &PendingCall, value: JournalValue) {
    let rev = journal_revision(journal).saturating_add(1);
    let value = match value {
        JournalValue::Ok { ok, value, .. } => JournalValue::Ok {
            ok,
            value,
            rev,
            issued_rev: call.issued_rev,
        },
        JournalValue::Err { ok, error, .. } => JournalValue::Err {
            ok,
            error,
            rev,
            issued_rev: call.issued_rev,
        },
        JournalValue::Exec { native_exec, .. } => JournalValue::Exec {
            native_exec,
            rev,
            issued_rev: call.issued_rev,
        },
        JournalValue::Sequenced { settlement } => JournalValue::Sequenced { settlement },
    };
    journal.insert(call.key.clone(), value);
}

