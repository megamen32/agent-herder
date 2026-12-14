use super::*;

#[test]
fn classification_preserves_quota_permanent_and_transient() {
    for (error, expected) in [("quota exhausted", AskError::Quota), ("unauthorized 401", AskError::Permanent), ("network timeout", AskError::Transient)] {
        assert!(classify(error) == expected, "{error}");
    }
    for (error, expected) in [("reset_at: absent", None), (r#"{\"resetAt\":1700000000}"#, None)] {
        assert_eq!(quota_reset_ms(error), expected);
    }
}

#[test]
fn missing_session_markers_are_case_insensitive() {
    for (message, expected) in [("THREAD NOT FOUND", true), ("Thread Is Archived", true), ("thread archived", true), ("Session Not Found", true), ("network timeout", false)] {
        assert_eq!(session_is_gone(message), expected, "{message}");
    }
}
