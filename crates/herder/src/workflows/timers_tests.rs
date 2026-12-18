use super::*;

#[test]
fn timers_preserve_saved_and_legacy_deadlines() {
    let call = PendingCall { key:"a".into(), kind:"sleep".into(), args:json!({"value":10}), issued_rev:0 };
    for (previous, due, expected) in [(None, None, 110), (None, Some(99), 99), (Some(json!({"timer_deadlines":{"a":42}})), None, 42), (Some(json!({"pending":[{"key":"a","kind":"sleep"}],"due_at":55})), None, 55)] {
        assert_eq!(timer_deadlines(std::slice::from_ref(&call), previous.as_ref(), due, 100)["a"], expected);
    }
}
