use super::*;

const CALL_TIMEOUT: Duration = Duration::from_secs(2);

fn wait_for_trace(path: &std::path::Path, method: &str) {
    let started = Instant::now();
    while !fs::read_to_string(path).unwrap_or_default().lines().any(|m| m == method) {
        assert!(started.elapsed() < Duration::from_secs(3), "fixture did not receive {method}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn wait_eof(state: &State) {
    assert!(matches!(state.rx.recv_timeout(Duration::from_secs(3)), Err(RecvTimeoutError::Disconnected)));
}

fn slow_replacement_init(script: &str) -> String {
    script.replace("elif m=='init':v=None",
        "elif m=='init':\n  if os.path.exists('exited'):time.sleep(1.2)\n  v=None")
}

#[test]
fn queued_create_after_runner_exit_keeps_preflight_and_rpc_budgets() {
    // The busy call holds checkout longer than create's normal RPC budget,
    // then exits after an acknowledged response. The replacement consumes
    // more than half its preflight budget, and the actual create needs more
    // than the remaining preflight but less than its own full RPC budget.
    let script = slow_replacement_init(&SCRIPT.replace("opencode", "zcode"))
        .replace("time.sleep(1);v=", "time.sleep(3);v=")
        .replace("elif m=='createSession':v=", "elif m=='createSession':time.sleep(1.2);v=");
    let script = format!("{script} if m=='sendMessage':\n  open('exited','w').close(); sys.exit(0)\n");
    let (f, client) = fixture_harness(&script, CALL_TIMEOUT, false, "zcode");
    let trace = f.0.join("trace");
    thread::scope(|scope| {
        let busy = scope.spawn(|| {
            let mut lease = client.checkout(Instant::now() + Duration::from_secs(2)).unwrap();
            let state = lease.state.as_mut().unwrap();
            let result = rpc(state, "sendMessage", json!({}), Duration::from_secs(6), "zcode");
            assert!(result.is_ok());
            wait_eof(state);
        });
        wait_for_trace(&trace, "sendMessage");
        let result = client.call("createSession", json!({}));
        busy.join().unwrap();
        assert_eq!(result.unwrap()["id"], "ses_fixture");
    });
    assert_eq!(fs::read_to_string(trace).unwrap(),
        "initialize\ninit\nsendMessage\ninitialize\ninit\ncreateSession\n");
}

fn dead_after_init(script: &str) -> (Fixture, AhapClient) {
    let script = format!("{script} if m=='init' and not os.path.exists('exited'):\n  open('exited','w').close(); sys.exit(0)\n");
    let (f, client) = fixture(&script, CALL_TIMEOUT);
    let lease = client.checkout(Instant::now() + Duration::from_secs(2)).unwrap();
    wait_eof(lease.state.as_ref().unwrap());
    drop(lease);
    (f, client)
}

#[test]
fn ordinary_send_still_shares_preflight_and_rpc_deadline_after_restart() {
    let script = slow_replacement_init(SCRIPT).replace("time.sleep(1);v=", "time.sleep(1.2);v=");
    let (f, client) = dead_after_init(&script);
    assert!(matches!(client.call("sendMessage", json!({})), Err(AhapError::OutcomeUnknown)));
    assert!(matches!(client.call("sendMessage", json!({})), Err(AhapError::Unavailable)));
    assert_eq!(fs::read_to_string(f.0.join("trace")).unwrap(),
        "initialize\ninit\ninitialize\ninit\nsendMessage\n");
}

#[test]
fn create_timeout_after_replacement_is_not_replayed() {
    let script = SCRIPT.replace("elif m=='createSession':v=", "elif m=='createSession':time.sleep(3);v=");
    let (f, client) = dead_after_init(&script);
    assert!(matches!(client.call("createSession", json!({})), Err(AhapError::OutcomeUnknown)));
    assert!(matches!(client.call("createSession", json!({})), Err(AhapError::Unavailable)));
    assert_eq!(fs::read_to_string(f.0.join("trace")).unwrap(),
        "initialize\ninit\ninitialize\ninit\ncreateSession\n");
}
