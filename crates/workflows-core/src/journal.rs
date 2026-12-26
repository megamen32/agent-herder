//! Durable workflow journal: values, settlement ordering and guest replay responses.

use crate::exec_receipt::{ExecError, ExecJournal, options_hash};
use crate::model::PendingCall;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::BTreeMap;

/// Error text of a journal entry whose external effect has an unknown outcome.
pub const UNCONFIRMED_EXTERNAL_EFFECT: &str =
    "workflow_effect_unconfirmed: external call requires reconciliation after interrupted receipt";

pub fn unconfirmed_external_effect(value: &JournalValue) -> bool {
    match value {
        JournalValue::Sequenced { settlement } => unconfirmed_external_effect(&settlement.result),
        JournalValue::Err { error, .. } => error == UNCONFIRMED_EXTERNAL_EFFECT,
        _ => false,
    }
}

pub fn journal_has_unconfirmed_effect(journal: &Journal) -> bool {
    journal.values().any(unconfirmed_external_effect)
}

pub type Journal = BTreeMap<String, JournalValue>;

/// Combine a continuation's answers with its authoritative saved journal.
/// A first claim has no snapshot yet; a later claim keeps persisted receipts.
pub fn prepare_claimed_journal(snapshot: Option<&Value>, mut incoming: Journal) -> Result<Journal, &'static str> {
    if let Some(snapshot) = snapshot {
        let mut stored = serde_json::from_value::<Journal>(snapshot["journal"].clone())
            .map_err(|_| "workflow_journal_invalid")?;
        let pending: Vec<PendingCall> =
            serde_json::from_value(snapshot["pending"].clone()).unwrap_or_default();
        for call in pending {
            if !stored.contains_key(&call.key)
                && let Some(value) = incoming.get(&call.key).cloned()
            {
                stamp_journal(&mut stored, &call, value);
            }
        }
        incoming = stored;
    }
    Ok(incoming)
}

/// The bounded result of a saved execution receipt, as the host observed it.
pub type LoadedReceipt = Result<Value, ExecError>;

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
    // Ahead of Ok with an Ok-shaped envelope (ok + value): a binary rolled back
    // before this variant reads the record as Ok { value: null } instead of
    // failing the whole journal, and this decoder prefers the marker over Ok.
    Undefined {
        undefined: bool,
        #[serde(default)]
        ok: bool,
        #[serde(default)]
        value: Value,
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
    pub fn revision(&self) -> u64 {
        match self {
            Self::Ok { rev, .. } | Self::Undefined { rev, .. } | Self::Err { rev, .. } | Self::Exec { rev, .. } => *rev,
            Self::Sequenced { settlement } => settlement.result.revision(),
        }
    }

    pub fn issued_revision(&self) -> u64 {
        match self {
            Self::Ok { issued_rev, .. } | Self::Undefined { issued_rev, .. } | Self::Err { issued_rev, .. } | Self::Exec { issued_rev, .. } => *issued_rev,
            Self::Sequenced { settlement } => settlement.result.issued_revision(),
        }
    }

    pub fn is_ok(&self) -> bool {
        match self {
            Self::Sequenced { settlement } => settlement.result.is_ok(),
            Self::Exec { native_exec, .. } => native_exec.error.is_none(),
            Self::Ok { .. } | Self::Undefined { .. } => true,
            Self::Err { .. } => false,
        }
    }

    pub fn native_receipt(&self) -> Option<&ExecJournal> {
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
    pub order: u64,
    pub result: Box<JournalValue>,
}

pub fn sequence_journal(journal: &mut Journal) {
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

/// The receipt the host must read before this entry can answer the guest.
/// Pure: the read itself is the host's effect.
pub fn receipt_to_read<'a>(answer: &'a JournalValue, args: &Value) -> Option<&'a ExecJournal> {
    match answer {
        JournalValue::Sequenced { settlement } => receipt_to_read(&settlement.result, args),
        JournalValue::Exec { native_exec: saved, .. } if should_read_receipt(saved, args) => Some(saved),
        _ => None,
    }
}

/// Legacy entries with no marker retain their JSON null fallback.
pub fn step_journal_value(args: &Value) -> JournalValue {
    if args["undefined"] == true {
        JournalValue::Undefined { undefined: true, ok: true, value: Value::Null, rev: 0, issued_rev: 0 }
    } else {
        JournalValue::Ok { ok: true, value: args.get("value").cloned().unwrap_or(Value::Null), rev: 0, issued_rev: 0 }
    }
}

