use super::*;

pub(super) fn exec_descriptors(job: &super::super::JobRecord) -> Vec<PreparedExec> {
    exec_dispatch(job).into_values().collect()
}

pub(super) fn exec_dispatch(job: &super::super::JobRecord) -> BTreeMap<String, PreparedExec> {
    (if job.state.terminal() {
        job.metadata.as_ref()
    } else {
        job.result.as_ref()
    })
    .and_then(|result| result.get("dispatch"))
    .or_else(|| {
        job.metadata
            .as_ref()
            .and_then(|metadata| metadata.get("dispatch"))
    })
    .and_then(Value::as_object)
    .into_iter()
    .flatten()
    .filter_map(|(key, dispatch)| {
        serde_json::from_value(dispatch["nativeExec"].clone())
            .ok()
            .map(|descriptor| (key.clone(), descriptor))
    })
    .collect()
}

/// A completed sibling is replayed first; admission-only replay is deferred
/// until the other independent waits have had their scheduling pass.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(in crate::workflows) enum ExecTick {
    Answered,
    RetryAdmission,
    Idle,
}

pub(super) fn exec_tick_action(answered: bool, queued: bool) -> ExecTick {
    match (answered, queued) {
        (true, _) => ExecTick::Answered,
        (false, true) => ExecTick::RetryAdmission,
        (false, false) => ExecTick::Idle,
    }
}

// Long-lived resource subscriptions are passive waits: they reconnect after
// replay and must not prevent an independent native command from running.
pub(super) fn host_operation_blocks_native_admission(
    inflight: &BTreeMap<String, String>,
    id: &str,
) -> bool {
    inflight
        .iter()
        .any(|(key, owner)| owner == id && !key.starts_with("resource:"))
}

pub(super) fn has_queued_native_admission(result: &Value) -> bool {
    result["pending"].as_array().is_some_and(|calls| {
        calls.iter().any(|call| {
            call["kind"] == "exec"
                && call["key"].as_str().is_some_and(|key| {
                    result["journal"].get(key).is_none()
                        && serde_json::from_value::<PreparedExec>(
                            result["dispatch"][key]["nativeExec"].clone(),
                        )
                        .is_err()
                })
        })
    })
}

// Called under the existing JobRegistry mutation lock. Resolution order is
// durable before any guest continuation runs, including simultaneous completions.
pub(super) fn record_exec_answer(result: &mut Value, key: &str, mut answer: ExecJournal) {
    if result["journal"].get(key).is_some() {
        return;
    }
    let Ok(mut journal) =
        serde_json::from_value::<super::super::Journal>(result["journal"].clone())
    else {
        return;
    };
    answer.resolution_order = journal
        .values()
        .filter_map(super::super::JournalValue::native_receipt)
        .map(|entry| entry.resolution_order)
        .max()
        .map_or(0, |order| order.saturating_add(1));
    let issued_rev = result["pending"]
        .as_array()
        .and_then(|pending| pending.iter().find(|call| call["key"] == key))
        .and_then(|call| call["issued_rev"].as_u64())
        .unwrap_or(0);
    let call = super::super::PendingCall {
        key: key.into(),
        kind: "exec".into(),
        args: Value::Null,
        issued_rev,
    };
    super::super::stamp_journal(
        &mut journal,
        &call,
        super::super::JournalValue::Exec {
            native_exec: answer,
            rev: 0,
            issued_rev: 0,
        },
    );
    if result["stable_exec_order"] == true {
        super::super::sequence_journal(&mut journal);
    }
    result["journal"] = json!(journal);
}
