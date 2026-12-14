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
