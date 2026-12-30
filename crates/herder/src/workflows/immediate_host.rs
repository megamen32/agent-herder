use super::*;
#[cfg(test)]
#[path = "immediate_host_tests.rs"]
mod tests;

// Preserve the existing durable finalization schema. Only the reconciliation
// failure must drain AI children as well as native processes; ordinary native
// completion must not stop a previously completed ask.
pub(super) fn finalization_drains_ai(job: &JobRecord) -> bool {
    job.metadata.as_ref().is_some_and(|metadata| {
        let intent = &metadata["native_finalization"];
        intent["state"] == "failed"
            && intent["drain_ai"].as_bool().unwrap_or_else(|| {
                // Older owners did not persist the typed finalization reason.
                // Do not infer it from guest-controlled error text alone.
                intent["error"].as_str() == Some(UNCONFIRMED_EXTERNAL_EFFECT)
                    && metadata.get("journal")
                        .or_else(|| job.result.as_ref()?.get("journal"))
                        .is_some_and(|journal| <Journal as serde::Deserialize>::deserialize(journal)
                            .is_ok_and(|journal| journal_has_unconfirmed_effect(&journal)))
            })
    })
}

pub(super) fn holds_model_slots(state: &JobState) -> bool {
    matches!(
        state,
        JobState::Waiting | JobState::Queued | JobState::Interrupted
            | JobState::Running | JobState::Cancelling
    )
}

pub(super) fn immediate_effect_intents(job: &JobRecord) -> BTreeMap<String, String> {
    effect_intents(job.metadata.as_ref(), job.result.as_ref())
}
pub(super) fn unresolved_immediate_effect(job: &JobRecord, journal: &Journal) -> bool {
    let receipts = job.metadata.as_ref().and_then(|metadata| serde_json::from_value::<Journal>(metadata["immediate_confirmed_receipts"].clone()).ok()).unwrap_or_default();
    immediate_receipts::unresolved(&immediate_effect_intents(job), &receipts, journal)
}
pub(super) fn immediate_requires_reconciliation(job: &JobRecord) -> bool {
    let journal = [job.result.as_ref(), job.metadata.as_ref()].into_iter().flatten()
        .find_map(|snapshot| serde_json::from_value::<Journal>(snapshot["journal"].clone()).ok())
        .unwrap_or_default();
    journal_has_unconfirmed_effect(&journal) || unresolved_immediate_effect(job, &journal)
}
pub(super) fn mark_immediate_reconciliation(job: &mut JobRecord) {
    let intents = immediate_effect_intents(job);
    job.error = Some(UNCONFIRMED_EXTERNAL_EFFECT.into());
    job.status_message = Some("workflow requires reconciliation; stopping remaining children".into());
    let metadata = job.metadata.get_or_insert_with(|| json!({}));
    if job.result.as_ref().is_some_and(|result| result.get("journal").is_some())
        && let Some(object) = metadata.as_object_mut()
    {
        object.remove("journal");
    }
    metadata["immediate_effect_intents"] = json!(intents);
    metadata["native_finalization"] = json!(native_exec::NativeFinalization {
        state: JobState::Failed,
        error: Some(UNCONFIRMED_EXTERNAL_EFFECT.into()),
        result: None,
        drain_ai: true,
    });
}
pub(super) fn confirm_external_result(journal: &mut Journal, bindings: &Value, resolution: &catalog::WorkflowExternalResolution) -> Result<(), &'static str> {
    let replacement = confirm_projected_result(journal, bindings, ResolutionProjection { key: &resolution.key, revision: resolution.revision, call_hash: &resolution.call_hash, evidence: &resolution.evidence, value: &resolution.value })?;
    journal.insert(resolution.key.clone(), replacement);
    Ok(())
}
