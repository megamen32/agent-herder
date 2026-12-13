use super::*;

pub(super) fn workflow_completion_evidence(
    job: &crate::application::automation_jobs::JobRecord,
    principal: &str,
    instance: &str,
) -> Result<Option<Value>> {
    use crate::application::automation_jobs::JobState;
    let metadata = job.metadata.as_ref();
    let native = metadata.is_some_and(|meta| meta["native_exec_policy"].is_string());
    if !crate::workflows::workflow_job_access_allowed(
        Some(principal),
        Some(principal),
        metadata.and_then(|meta| meta["owner_principal"].as_str()),
        native,
        metadata.and_then(|meta| meta["owner_instance_id"].as_str()) == Some(instance),
    ) {
        return Err("workflow_run_not_found");
    }
    if !matches!(
        job.state,
        JobState::Completed | JobState::Failed | JobState::Cancelled
    ) {
        return Ok(None);
    }
    // Native output has its own current-policy gate in workflow_status. Waits
    // only need completion evidence and must not become an alternative result
    // reader after that capability has been revoked. Legacy evidence is stable.
    let run = if native {
        json!({"id":job.id,"kind":job.kind,"state":job.state,"created_at_ms":job.created_at_ms,"updated_at_ms":job.updated_at_ms})
    } else {
        json!(job)
    };
    Ok(Some(json!({"kind":"workflow_run","run":run})))
}
