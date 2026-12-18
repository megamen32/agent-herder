use super::*;
pub(super) use workflows_core::state_write::StateWritePlan;
pub(super) use workflows_core::store_model::validate_state_key;

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_state_write(
    file: &WorkflowFile, workflow: &str, key: &str, value: Value, secret: bool,
    metadata: Option<Value>, expected_revision: Option<u64>, last_writer_run: Option<&str>,
    writer_key: &str, definition_revision: Option<u64>, record_receipt: bool, now: u64,
) -> io::Result<StateWritePlan> {
    workflows_core::state_write::apply_state_write(
        file, workflow, key, value, secret, metadata, expected_revision, last_writer_run, writer_key,
        definition_revision, record_receipt, now, WorkflowRepository::is_builtin_name(workflow),
    )
}
