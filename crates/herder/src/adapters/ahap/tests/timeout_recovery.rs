use super::*;
use super::super::decide::should_restart;

#[test]
fn closed_transport_only_restarts_for_safe_reads() {
    for (closed, reaped, method, expected) in [
        (true, false, "listSessions", true),
        (true, false, "getSessionMessages", true),
        (false, false, "listSessions", false),
        (false, true, "listSessions", true),
        (false, true, "getSessionMessages", true),
        (true, false, "sendMessage", false),
        (false, true, "sendMessage", false),
        (false, true, "createSession", false),
        (false, true, "init", false),
    ] {
        assert_eq!(should_restart(closed, reaped, method), expected, "{method}");
    }
}

#[test]
fn history_distinguishes_queue_and_rpc_timeouts() {
    let script = SCRIPT.replace("else:v=[]", "else:time.sleep(2);v=[]");
    let (_f, mut client) = fixture(&script, Duration::from_secs(2));
    client.timeout = Duration::from_millis(100);
    let lease = client
        .checkout(Instant::now() + Duration::from_secs(1))
        .unwrap();
    let read = || {
        client
            .call("getSessionMessages", json!({"id":"ses"}))
            .unwrap_err()
    };
    assert!(matches!(read(), AhapError::Read(ReadFailure::QueueTimeout)));
    drop(lease);
    assert!(matches!(read(), AhapError::Read(ReadFailure::RpcTimeout)));
}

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
