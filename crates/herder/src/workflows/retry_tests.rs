use super::*;

#[test]
fn retries_use_fixed_time_entropy_and_quota_reset() {
    let call = PendingCall { key:"key".into(), kind:"agent.ask".into(), args:json!({"attempt":1,"backoff_ms":100}), issued_rev:0 };
    for (class, error, expected) in [(AskError::Permanent, "failure", None), (AskError::Quota, "quota", Some(301_000))] {
        assert_eq!(retry_at(&call, class, error, 1_000, "fixed"), expected);
    }
    let first = retry_at(&call, AskError::Transient, "timeout", 1_000, "fixed").unwrap();
    assert!((1_000..=1_100).contains(&first));
    assert_eq!(retry_at(&call, AskError::Transient, "timeout", 1_000, "fixed"), Some(first));
}
