#[test]
fn aliases_share_counter_and_retry_recovers_original_claim_after_renewal() {
    let f = Fixture::new();
    let token = "a".repeat(64);
    assert_eq!(
        token_claim_id(&token).unwrap(),
        "ffe054fe-7ae0-5b6d-865c-3af9b61d5209"
    );
    let acquire = f.acquire_request(0, &token);
    let first = f.call(acquire.clone());
    assert_eq!(first["ok"], true);
    assert_eq!(first["result"]["lease"]["fence"], 42);
    assert_eq!(first["result"]["token"], token);
    assert_eq!(
        f.call(acquire.clone()),
        first,
        "lost ACK must not acquire a second generation"
    );
    let mut renewal = f.proof_request("renew", 1, &token, 42);
    renewal["ttlSeconds"] = json!(600);
    let renewed = f.call(renewal);
    assert_eq!(renewed["ok"], true);
    let replay = f.call(acquire);
    assert_eq!(
        replay["result"]["lease"]["expiresAt"],
        renewed["result"]["expiresAt"]
    );
    assert_eq!(replay["result"]["lease"]["fence"], 42);
    assert_eq!(
        f.call(f.acquire_request(1, &token))["error"],
        "idempotency_conflict"
    );
    let checked = f.call(f.proof_request("check", 1, &token, 42));
    assert_eq!(checked["result"]["project"], json!(f.projects[1]));
    assert_eq!(f.call(f.request("status", 1))["result"]["nextFence"], 43);
    assert_eq!(
        f.call(f.proof_request("release", 1, &token, 42))["result"]["released"],
        true
    );
    assert_eq!(
        f.call(f.acquire_request(1, &"b".repeat(64)))["result"]["lease"]["fence"],
        43
    );
    let owner = claim::read_current(&f.authority, &f.resource, Authorization::Authorized)
        .unwrap()
        .unwrap();
    assert_eq!(owner.claim_id, token_claim_id(&"b".repeat(64)).unwrap());
    let ledger: Value = serde_json::from_slice(&fs::read(&f.ledger).unwrap()).unwrap();
    assert!(
        ledger["projects"].as_object().unwrap().is_empty(),
        "legacy ledger cannot become a second owner"
    );
}
#[test]
fn mismatched_token_owner_target_and_fence_never_authorize_effects() {
    let f = Fixture::new();
    let token = "c".repeat(64);
    f.call(f.acquire_request(0, &token));
    let mut changes = Vec::new();
    let mut r = f.proof_request("check", 0, &"d".repeat(64), 42);
    changes.push(r.clone());
    r = f.proof_request("check", 0, &token, 43);
    changes.push(r.clone());
    r = f.proof_request("check", 0, &token, 42);
    r["owner"]["nativeSessionId"] = json!("other");
    changes.push(r.clone());
    r = f.proof_request("check", 0, &token, 42);
    r["deploymentTarget"] = json!({"fleetDir":f.fleet,"unit":"other.service"});
    changes.push(r);
    for request in changes {
        let response = f.call(request);
        assert_eq!(response["ok"], false);
        assert_eq!(response["error"], "proof_mismatch");
        assert!(Path::new(response["files"]["lease"].as_str().unwrap()).is_absolute());
        assert!(!response.to_string().contains(&token));
    }
    let mut changed = f.acquire_request(0, &token);
    changed["ttlSeconds"] = json!(301);
    assert_eq!(f.call(changed)["error"], "idempotency_conflict");
}
#[test]
fn generic_resource_ownership_is_reported_as_canonical_busy() {
    let f = Fixture::new();
    let now = claim::now_seconds().unwrap();
    let current = ResourceClaim {
        resource_ref: f.resource.clone(),
        principal_ref: "generic-owner".into(),
        session_ref: None,
        claim_id: "12345678-1234-4234-8234-123456789abc".into(),
        purpose: "generic resource occupation".into(),
        acquired_at: format!("unix-seconds:{now}"),
        expires_at: Some(format!("unix-seconds:{}", now + 300)),
    };
    claim::claim(
        &f.authority,
        &f.resource,
        Authorization::Authorized,
        current.clone(),
    )
    .unwrap();
    let status = f.call(f.request("status", 0));
    assert_eq!(status["result"]["canonicalBusy"], true);
    assert!(status["result"]["lease"].is_null());
    assert_eq!(
        status["result"]["currentClaim"]["principalRef"],
        "generic-owner"
    );
    let busy = f.call(f.acquire_request(1, &"e".repeat(64)));
    assert_eq!(busy["result"]["acquired"], false);
    assert_eq!(busy["result"]["canonicalBusy"], true);
    assert_eq!(f.call(f.request("status", 0))["result"]["nextFence"], 42);
    assert_eq!(
        claim::read_current(&f.authority, &f.resource, Authorization::Authorized).unwrap(),
        Some(current)
    );
}
#[test]
fn seals_private_paths_and_advisory_ledger_fail_closed() {
    let f = Fixture::new();
    let mut ledger: Value = serde_json::from_slice(&fs::read(&f.ledger).unwrap()).unwrap();
    ledger["projects"] = json!({"old":{"nested":{"lease":null}}});
    write_private(&f.ledger, &ledger);
    assert_eq!(
        f.call(f.request("status", 0))["error"],
        "configuration_invalid"
    );
    f.write_ledger();
    ledger = serde_json::from_slice(&fs::read(&f.ledger).unwrap()).unwrap();
    ledger["canonical"]["seal_id"] = json!("wrong");
    write_private(&f.ledger, &ledger);
    assert_eq!(
        f.call(f.request("status", 0))["error"],
        "configuration_invalid"
    );
    f.write_ledger();
    fs::set_permissions(&f.config, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        f.call(f.request("status", 0))["error"],
        "configuration_invalid"
    );
    fs::set_permissions(&f.config, fs::Permissions::from_mode(0o600)).unwrap();
    let mut config: Value = serde_json::from_slice(&fs::read(&f.config).unwrap()).unwrap();
    config["principal_ref"] = json!("not-an-administrator");
    write_private(&f.config, &config);
    assert_eq!(f.call(f.request("status", 0))["error"], "permission_denied");
    f.write_config();
    config = serde_json::from_slice(&fs::read(&f.config).unwrap()).unwrap();
    config["mappings"][1]["deployment_target"]["unit"] = json!("other.service");
    write_private(&f.config, &config);
    assert_eq!(
        f.call(f.request("status", 0))["error"],
        "configuration_invalid"
    );
    assert!(!f.resource_dir().join("owner.json").exists());
}
#[test]
fn one_local_unit_cannot_split_across_fleet_directories_or_resources() {
    let f = Fixture::new();
    assert_eq!(f.call(f.request("status", 0))["ok"], true);
    let second = f.authority.root.join("resources").join("second-deployment");
    fs::create_dir(&second).unwrap();
    fs::set_permissions(&second, fs::Permissions::from_mode(0o700)).unwrap();
    let mut marker: Value =
        serde_json::from_slice(&fs::read(f.resource_dir().join("resource.json")).unwrap()).unwrap();
    marker["resource_ref"] = json!("second-deployment");
    marker["descriptor"]["resource_ref"] = json!("second-deployment");
    marker["descriptor"]["external_ref"] = json!("second-fixture-deployment");
    write_private(&second.join("resource.json"), &marker);
    let other_fleet = f.root.join("second-fleet");
    fs::create_dir(&other_fleet).unwrap();
    fs::set_permissions(&other_fleet, fs::Permissions::from_mode(0o700)).unwrap();
    let mut config: Value = serde_json::from_slice(&fs::read(&f.config).unwrap()).unwrap();
    config["mappings"][1]["resource_ref"] = json!("second-deployment");
    config["mappings"][1]["deployment_target"]["fleetDir"] = json!(other_fleet);
    write_private(&f.config, &config);
    assert_eq!(
        f.call(f.request("status", 0))["error"],
        "configuration_invalid"
    );
    assert!(!f.resource_dir().join("owner.json").exists());
    assert!(!second.join("owner.json").exists());
    config["mappings"][1]["deployment_target"]["unit"] = json!("different.service");
    write_private(&f.config, &config);
    assert_eq!(f.call(f.request("status", 0))["ok"], true);
}
