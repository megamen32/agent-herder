#[test]
fn expired_proof_cannot_start_or_renew_a_guard() {
    let f = Fixture::new();
    let token = "f".repeat(64);
    f.call(f.acquire_request(0, &token));
    f.force_expired();
    for action in ["check", "renew", "guard"] {
        assert_eq!(
            f.call(f.proof_request(action, 0, &token, 42))["error"],
            "lease_expired"
        );
    }
    let mut cleanup = f.proof_request("guard", 0, &token, 42);
    cleanup["cleanup"] = json!(true);
    assert_eq!(f.call(cleanup)["error"], "invalid_request");
    assert_eq!(
        f.call(f.proof_request("release", 0, &token, 42))["result"]["released"],
        true
    );
    assert_eq!(
        f.call(f.acquire_request(0, &token))["error"],
        "proof_mismatch",
        "released nonce cannot reacquire"
    );
}
#[test]
fn held_guard_allows_expired_cleanup_and_releases_only_after_durable_receipt() {
    let f = Fixture::new();
    let token = "1".repeat(64);
    f.call(f.acquire_request(0, &token));
    let mut guard = f.guard(&token, 42);
    let binding =
        claim::read_execution_binding(&f.authority, &f.resource, Authorization::Authorized)
            .unwrap()
            .unwrap();
    assert!(binding.resolved_receipt.is_none());
    assert_eq!(
        f.call(f.request("status", 1))["result"]["deploymentInProgress"],
        true
    );
    assert_eq!(
        f.call(f.proof_request("release", 0, &token, 42))["error"],
        "resource_busy"
    );
    assert_eq!(
        f.call(f.proof_request("guard", 0, &token, 42))["error"],
        "resource_busy"
    );
    f.force_expired();
    assert_eq!(
        guard.send(json!({"action":"check"}))["error"],
        "lease_expired"
    );
    assert_eq!(
        guard.send(json!({"action":"check","cleanup":true}))["ok"],
        true
    );
    assert_eq!(
        f.call(f.acquire_request(1, &"2".repeat(64)))["result"]["acquired"],
        false
    );
    let finished = guard.send(json!({"action":"finished"}));
    assert_eq!(finished["result"]["finished"], true);
    guard.eof();
    let resolved =
        claim::read_execution_binding(&f.authority, &f.resource, Authorization::Authorized)
            .unwrap()
            .unwrap();
    assert!(resolved.resolved_receipt.is_some());
    let path = f.resource_dir().join("compat-guards").join(format!(
        "{}.receipt.json",
        finished["result"]["guardId"].as_str().unwrap()
    ));
    assert!(
        path.is_file(),
        "receipt must be durable before occupancy clears"
    );
    assert_eq!(
        f.call(f.proof_request("release", 1, &token, 42))["result"]["released"],
        true
    );
    assert_eq!(
        f.call(f.acquire_request(1, &"2".repeat(64)))["result"]["lease"]["fence"],
        43
    );
}
#[test]
fn eof_and_worker_kill_retain_unresolved_occupancy_after_expiry() {
    for kill in [false, true] {
        let f = Fixture::new();
        let token = "3".repeat(64);
        f.call(f.acquire_request(0, &token));
        let mut guard = f.guard(&token, 42);
        if kill {
            guard.crash()
        } else {
            guard.eof()
        }
        f.force_expired();
        let binding =
            claim::read_execution_binding(&f.authority, &f.resource, Authorization::Authorized)
                .unwrap()
                .unwrap();
        assert!(binding.resolved_receipt.is_none());
        let old_claim_id = binding.claim_id.clone();
        let status = f.call(f.request("status", 0));
        assert_eq!(status["result"]["deploymentInProgress"], false);
        assert_eq!(status["result"]["occupancyState"], "stale_unknown");
        assert_eq!(status["result"]["reconcileRequired"], true);
        assert_eq!(
            f.call(f.acquire_request(1, &"4".repeat(64)))["result"]["acquired"],
            true
        );
        assert_eq!(
            f.call(f.proof_request("release", 0, &token, 42))["error"],
            "proof_mismatch"
        );
        let receipts = fs::read_dir(f.resource_dir().join("compat-guards"))
            .unwrap()
            .filter_map(|v| v.ok())
            .filter(|v| v.file_name().to_string_lossy().ends_with(".receipt.json"))
            .count();
        assert_eq!(
            receipts, 0,
            "EOF and SIGKILL must never manufacture completion"
        );
        assert!(
            f.resource_dir()
                .join("unresolved-executions")
                .join(format!("{old_claim_id}.json"))
                .is_file(),
            "the unknown effect must remain as an advisory quarantine receipt"
        );
    }
}