/// Builds the guest response from a saved journal entry.
pub fn journal_response(answer: &JournalValue, args: &Value, loaded: Option<&LoadedReceipt>) -> Value {
    match answer {
        JournalValue::Sequenced { settlement } => {
            let mut response = journal_response(&settlement.result, args, loaded);
            response["ordered"] = json!(true);
            response["resolutionOrder"] = json!(settlement.order);
            response
        }
        JournalValue::Exec { native_exec: saved, .. } => {
            let loaded = should_read_receipt(saved, args).then_some(loaded).flatten();
            apply_loaded_receipt(saved, loaded.cloned()).guest_response(args)
        }
        JournalValue::Ok { value, .. } => json!({"done": true, "ok": true, "value": value}),
        JournalValue::Undefined { .. } => json!({"done": true, "ok": true, "undefined": true}),
        JournalValue::Err { error, .. } => json!({"done": true, "ok": false, "error": error}),
    }
}
pub fn should_read_receipt(saved: &ExecJournal, args: &Value) -> bool {
    saved.options_hash == options_hash(args) && saved.prepared.is_some()
}
pub fn apply_loaded_receipt(saved: &ExecJournal, loaded: Option<Result<Value, ExecError>>) -> ExecJournal {
    let mut transient = saved.clone();
    match loaded {
        Some(Ok(value)) => { transient.value = Some(value); transient.error = None; }
        Some(Err(error)) => { transient.value = None; transient.error = Some(error); }
        None => {}
    }
    transient
}

pub fn journal_revision(journal: &Journal) -> u64 {
    journal
        .values()
        .map(JournalValue::revision)
        .max()
        .unwrap_or(0)
}

