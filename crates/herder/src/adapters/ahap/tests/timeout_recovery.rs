use super::*;

#[test]
fn timeout_never_replays_a_possibly_sent_mutation() {
    let (f, mut c) = fixture(SCRIPT, Duration::from_secs(2));
    c.timeout = Duration::from_millis(100);
    assert!(matches!(
        c.call("sendMessage", json!({"id":"ses","options":{"message":"x"}})),
        Err(AhapError::OutcomeUnknown)
    ));
    assert!(matches!(
        c.call("sendMessage", json!({})),
        Err(AhapError::Unavailable)
    ));
    c.timeout = Duration::from_secs(2);
    assert_eq!(
        c.call("getSessionMessages", json!({"id":"ses"})).unwrap(),
        json!([])
    );
    drop(c);
    let trace = fs::read_to_string(f.0.join("trace")).unwrap();
    assert_eq!(trace.lines().filter(|m| *m == "sendMessage").count(), 1);
}
