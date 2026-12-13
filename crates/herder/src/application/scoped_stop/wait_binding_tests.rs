use super::*;

#[test]
fn question_timeout_cannot_become_a_late_wake() {
    let at = "2030-01-01T00:00:00Z";
    for (expiry, ok) in [
        (at, true),
        ("2030-01-01T03:00:00.000+03:00", true),
        ("invalid", false),
        ("2030-01-02T00:00:00Z", false),
    ] {
        let rule:AutomationRule=serde_json::from_value(serde_json::json!({"kind":"timer","trigger":{"kind":"at","at":at},"wake_message":"inspect","binding":{"human_request_id":"q","expires_at":expiry}})).unwrap();
        assert_eq!(validate_binding(&rule).is_ok(), ok);
        if ok {
            assert!(!expired(&rule, 1893455999999).unwrap());
            assert!(expired(&rule, 1893456000000).unwrap());
        }
    }
}
