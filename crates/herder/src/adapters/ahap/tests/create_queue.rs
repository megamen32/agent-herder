use super::*;

// A real local stdio runner acknowledges that it is busy via an ordinary
// trace. Its preceding operation has a deliberately longer fixture deadline.
// This models a held checkout without changing the configured 10-second
// create timeout, and verifies that the same process answers the create.
#[test]
fn zcode_create_waits_for_a_busy_runner_without_losing_rpc_budget() {
    let script = SCRIPT
        .replace("opencode", "zcode")
        .replace("time.sleep(1)", "time.sleep(12)")
        .replace(
            "elif m=='createSession':v=",
            "elif m=='createSession':time.sleep(1);v=",
        );
    let (fixture, client) = fixture_harness(&script, Duration::from_secs(10), false, "zcode");
    let trace_path = fixture.0.join("trace");
    thread::scope(|scope| {
        let busy = scope.spawn(|| {
            let mut lease = client
                .checkout(Instant::now() + Duration::from_secs(2))
                .unwrap();
            rpc(
                lease.state.as_mut().unwrap(),
                "sendMessage",
                json!({}),
                Duration::from_secs(20),
                "zcode",
            )
        });
        let wait_started = Instant::now();
        while !fs::read_to_string(&trace_path)
            .unwrap_or_default()
            .lines()
            .any(|m| m == "sendMessage")
        {
            assert!(
                wait_started.elapsed() < Duration::from_secs(3),
                "fixture did not receive its busy call"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let result = client.call("createSession", json!({}));
        assert!(busy.join().unwrap().is_ok());
        assert_eq!(result.unwrap()["id"], "ses_fixture");
        assert!(client.call("getSessionMessages", json!({})).is_ok());
    });
    let trace = fs::read_to_string(trace_path).unwrap();
    assert_eq!(
        trace.lines().collect::<Vec<_>>(),
        [
            "initialize",
            "init",
            "sendMessage",
            "createSession",
            "getSessionMessages"
        ]
    );
}

// Here both operations individually fit in the ordinary deadline. The old
// shared clock kills the runner during the second RPC, leaving the create
// unknown; the new clock gives that RPC its full original execution budget.
fn create_is_not_killed_after_a_shorter_queued_call(harness: &str, method: &str) {
    let script = SCRIPT
        .replace("opencode", harness)
        .replace("time.sleep(1)", "time.sleep(6)")
        .replace(
            "elif m=='createSession':v=",
            "elif m=='createSession':time.sleep(6);v=",
        )
        .replace("createSession", method);
    let (fixture, client) = fixture_harness(&script, Duration::from_secs(10), false, harness);
    let trace_path = fixture.0.join("trace");
    thread::scope(|scope| {
        let busy = scope.spawn(|| client.call("sendMessage", json!({})));
        let wait_started = Instant::now();
        while !fs::read_to_string(&trace_path)
            .unwrap_or_default()
            .lines()
            .any(|m| m == "sendMessage")
        {
            assert!(
                wait_started.elapsed() < Duration::from_secs(3),
                "fixture did not receive its busy call"
            );
            thread::sleep(Duration::from_millis(10));
        }
        let result = client.call(method, json!({}));
        assert!(busy.join().unwrap().is_ok());
        assert_eq!(result.unwrap()["id"], "ses_fixture");
        assert!(client.call("getSessionMessages", json!({})).is_ok());
    });
    let trace = fs::read_to_string(trace_path).unwrap();
    assert_eq!(
        trace.lines().collect::<Vec<_>>(),
        [
            "initialize",
            "init",
            "sendMessage",
            method,
            "getSessionMessages"
        ]
    );
}

#[test]
fn zcode_create_is_not_killed_after_a_shorter_queued_call() {
    create_is_not_killed_after_a_shorter_queued_call("zcode", "createSession");
}

#[test]
fn opencode_create_is_not_killed_after_a_shorter_queued_call() {
    create_is_not_killed_after_a_shorter_queued_call("opencode", "createSession");
}

#[test]
fn codex_create_with_options_is_not_killed_after_a_shorter_queued_call() {
    create_is_not_killed_after_a_shorter_queued_call("codex", "createSessionWithOptions");
}

#[test]
fn a_zcode_create_that_really_times_out_is_never_replayed() {
    let script = SCRIPT.replace("opencode", "zcode").replace(
        "elif m=='createSession':v=",
        "elif m=='createSession':time.sleep(2);v=",
    );
    let (fixture, mut client) = fixture_harness(&script, Duration::from_secs(2), false, "zcode");
    client.timeout = Duration::from_millis(100);
    assert!(matches!(
        client.call("createSession", json!({})),
        Err(AhapError::OutcomeUnknown)
    ));
    assert!(matches!(
        client.call("createSession", json!({})),
        Err(AhapError::Unavailable)
    ));
    let trace = fs::read_to_string(fixture.0.join("trace")).unwrap();
    assert_eq!(trace.lines().filter(|m| *m == "createSession").count(), 1);
}
