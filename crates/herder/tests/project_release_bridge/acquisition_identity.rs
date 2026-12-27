#[test]
fn concurrent_alias_acquisitions_have_one_owner_and_one_shared_counter() {
    let f = Fixture::new();
    let request_a = f.acquire_request(0, &"5".repeat(64));
    let request_b = f.acquire_request(1, &"6".repeat(64));
    let executable_a = f.executable.clone();
    let executable_b = f.executable.clone();
    let config_a = f.config.clone();
    let config_b = f.config.clone();
    let a = thread::spawn(move || call(&executable_a, &config_a, request_a));
    let b = thread::spawn(move || call(&executable_b, &config_b, request_b));
    let responses = [a.join().unwrap(), b.join().unwrap()];
    assert_eq!(
        responses
            .iter()
            .filter(|r| r["result"]["acquired"] == true)
            .count(),
        1
    );
    assert_eq!(
        responses
            .iter()
            .filter(|r| r["result"]["acquired"] == false)
            .count(),
        1
    );
    assert_eq!(f.call(f.request("status", 0))["result"]["nextFence"], 43);
}

#[test]
fn acquired_identity_survives_repository_move_without_authorizing_fresh_acquire() {
    let f = Fixture::new();
    let token = "7".repeat(64);
    assert_eq!(
        f.call(f.acquire_request(0, &token))["result"]["acquired"],
        true
    );
    fs::rename(&f.projects[0], f.root.join("project-a-moved.git")).unwrap();
    assert_eq!(f.call(f.proof_request("check", 0, &token, 42))["ok"], true);
    assert_eq!(
        f.call(f.acquire_request(0, &token))["result"]["lease"]["fence"],
        42
    );
    assert_eq!(
        f.call(f.proof_request("release", 0, &token, 42))["result"]["released"],
        true
    );
    assert_eq!(
        f.call(f.acquire_request(0, &"8".repeat(64)))["error"],
        "project_unavailable"
    );
    assert_eq!(
        f.call(f.acquire_request(1, &"8".repeat(64)))["result"]["lease"]["fence"],
        43
    );
}
