use super::*;
#[cfg(test)]
#[path = "receipts_tests.rs"]
mod tests;

pub(super) fn unconfirmed_external_effect(value: &JournalValue) -> bool {
    match value {
        JournalValue::Sequenced { settlement } => unconfirmed_external_effect(&settlement.result),
        JournalValue::Err { error, .. } => error == UNCONFIRMED_EXTERNAL_EFFECT,
        _ => false,
    }
}

pub(super) fn journal_has_unconfirmed_effect(journal: &Journal) -> bool {
    journal.values().any(unconfirmed_external_effect)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ImmediateAdmissionDecision {
    Dispatch,
    Busy,
    Stopped,
    Unconfirmed,
}

pub(super) fn immediate_admission_decision(
    state: &JobState, busy: bool, previous_intent: bool,
) -> ImmediateAdmissionDecision {
    if *state != JobState::Running {
        ImmediateAdmissionDecision::Stopped
    } else if busy {
        ImmediateAdmissionDecision::Busy
    } else if previous_intent {
        ImmediateAdmissionDecision::Unconfirmed
    } else {
        ImmediateAdmissionDecision::Dispatch
    }
}

pub(super) fn immediate_intent_snapshot(
    current: Option<&Value>, snapshot: &Value, key: &str, stable_exec_order: bool,
) -> Option<Value> {
    let mut result = current.cloned().unwrap_or_else(|| json!({}));
    for (field, value) in snapshot.as_object()? {
        result.as_object_mut()?.entry(field.clone()).or_insert_with(|| value.clone());
    }
    let incoming: Vec<PendingCall> = serde_json::from_value(snapshot["pending"].clone()).ok()?;
    let call = incoming.iter().find(|call| call.key == key)?;
    let immediate_kind = call.kind.clone();
    let mut pending: Vec<PendingCall> = serde_json::from_value(result["pending"].clone()).ok()?;
    let durable_keys: Vec<_> = current.and_then(|result| result["pending"].as_array())
        .into_iter().flatten().filter_map(|call| call["key"].as_str().map(str::to_owned)).collect();
    if pending.iter().any(|saved| saved.key == key && (saved.kind != call.kind || saved.args != call.args)) {
        return None;
    }
    for call in incoming {
        if !pending.iter().any(|saved| saved.key == call.key) {
            pending.push(call);
        }
    }
    let dispatch = result["dispatch"].as_object_mut()?;
    for (call_key, fields) in snapshot["dispatch"].as_object()? {
        let entry = dispatch.entry(call_key.clone()).or_insert_with(|| json!({}));
        for (field, value) in fields.as_object()? {
            entry.as_object_mut()?.entry(field.clone()).or_insert_with(|| value.clone());
        }
    }
    result["dispatch"][key]["immediate_intent"] = json!(true);
    result["dispatch"][key]["immediate_kind"] = json!(immediate_kind);
    let mut journal: Journal = serde_json::from_value(result["journal"].clone()).ok()?;
    let incoming: Journal = serde_json::from_value(snapshot["journal"].clone()).ok()?;
    let mut missing: Vec<_> = incoming.into_iter()
        .filter(|(key, _)| !journal.contains_key(key))
        .collect();
    missing.sort_by_key(|(_, value)| value.revision());
    let mut revisions = BTreeMap::<u64, u64>::new();
    let rebase = |revision: u64, revisions: &BTreeMap<u64, u64>| {
        revisions.range(..=revision).map(|(_, revised)| *revised).max().unwrap_or(revision).max(revision)
    };
    for (key, mut value) in missing {
        // Only local, unpublished settlements need a fresh revision/order when
        // another observation was committed after the caller's snapshot.
        while let JournalValue::Sequenced { settlement } = value {
            value = *settlement.result;
        }
        let previous_rev = value.revision();
        let call = PendingCall {
            key: key.clone(), kind: String::new(), args: Value::Null,
            issued_rev: rebase(value.issued_revision(), &revisions),
        };
        stamp_journal(&mut journal, &call, value);
        if previous_rev > 0 { revisions.insert(previous_rev, journal[&key].revision()); }
        if stable_exec_order { sequence_journal(&mut journal); }
    }
    for call in &mut pending {
        if !durable_keys.contains(&call.key) {
            call.issued_rev = rebase(call.issued_rev, &revisions);
        }
    }
    result["pending"] = json!(pending);
    result["journal"] = json!(journal);
    Some(result)
}

pub(super) fn immediate_receipt_journal(
    result: &Value, call: &PendingCall, answer: &JournalValue, stable_exec_order: bool,
) -> Option<Journal> {
    if result["dispatch"][&call.key]["immediate_intent"] != true { return None; }
    let pending: Vec<PendingCall> = serde_json::from_value(result["pending"].clone()).ok()?;
    let saved = pending.iter().find(|saved| saved.key == call.key
        && saved.kind == call.kind && saved.args == call.args)?;
    let mut journal: Journal = serde_json::from_value(result["journal"].clone()).ok()?;
    if !journal.contains_key(&call.key) {
        stamp_journal(&mut journal, saved, answer.clone());
        if stable_exec_order { sequence_journal(&mut journal); }
    }
    Some(journal)
}

pub(super) fn external_reconciliation_bindings(id: &str, journal: &Value, result: Option<&Value>) -> Value {
    let Ok(journal) = serde_json::from_value::<Journal>(journal.clone()) else {
        return json!([]);
    };
    let pending = result.and_then(|result| result["pending"].as_array());
    json!(journal.iter().filter_map(|(key, value)| {
        if !unconfirmed_external_effect(value) { return None; }
        let call = pending?.iter().find(|call| call["key"] == key.as_str())?;
        let kind = call["kind"].as_str()?;
        if !matches!(kind, "mcp" | "deliver" | "callback" | "git" | "herder") {
            return None;
        }
        let revision = value.revision();
        let call_hash = native_exec::options_hash(&json!({
            "run_id": id, "key": key, "revision": revision,
            "kind": kind, "args": call["args"],
        }));
        Some(json!({"key":key, "revision":revision, "kind":kind, "args":call["args"], "call_hash":call_hash}))
    }).collect::<Vec<_>>())
}

pub(super) fn effect_intents(metadata: Option<&Value>, result: Option<&Value>) -> BTreeMap<String, String> {
    let mut intents = metadata.and_then(|metadata| {
        serde_json::from_value::<BTreeMap<String, String>>(metadata["immediate_effect_intents"].clone()).ok()
    }).unwrap_or_default();
    for snapshot in [metadata, result].into_iter().flatten() {
        for (key, dispatch) in snapshot["dispatch"].as_object().into_iter().flatten() {
            if dispatch["immediate_intent"] != true { continue; }
            let kind = dispatch["immediate_kind"].as_str().or_else(|| {
                snapshot["pending"].as_array()?.iter().find(|call| call["key"] == key.as_str())?["kind"].as_str()
            }).unwrap_or("external");
            // Historical immediate intents were exclusively HTTP/browser.
            // New replayable state writes always persist their explicit kind.
            if !matches!(kind, "state.set" | "state.delete") {
                intents.entry(key.clone()).or_insert_with(|| kind.to_owned());
            }
        }
    }
    intents
}

pub(super) struct ResolutionProjection<'a> { pub key: &'a str, pub revision: u64, pub call_hash: &'a str, pub evidence: &'a str, pub value: &'a Value }
pub(super) fn confirm_projected_result(
    journal: &Journal,
    bindings: &Value,
    resolution: ResolutionProjection<'_>,
) -> Result<JournalValue, &'static str> {
    let invalid = "workflow_reconciliation_mismatch";
    if resolution.evidence.trim().is_empty() || resolution.evidence.len() > 4096 {
        return Err(invalid);
    }
    // Effects are committed one at a time; refuse an ambiguous or incomplete
    // resolution rather than partially reopening a workflow.
    if journal.values().filter(|value| unconfirmed_external_effect(value)).count() != 1
        || !bindings.as_array().is_some_and(|bindings| bindings.len() == 1
            && bindings[0]["key"] == resolution.key
            && bindings[0]["revision"] == resolution.revision
            && bindings[0]["call_hash"] == resolution.call_hash)
    {
        return Err(invalid);
    }
    let mut entry = journal.get(resolution.key).ok_or(invalid)?.clone();
    if !unconfirmed_external_effect(&entry) || entry.revision() != resolution.revision {
        return Err(invalid);
    }
    fn settle(entry: &mut JournalValue, value: &Value) {
        if let JournalValue::Sequenced { settlement } = entry {
            settle(&mut settlement.result, value);
        } else {
            *entry = JournalValue::Ok {
                ok: true, value: value.clone(),
                rev: entry.revision(), issued_rev: entry.issued_revision(),
            };
        }
    }
    // This is an operator-attested result, not a new invocation. Retain the
    // original revision, sequence order, and all other causal decisions.
    settle(&mut entry, resolution.value);
    Ok(entry)
}

