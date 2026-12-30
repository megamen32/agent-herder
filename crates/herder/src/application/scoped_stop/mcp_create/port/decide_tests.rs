use super::*;

#[test]
fn project_ref_support_preserves_owner_requirement() {
    for (has_project, supports, expected) in [
        (false, false, true),
        (false, true, true),
        (true, false, false),
        (true, true, true),
    ] {
        assert_eq!(project_ref_supported(has_project, supports), expected);
    }
}

#[test]
fn project_paths_keep_absolute_length_control_and_traversal_rules() {
    let long = format!("/{}", "x".repeat(4096));
    for (path, invalid) in [
        ("/tmp/project", false),
        ("relative", true),
        ("/tmp/../secret", true),
        ("/tmp/project\n", true),
        (long.as_str(), true),
        ("", true),
    ] {
        assert_eq!(invalid_project_ref(path), invalid, "{path:?}");
    }
}

#[test]
fn service_tier_requires_owner_and_exact_supported_values() {
    for (owner, tier, expected) in [
        (false, None, true),
        (true, None, true),
        (true, Some("normal"), true),
        (true, Some("fast"), true),
        (false, Some("normal"), false),
        (true, Some("FAST"), false),
        (true, Some("slow"), false),
        (true, Some(""), false),
    ] {
        assert_eq!(valid_service_tier(owner, tier), expected);
    }
}

#[test]
fn child_creation_requires_adapter_support_only_when_parent_exists() {
    for (parent, supports, expected) in [
        (false, false, true),
        (false, true, true),
        (true, false, false),
        (true, true, true),
    ] {
        assert_eq!(child_create_supported(parent, supports), expected);
    }
}

#[test]
fn child_prompt_requires_text_without_attachments() {
    for (parent, attachments, prompt, expected) in [
        (false, false, "", true),
        (false, true, "", true),
        (true, false, "hello", true),
        (true, true, "hello", false),
        (true, false, "", false),
        (true, false, "  \n ", false),
        (true, true, "hello", false),
    ] {
        assert_eq!(
            child_prompt_supported(parent, attachments, prompt),
            expected
        );
    }
}

#[test]
fn sender_validation_preserves_claude_web_exception() {
    for (claude_web, valid, expected) in [
        (true, true, true),
        (true, false, true),
        (false, true, true),
        (false, false, false),
    ] {
        assert_eq!(sender_supported(claude_web, valid), expected);
    }
}

#[test]
fn prompt_presence_keeps_whitespace_as_a_nonempty_root_prompt() {
    for (prompt, attachments, expected) in [
        ("", false, false),
        ("", true, true),
        (" ", false, true),
        ("\n", false, true),
        ("hello", false, true),
    ] {
        assert_eq!(prompt_present(prompt, attachments), expected);
    }
}

#[test]
fn request_key_validation_uses_byte_length_and_rejects_control_characters() {
    let max = "x".repeat(4096);
    let too_long = "x".repeat(4097);
    for (key, expected) in [
        ("key", true),
        ("", false),
        (max.as_str(), true),
        (too_long.as_str(), false),
        ("key\n", false),
        ("ключ", true),
    ] {
        assert_eq!(valid_request_key(key), expected);
    }
}

#[test]
fn execution_path_distinguishes_sync_inline_and_deferred() {
    for (admission, deadline, expected) in [
        (false, false, ExecutionPath::Synchronous),
        (false, true, ExecutionPath::Synchronous),
        (true, true, ExecutionPath::DeadlineBound),
        (true, false, ExecutionPath::Deferred),
    ] {
        assert_eq!(execution_path(admission, deadline), expected);
    }
}

#[test]
fn queue_waiting_is_reserved_only_without_a_deadline() {
    for (deadline, expected) in [(false, true), (true, false)] {
        assert_eq!(queue_waits_for_slot(deadline), expected);
    }
}

#[test]
fn named_target_requires_matching_instance_cwd_name_and_absolute_path() {
    for (instance, configured, name, cwd, expected) in [
        (true, true, "chat", "/tmp/chat", true),
        (false, true, "chat", "/tmp/chat", false),
        (true, false, "chat", "/tmp/chat", false),
        (true, true, "", "/tmp/chat", false),
        (true, true, "chat", "relative", false),
    ] {
        assert_eq!(
            named_target_valid(instance, configured, name, cwd),
            expected
        );
    }
}

#[test]
fn queued_failure_classification_preserves_codes_effects_and_reasons() {
    use crate::application::scoped_stop::GateError;
    let cases = [
        (
            GateError::InvalidAttachments("bad attachment"),
            "invalid_attachments",
            "none",
            Some(serde_json::json!("bad attachment")),
        ),
        (
            GateError::SettingsUnsupported(serde_json::json!({"reason":"unsupported"})),
            "turn_settings_unsupported",
            "none",
            Some(serde_json::json!({"reason":"unsupported"})),
        ),
        (
            GateError::AttachmentsUnsupported("not supported"),
            "attachments_unsupported",
            "none",
            Some(serde_json::json!("not supported")),
        ),
        (
            GateError::Unavailable,
            "create_outcome_unknown",
            "unknown",
            None,
        ),
        (GateError::Busy, "create_outcome_unknown", "unknown", None),
        (
            GateError::Invalid,
            "create_outcome_unknown",
            "unknown",
            None,
        ),
        (
            GateError::IdempotencyConflict,
            "create_outcome_unknown",
            "unknown",
            None,
        ),
        (GateError::Store, "create_outcome_unknown", "unknown", None),
    ];
    for (error, code, effect, reason) in cases {
        assert_eq!(queued_failure(&error), (code, effect, reason), "{error:?}");
    }
}

#[test]
fn admission_failures_preserve_idempotency_conflict_and_other_codes() {
    for (code, expected) in [
        (
            "idempotency_conflict",
            AdmissionFailure::IdempotencyConflict,
        ),
        ("create_queue_unavailable", AdmissionFailure::Unavailable),
        ("owner_queue_full", AdmissionFailure::Unavailable),
        ("node_busy", AdmissionFailure::Unavailable),
        ("unknown", AdmissionFailure::Unavailable),
    ] {
        assert_eq!(admission_failure(code), expected);
    }
}

#[test]
fn named_create_is_skipped_only_for_recovery_only_requests() {
    for (recover_only, expected) in [(false, true), (true, false)] {
        assert_eq!(should_attempt_named_create(recover_only), expected);
    }
}

#[test]
fn completion_opt_out_is_only_the_explicit_none_value() {
    use crate::mcp::catalog::OnComplete;
    for (value, expected) in [
        (None, false),
        (Some(OnComplete::None), true),
        (Some(OnComplete::NotifyParent), false),
    ] {
        assert_eq!(opted_out(value.as_ref()), expected);
    }
}
