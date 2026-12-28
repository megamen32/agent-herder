use super::*;

#[test]
fn canonical_reconcile_settles_exact_expired_generation_and_replays_only_same_receipt() {
    let f = Recovery::new();
    f.f.force_expired();
    let intent = fs::read(&f.intent_path).unwrap();
    let state = fs::read(&f.state_path).unwrap();
    let ledger = fs::read(&f.f.ledger).unwrap();
    let owner = fs::read(f.f.resource_dir().join("owner.json")).unwrap();
    assert_eq!(
        f.f.call(f.f.proof_request("guard", 0, &"c".repeat(64), 42))["error"],
        "lease_expired"
    );
    let result = f.call();
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["result"]["reconciled"], true);
    assert_eq!(
        f.call(),
        result,
        "lost ACK must not produce another terminal receipt"
    );
    assert_eq!(fs::read(&f.intent_path).unwrap(), intent);
    assert_eq!(fs::read(&f.state_path).unwrap(), state);
    assert_eq!(fs::read(&f.f.ledger).unwrap(), ledger);
    assert_eq!(
        fs::read(f.f.resource_dir().join("owner.json")).unwrap(),
        owner
    );
    let binding: Value = serde_json::from_slice(
        &fs::read(f.f.resource_dir().join("execution-binding.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(binding["resolved_receipt"], result["result"]["receiptRef"]);
    assert!(
        !f.intent_path
            .with_file_name(format!(
                "{}.receipt.json",
                result["result"]["guardId"].as_str().unwrap()
            ))
            .exists()
    );
}
#[test]
fn reconciliation_uses_the_proof_target_when_another_resource_is_default() {
    let mut recovery = Recovery::new();
    let mut config = super::targets::two_targets(&recovery.f);
    config["mappings"][0]["default_for_project"] = json!(false);
    config["mappings"][2]["default_for_project"] = json!(true);
    let other_target = config["mappings"][2]["deployment_target"].clone();
    config["mappings"].as_array_mut().unwrap().reverse();
    write_private(&recovery.f.config, &config);
    recovery.evidence["config_sha256"] = json!(digest(&recovery.f.config));
    recovery.save_evidence();
    recovery.f.force_expired();

    let original = recovery.request["proof"]["deploymentTarget"].clone();
    recovery.request["proof"]["deploymentTarget"] = other_target;
    assert_eq!(recovery.call()["ok"], false);
    recovery.assert_unresolved();
    recovery.request["proof"]["deploymentTarget"] = original;
    assert_eq!(recovery.call()["result"]["reconciled"], true);
    let default_status = recovery.f.call(recovery.f.request("status", 0));
    assert_eq!(default_status["result"]["resourceRef"], "deployment-fleet");
    assert_eq!(default_status["result"]["nextFence"], 42);
    assert_eq!(default_status["result"]["deploymentInProgress"], false);
}

#[test]
fn canonical_reconcile_refuses_live_coordinator_and_busy_execution_lock() {
    let mut f = Recovery::new();
    let live = birth(std::process::id());
    f.evidence["coordinator"] = live.clone();
    f.state["coordinator"] = live;
    f.save_state();
    assert_eq!(f.call()["error"], "coordinator_still_live");
    f.assert_unresolved();
    let f = Recovery::new();
    let _lock =
        TargetExecutionLock::try_acquire(&f.f.authority, &f.f.resource, Authorization::Authorized)
            .unwrap();
    assert_eq!(f.call()["error"], "resource_busy");
    f.assert_unresolved();
}
#[test]
fn canonical_reconcile_rejects_wrong_owner_token_fence_and_target() {
    for field in ["token", "owner", "fence", "deploymentTarget"] {
        let mut f = Recovery::new();
        match field {
            "token" => f.request["proof"]["token"] = json!("d".repeat(64)),
            "owner" => f.request["proof"]["owner"]["nativeSessionId"] = json!("foreign"),
            "fence" => f.request["proof"]["fence"] = json!(43),
            _ => f.request["proof"]["deploymentTarget"]["unit"] = json!("foreign.service"),
        }
        assert_eq!(f.call()["ok"], false, "must reject {field}");
        f.assert_unresolved();
    }
}
#[test]
fn canonical_reconcile_rejects_stale_baseline_and_incomplete_pair() {
    for field in [
        "stale",
        "baseline",
        "incomplete",
        "different-job",
        "different-runtime",
    ] {
        let mut f = Recovery::new();
        match field {
            "stale" => {
                f.evidence["validated_at_unix_ms"] = json!(1);
                f.save_evidence();
            }
            "baseline" => {
                f.evidence["outcome"] = json!("baseline");
                f.save_evidence();
            }
            "incomplete" => {
                f.paired["complete"] = json!(false);
                f.save_paired();
            }
            "different-job" => {
                f.paired["job_id"] = json!("foreign-job");
                f.save_paired();
            }
            _ => {
                f.paired["successor_scheduler_identity"]["runtime"]["source_commit"] =
                    json!("f".repeat(40));
                f.save_paired();
            }
        }
        assert_eq!(f.call()["ok"], false, "must reject {field}");
        f.assert_unresolved();
    }
}
fn retain_original_scheduler(f: &mut Recovery) -> PathBuf {
    let scheduler = f.paired["successor_scheduler_identity"].clone();
    f.state["scheduler_identity"] = scheduler.clone();
    f.state["awaiting_restart_at_unix_ms"] = f.state["created_at_unix_ms"].clone();
    f.state["scheduler_preflight_evidence"] = json!({"identity": scheduler});
    f.paired["old_scheduler_identity"] = scheduler.clone();
    let preflight = f.state_path.with_file_name("scheduler-preflight.json");
    let identity = json!({
        "process": scheduler["process"], "runtime": scheduler["runtime"],
        "canonical": scheduler["canonical"],
    });
    write_private(
        &preflight,
        &json!({"stage": "preflight", "response": identity}),
    );
    f.state["scheduler_preflight_sha256"] = json!(digest(&preflight));
    f.paired["original_scheduler_preflight"] = pin(&preflight);

    let proof = f.state_path.with_file_name("scheduler-consumer.json");
    let challenge = "a".repeat(64);
    let mut response = identity;
    response["challenge"] = json!(challenge);
    response["readiness_scope"] = json!("operational");
    response["migration_ready"] = json!(true);
    response["probe"] = json!({"decision": {"complete": true}});
    write_private(
        &proof,
        &json!({
            "stage": "consumer", "job_id": f.state["job_id"],
            "request": {"challenge": challenge}, "response": response,
            "observed_at_unix_ms": instant_ms(),
        }),
    );
    f.paired["scheduler_consumer"] = pin(&proof);
    f.save_state();
    proof
}

#[test]
fn canonical_reconcile_can_settle_with_the_exact_live_original_scheduler() {
    let mut f = Recovery::new();
    retain_original_scheduler(&mut f);
    assert_eq!(f.call()["result"]["reconciled"], true);
}

#[test]
fn canonical_reconcile_requires_fresh_operational_evidence_for_the_original_scheduler() {
    for field in [
        "stale",
        "wrong_challenge",
        "incomplete",
        "changed_identity",
        "replaced_preflight",
    ] {
        let mut f = Recovery::new();
        let path = retain_original_scheduler(&mut f);
        let mut proof: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
        match field {
            "stale" => proof["observed_at_unix_ms"] = json!(1),
            "wrong_challenge" => proof["response"]["challenge"] = json!("b".repeat(64)),
            "incomplete" => proof["response"]["probe"]["decision"]["complete"] = json!(false),
            "changed_identity" => {
                f.paired["successor_scheduler_identity"]["listener"] = json!({"port": 9})
            }
            _ => {
                let replacement = f.state_path.with_file_name("replacement-preflight.json");
                fs::copy(
                    f.state_path.with_file_name("scheduler-preflight.json"),
                    &replacement,
                )
                .unwrap();
                f.paired["original_scheduler_preflight"] = pin(&replacement);
            }
        }
        write_private(&path, &proof);
        f.paired["scheduler_consumer"] = pin(&path);
        f.save_paired();
        assert_eq!(f.call()["ok"], false, "must refuse {field}");
        f.assert_unresolved();
    }
}

#[test]
fn canonical_reconcile_rejects_changed_state_binding_and_sealed_config() {
    for field in [
        "state",
        "binding",
        "config",
        "occupancy",
        "intent",
        "process-config",
    ] {
        let mut f = Recovery::new();
        match field {
            "state" => {
                let mut changed = f.state.clone();
                changed["phase"] = json!("installing");
                write_private(&f.state_path, &changed);
            }
            "binding" => {
                f.evidence["binding_sha256"] = json!("0".repeat(64));
                f.save_evidence();
            }
            "config" => {
                f.evidence["config_sha256"] = json!("0".repeat(64));
                f.save_evidence();
            }
            "occupancy" => {
                f.evidence["occupancy"]["sha256"] = json!("0".repeat(64));
                f.save_evidence();
            }
            "intent" => {
                let copy = f.f.root.join("foreign-intent.json");
                fs::copy(&f.intent_path, &copy).unwrap();
                f.evidence["guard_intent"] = pin(&copy);
                f.save_evidence();
            }
            _ => {
                f.evidence["process_config_sha256"] = json!("0".repeat(64));
                f.save_evidence();
            }
        }
        assert_eq!(f.call()["ok"], false, "must reject {field}");
        f.assert_unresolved();
    }
}
#[test]
fn canonical_reconcile_durable_receipt_repairs_only_its_original_binding() {
    let mut f = Recovery::new();
    let first = f.call();
    assert_eq!(first["ok"], true, "{first}");
    // Fixture-only crash window: terminal receipt exists, binding write was lost.
    fs::write(
        f.f.resource_dir().join("execution-binding.json"),
        &f.original_binding,
    )
    .unwrap();
    assert_eq!(f.call(), first);
    f.evidence["validated_at_unix_ms"] = json!(instant_ms() + 1);
    f.save_evidence();
    assert_eq!(f.call()["error"], "reconciliation_conflict");
    let binding: Value = serde_json::from_slice(
        &fs::read(f.f.resource_dir().join("execution-binding.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(binding["resolved_receipt"], first["result"]["receiptRef"]);
}
#[test]
fn canonical_reconcile_rejects_missing_successor_and_preserves_foreign_terminal_receipt() {
    let mut f = Recovery::new();
    f.paired["successor_scheduler_identity"]["process"]["pid"] = json!(2_000_000_000u32);
    f.save_paired();
    assert_eq!(f.call()["error"], "successor_not_live");
    f.assert_unresolved();
    let f = Recovery::new();
    let mut binding: Value = serde_json::from_slice(&f.original_binding).unwrap();
    binding["resolved_receipt"] = json!("foreign:terminal");
    write_private(&f.f.resource_dir().join("execution-binding.json"), &binding);
    assert_eq!(f.call()["error"], "different_terminal_receipt");
    let after: Value = serde_json::from_slice(
        &fs::read(f.f.resource_dir().join("execution-binding.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(after, binding);
}

#[test]
fn canonical_reconcile_preserves_an_exact_unknown_migration_hold() {
    let f = Recovery::new();
    let lease =
        json!({"fence":41,"owner":{"nativeSessionId":"foreign-owner"},"tokenHash":"0".repeat(64)});
    let archive = f.f.root.join("foreign-legacy-archive.json");
    let project = f.f.projects[0].to_string_lossy().to_string();
    let mut projects = serde_json::Map::new();
    projects.insert(project.clone(), json!({"lease":lease}));
    write_private(&archive, &json!({"version":1,"projects":projects}));
    fs::set_permissions(&archive, fs::Permissions::from_mode(0o400)).unwrap();
    let hold = f.f.resource_dir().join("migration-hold.json");
    write_private(
        &hold,
        &json!({"version":1,"kind":"herder-legacy-resource-quarantine",
        "epoch":"foreign-unknown","schema":f.f.authority.schema,"storage_id":f.f.authority.storage_id,
        "resource_ref":f.f.resource,"resource_revision":1,"source_project":project,"source_fence":41,
        "source_owner":lease["owner"],"source_token_hash":"0".repeat(64),
        "source_lease_sha256":Sha256::digest(serde_json::to_vec(&lease).unwrap()).iter().map(|b|format!("{b:02x}")).collect::<String>(),
        "archive":pin(&archive),"outcome":"unknown"}),
    );
    fs::set_permissions(&hold, fs::Permissions::from_mode(0o400)).unwrap();
    let before = fs::read(&hold).unwrap();
    assert_eq!(f.call()["error"], "migration_hold");
    assert_eq!(fs::read(&hold).unwrap(), before);
    f.assert_unresolved();
}
