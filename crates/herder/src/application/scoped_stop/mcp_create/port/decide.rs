//! Pure request and execution-path decisions for MCP create.

pub(super) fn project_ref_supported(has_project: bool, owner_supports_project: bool) -> bool {
    !has_project || owner_supports_project
}

pub(super) fn invalid_project_ref(path: &str) -> bool {
    !std::path::Path::new(path).is_absolute()
        || path.len() > 4096
        || path.chars().any(char::is_control)
        || path.split('/').any(|segment| segment == "..")
}

pub(super) fn valid_service_tier(has_owner: bool, tier: Option<&str>) -> bool {
    tier.is_none_or(|tier| has_owner && matches!(tier, "normal" | "fast"))
}

pub(super) fn child_create_supported(has_parent: bool, adapter_supports_child: bool) -> bool {
    !has_parent || adapter_supports_child
}

pub(super) fn child_prompt_supported(
    has_parent: bool,
    has_attachments: bool,
    prompt: &str,
) -> bool {
    !has_parent || (!has_attachments && !prompt.trim().is_empty())
}

pub(super) fn sender_supported(is_claude_web: bool, valid_parent: bool) -> bool {
    is_claude_web || valid_parent
}

pub(super) fn prompt_present(prompt: &str, has_attachments: bool) -> bool {
    !prompt.is_empty() || has_attachments
}

pub(super) fn valid_request_key(key: &str) -> bool {
    !key.is_empty() && key.len() <= 4096 && !key.chars().any(char::is_control)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum ExecutionPath {
    Synchronous,
    DeadlineBound,
    Deferred,
}

pub(super) fn execution_path(has_admission: bool, has_deadline: bool) -> ExecutionPath {
    match (has_admission, has_deadline) {
        (false, _) => ExecutionPath::Synchronous,
        (true, true) => ExecutionPath::DeadlineBound,
        (true, false) => ExecutionPath::Deferred,
    }
}

pub(super) fn queue_waits_for_slot(has_deadline: bool) -> bool {
    !has_deadline
}

pub(super) fn named_target_valid(
    instance_matches: bool,
    configured_cwd_matches: bool,
    name: &str,
    cwd: &str,
) -> bool {
    instance_matches
        && configured_cwd_matches
        && !name.is_empty()
        && std::path::Path::new(cwd).is_absolute()
}

#[cfg(test)]
#[path = "decide_tests.rs"]
mod tests;

pub(super) fn queued_failure(
    error: &crate::application::scoped_stop::GateError,
) -> (&'static str, &'static str, Option<serde_json::Value>) {
    use crate::application::scoped_stop::GateError;
    match error {
        GateError::InvalidAttachments(reason) => (
            "invalid_attachments",
            "none",
            Some(serde_json::json!(reason)),
        ),
        GateError::SettingsUnsupported(body) => {
            ("turn_settings_unsupported", "none", Some(body.clone()))
        }
        GateError::AttachmentsUnsupported(reason) => (
            "attachments_unsupported",
            "none",
            Some(serde_json::json!(reason)),
        ),
        _ => ("create_outcome_unknown", "unknown", None),
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum AdmissionFailure {
    IdempotencyConflict,
    Unavailable,
}

pub(super) fn admission_failure(code: &'static str) -> AdmissionFailure {
    if code == "idempotency_conflict" {
        AdmissionFailure::IdempotencyConflict
    } else {
        AdmissionFailure::Unavailable
    }
}

pub(super) fn should_attempt_named_create(recover_only: bool) -> bool {
    !recover_only
}

pub(super) fn opted_out(on_complete: Option<&crate::mcp::catalog::OnComplete>) -> bool {
    on_complete == Some(&crate::mcp::catalog::OnComplete::None)
}