pub fn stamp_journal(journal: &mut Journal, call: &PendingCall, value: JournalValue) {
    let rev = journal_revision(journal).saturating_add(1);
    let value = match value {
        JournalValue::Ok { ok, value, .. } => JournalValue::Ok {
            ok,
            value,
            rev,
            issued_rev: call.issued_rev,
        },
        JournalValue::Undefined { undefined, ok, value, .. } => JournalValue::Undefined {
            undefined,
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


#[cfg(test)]
mod tests {
    use super::*;
    use crate::exec_receipt::PreparedExec;

    #[test]
    fn undefined_step_journal_entries_round_trip_as_success() {
        let saved = step_journal_value(&json!({"undefined": true}));
        let persisted = serde_json::to_value(&saved).unwrap();
        let loaded: JournalValue = serde_json::from_value(persisted).unwrap();
        assert!(loaded.is_ok());
        assert_eq!(journal_response(&loaded, &Value::Null, None), json!({"done": true, "ok": true, "undefined": true}));
        let mut journal = Journal::from([("step:empty#1@-".into(), loaded)]);
        sequence_journal(&mut journal);
        let persisted = serde_json::to_value(&journal).unwrap();
        let restored: Journal = serde_json::from_value(persisted).unwrap();
        assert_eq!(journal_response(&restored["step:empty#1@-"], &Value::Null, None),
            json!({"done": true, "ok": true, "undefined": true, "ordered": true, "resolutionOrder": 0}));
    }

    #[test]
    fn undefined_marker_survives_rollback_as_an_ok_envelope() {
        let saved = step_journal_value(&json!({"undefined": true}));
        let persisted = serde_json::to_value(&saved).unwrap();
        assert_eq!(persisted["ok"], json!(true), "a rolled-back binary only knows Ok: the envelope must carry ok");
        assert_eq!(persisted["value"], Value::Null, "a rolled-back binary only knows Ok: the envelope must carry value");
        let reloaded: JournalValue = serde_json::from_value(persisted).unwrap();
        assert_eq!(reloaded, saved, "the undefined marker must win over the Ok envelope");
        assert_eq!(journal_response(&reloaded, &Value::Null, None), json!({"done": true, "ok": true, "undefined": true}));
        let bare: JournalValue = serde_json::from_value(json!({"undefined": true, "rev": 1, "issued_rev": 0})).unwrap();
        assert!(matches!(bare, JournalValue::Undefined { undefined: true, .. }));
    }

    #[test]
    fn legacy_null_journal_entries_keep_their_existing_replay_value() {
        let legacy: JournalValue = serde_json::from_value(json!({"ok": true, "value": null})).unwrap();
        assert_eq!(journal_response(&legacy, &Value::Null, None), json!({"done": true, "ok": true, "value": null}));
    }

    #[test]
    fn claim_rejects_unreadable_saved_journal_instead_of_replacing_it() {
        let incoming = Journal::new();
        for snapshot in [
            json!({"journal": {"valid":{"ok":true,"value":null},"unreadable":false}}),
            json!({"journal":null}),
            json!({"pending":[]}),
        ] {
            let before = snapshot.clone();
            assert!(prepare_claimed_journal(Some(&snapshot), incoming.clone()).is_err());
            assert_eq!(snapshot, before);
        }
    }

    #[test]
    fn claim_preserves_first_claim_and_existing_receipts() {
        let old: Journal = serde_json::from_value(json!({
            "valid":{"ok":true,"value":null}
        })).unwrap();
        let first = prepare_claimed_journal(None, old.clone()).unwrap();
        assert_eq!(first, old);
        let saved = json!({"journal":old,"pending":[]});
        let replacement = serde_json::from_value(json!({"valid":{"ok":true,"value":42}})).unwrap();
        assert_eq!(prepare_claimed_journal(Some(&saved), replacement).unwrap(), old);
        let pending = json!({"journal":old,"pending":[{"key":"next","kind":"step","args":{},"issued_rev":1}]});
        let more = serde_json::from_value(json!({
            "valid":{"ok":true,"value":42},
            "next":{"ok":true,"value":"settled"},
            "unrelated":{"ok":true,"value":"unclaimed"}
        })).unwrap();
        let merged = prepare_claimed_journal(Some(&pending), more).unwrap();
        assert_eq!(merged["valid"], old["valid"]);
        assert_eq!(merged["next"].issued_revision(), 1);
        assert!(!merged.contains_key("unrelated"));
        let empty = json!({"journal":{},"pending":[]});
        assert!(prepare_claimed_journal(Some(&empty), old).unwrap().is_empty());
    }

    #[test]
    fn durable_variants_round_trip_and_sequence() {
        let receipt = ExecJournal::failed("hash".into(), ExecError::new("denied", "no"));
        let values = [
            JournalValue::Ok { ok: true, value: json!(42), rev: 1, issued_rev: 0 },
            JournalValue::Err { ok: false, error: "failure".into(), rev: 2, issued_rev: 1 },
            JournalValue::Exec { native_exec: receipt, rev: 3, issued_rev: 2 },
            JournalValue::Sequenced { settlement: JournalSettlement { order: 4, result: Box::new(JournalValue::Ok { ok: true, value: json!("ok"), rev: 4, issued_rev: 0 }) } },
        ];
        for value in values {
            let json = serde_json::to_string(&value).unwrap();
            assert_eq!(serde_json::from_str::<JournalValue>(&json).unwrap(), value);
        }
        let mut journal = Journal::from([(String::from("a"), JournalValue::Ok { ok: true, value: json!(1), rev: 1, issued_rev: 0 })]);
        sequence_journal(&mut journal);
        assert_eq!(journal_response(&journal["a"], &Value::Null, None)["resolutionOrder"], 0);
    }

    #[test]
    fn mismatch_never_requests_a_receipt_read() {
        let args = json!({"argv":["one"]});
        let prepared = PreparedExec { execution_id: "id".into(), options_hash: options_hash(&args), principal: "p".into(), instance: "i".into(), run_id: "r".into(), step_key: "s".into(), policy_generation: "g".into(), timeout_ms: 1 };
        let value = JournalValue::Exec { native_exec: ExecJournal::completed(prepared), rev: 1, issued_rev: 0 };
        let sequenced = JournalValue::Sequenced { settlement: JournalSettlement { order: 3, result: Box::new(value.clone()) } };
        for entry in [&value, &sequenced] {
            assert!(receipt_to_read(entry, &json!({"argv":["other"]})).is_none());
            assert!(receipt_to_read(entry, &args).is_some());
        }
        let mismatched = journal_response(&value, &json!({"argv":["other"]}), Some(&Ok(json!(7))));
        assert_eq!(mismatched["ok"], false, "a loaded value is ignored when arguments changed");
        let loaded = journal_response(&value, &args, Some(&Ok(json!(7))));
        assert_eq!((loaded["ok"].clone(), loaded["value"].clone()), (json!(true), json!(7)));
        let denied = journal_response(&sequenced, &args, Some(&Err(ExecError::new("receipt_denied", "no"))));
        assert_eq!((denied["ok"].clone(), denied["error"]["code"].clone(), denied["resolutionOrder"].clone()), (json!(false), json!("receipt_denied"), json!(3)));
        assert_eq!(journal_response(&value, &args, None)["error"]["code"], "exec_reconcile_required");
    }

    #[test]
    fn receipt_read_requires_matching_arguments_and_prepared_execution() {
        let args = json!({"argv":["one"]});
        let prepared = PreparedExec { execution_id: "id".into(), options_hash: options_hash(&args), principal: "p".into(), instance: "i".into(), run_id: "r".into(), step_key: "s".into(), policy_generation: "g".into(), timeout_ms: 1 };
        let ready = ExecJournal::completed(prepared);
        let missing = ExecJournal::failed(options_hash(&args), ExecError::new("denied", "no"));
        for (saved, input, expected) in [(&ready, args.clone(), true), (&ready, json!({"argv":["other"]}), false), (&missing, args, false)] {
            assert_eq!(should_read_receipt(saved, &input), expected);
        }
    }
}
