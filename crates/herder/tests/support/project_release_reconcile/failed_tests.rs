use super::*;

#[test]
fn canonical_failed_reconcile_preserves_unknown_and_is_separate_from_positive_success() {
    let mut f = FailedRecovery::new();
    let state = fs::read(&f.inner.state_path).unwrap();
    let intent = fs::read(&f.inner.intent_path).unwrap();
    let owner = fs::read(f.inner.f.resource_dir().join("owner.json")).unwrap();
    let ledger = fs::read(&f.inner.f.ledger).unwrap();
    let first = f.inner.call();
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(first["result"]["outcome"], "failed");
    assert_eq!(first["result"]["operationalReadiness"], false);
    assert!(
        first["result"]["receiptPath"]
            .as_str()
            .unwrap()
            .ends_with(".failed-reconciliation.json")
    );
    assert!(
        first["result"]["receiptRef"]
            .as_str()
            .unwrap()
            .contains(":failed-reconciled:")
    );
    assert_eq!(fs::read(&f.inner.state_path).unwrap(), state);
    assert_eq!(fs::read(&f.inner.intent_path).unwrap(), intent);
    assert_eq!(
        fs::read(f.inner.f.resource_dir().join("owner.json")).unwrap(),
        owner
    );
    assert_eq!(fs::read(&f.inner.f.ledger).unwrap(), ledger);
    assert_eq!(f.inner.call(), first);
    f.inner.request["action"] = json!("reconcile_finished");
    f.inner.evidence["outcome"] = json!("candidate");
    f.inner.save_evidence();
    assert_eq!(f.inner.call()["error"], "different_terminal_receipt");
}
#[test]
fn canonical_failed_reconcile_requires_live_claim_but_repairs_same_durable_ack_after_expiry() {
    let f = FailedRecovery::new();
    f.inner.f.force_expired();
    assert_eq!(f.inner.call()["error"], "lease_expired");
    f.inner.assert_unresolved();
    let mut f = FailedRecovery::new();
    let first = f.inner.call();
    assert_eq!(first["ok"], true, "{first}");
    fs::write(
        f.inner.f.resource_dir().join("execution-binding.json"),
        &f.inner.original_binding,
    )
    .unwrap();
    f.inner.f.force_expired();
    assert_eq!(
        f.inner.call(),
        first,
        "durable decision must repair its ACK without a new effect"
    );
    f.inner.evidence["validated_at_unix_ms"] = json!(instant_ms() + 1);
    f.inner.save_evidence();
    assert_eq!(f.inner.call()["error"], "reconciliation_conflict");
}
#[test]
fn canonical_failed_reconcile_cross_refuses_ordinary_positive_and_mismatched_action() {
    for suffix in ["receipt.json", "reconciliation.json"] {
        let f = FailedRecovery::new();
        let guard: Value =
            serde_json::from_slice(&fs::read(&f.inner.intent_path).unwrap()).unwrap();
        let path = f
            .inner
            .intent_path
            .parent()
            .unwrap()
            .join(format!("{}.{suffix}", guard["guard_id"].as_str().unwrap()));
        write_private(&path, &json!({"preserved":"foreign-terminal"}));
        let before = fs::read(&path).unwrap();
        assert_eq!(f.inner.call()["error"], "different_terminal_receipt");
        assert_eq!(fs::read(&path).unwrap(), before);
        assert_eq!(
            fs::read(f.inner.f.resource_dir().join("execution-binding.json")).unwrap(),
            f.inner.original_binding
        );
    }
    let mut f = FailedRecovery::new();
    f.inner.request["action"] = json!("reconcile_finished");
    assert_eq!(f.inner.call()["ok"], false);
    f.inner.assert_unresolved();
    let mut positive = Recovery::new();
    positive.request["action"] = json!("reconcile_failed");
    assert_eq!(positive.call()["ok"], false);
    positive.assert_unresolved();
}
#[test]
fn canonical_failed_reconcile_rejects_nondefinitive_http_and_identity_changes() {
    for (pointer, value) in [
        ("/http_status", json!(401)),
        ("/http_status", json!(200)),
        ("/http_body_complete", json!(false)),
        ("/authenticated_request", json!(false)),
        ("/operational_readiness", json!(true)),
        ("/observed_at_unix_ms", json!(1)),
        ("/after/process/pid", json!(2_000_000_000u32)),
        ("/request/challenge", json!("foreign-challenge")),
        ("/response/error", json!("different_error")),
        ("/http_body_sha256", json!("0".repeat(64))),
    ] {
        let mut f = FailedRecovery::new();
        *f.failure.pointer_mut(pointer).unwrap() = value;
        f.save_failure();
        assert_eq!(f.inner.call()["ok"], false, "must reject {pointer}");
        f.inner.assert_unresolved();
    }
}
#[test]
fn canonical_failed_reconcile_requires_all_terminal_effect_evidence() {
    for field in [
        "complete",
        "install-provider",
        "source",
        "coordinator",
        "snapshot",
        "missing-native",
    ] {
        let mut f = FailedRecovery::new();
        match field {
            "complete" => f.effects["complete"] = json!(false),
            "install-provider" => {
                let path = PathBuf::from(f.effects["install"]["driver"]["path"].as_str().unwrap());
                let mut driver: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                driver["returncode"] = json!(1);
                write_private(&path, &driver);
                f.effects["install"]["driver"] = pin(&path);
            }
            "source" => {
                let path = PathBuf::from(f.effects["install"]["receipt"]["path"].as_str().unwrap());
                let mut receipt: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                receipt["source_commit"] = json!("f".repeat(40));
                write_private(&path, &receipt);
                f.effects["install"]["receipt"] = pin(&path);
            }
            "coordinator" => {
                let path =
                    PathBuf::from(f.effects["coordinator"]["driver"]["path"].as_str().unwrap());
                let mut driver: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                driver["phase"] = json!("awaiting_consumer");
                write_private(&path, &driver);
                f.effects["coordinator"]["driver"] = pin(&path);
            }
            "snapshot" => f.effects["original_state_snapshot"]["sha256"] = json!("0".repeat(64)),
            _ => {
                f.effects["native_restart"]
                    .as_object_mut()
                    .unwrap()
                    .remove("provider_result");
            }
        }
        f.save_effects();
        assert_eq!(f.inner.call()["ok"], false, "must reject {field}");
        f.inner.assert_unresolved();
    }
}
#[test]
fn canonical_failed_reconcile_requires_exact_terminal_repair_and_preserves_attempt() {
    let mut f = FailedRecovery::new();
    f.add_terminal_repair();
    let (intent_path, receipt_path) = f.repair_paths();
    let intent = fs::read(&intent_path).unwrap();
    let receipt = fs::read(&receipt_path).unwrap();
    let first = f.inner.call();
    assert_eq!(first["ok"], true, "{first}");
    assert_eq!(f.inner.call(), first);
    assert_eq!(fs::read(&intent_path).unwrap(), intent);
    assert_eq!(fs::read(&receipt_path).unwrap(), receipt);
}
#[test]
fn canonical_failed_reconcile_refuses_unknown_timed_out_or_nonzero_repairs() {
    for (pointer, value) in [
        ("/systemctl/spawned", json!(false)),
        ("/systemctl/exit_code", Value::Null),
        ("/systemctl/exit_code", json!(1)),
        ("/systemctl/signal", json!(9)),
        ("/systemctl/timed_out", json!(true)),
        ("/systemctl/error_code", json!("wait_failed")),
        ("/request_key", json!("another-request")),
    ] {
        let mut f = FailedRecovery::new();
        f.add_terminal_repair();
        f.change_repair_receipt(pointer, value);
        assert_eq!(f.inner.call()["ok"], false, "must reject {pointer}");
        f.inner.assert_unresolved();
    }
    for missing in ["receipt", "intent", "declaration"] {
        let mut f = FailedRecovery::new();
        f.add_terminal_repair();
        let (intent, receipt) = f.repair_paths();
        match missing {
            "receipt" => fs::remove_file(receipt).unwrap(),
            "intent" => fs::remove_file(intent).unwrap(),
            _ => {
                f.effects["repair"] = Value::Null;
                f.save_effects();
            }
        }
        assert_eq!(f.inner.call()["ok"], false, "must reject missing {missing}");
        f.inner.assert_unresolved();
    }
}
#[test]
fn canonical_failed_reconcile_preserves_exact_owner_and_execution_lock_boundaries() {
    for field in [
        "owner",
        "token",
        "fence",
        "target",
        "live-coordinator",
        "lock",
        "binding",
    ] {
        let mut f = FailedRecovery::new();
        let mut held = None;
        match field {
            "owner" => f.inner.request["proof"]["owner"]["nativeSessionId"] = json!("foreign"),
            "token" => f.inner.request["proof"]["token"] = json!("d".repeat(64)),
            "fence" => f.inner.request["proof"]["fence"] = json!(43),
            "target" => {
                f.inner.request["proof"]["deploymentTarget"]["unit"] = json!("foreign.service")
            }
            "live-coordinator" => {
                f.inner.evidence["coordinator"] = birth(std::process::id());
                f.inner.save_evidence();
            }
            "lock" => {
                held = Some(
                    TargetExecutionLock::try_acquire(
                        &f.inner.f.authority,
                        &f.inner.f.resource,
                        Authorization::Authorized,
                    )
                    .unwrap(),
                )
            }
            _ => {
                f.inner.evidence["binding_sha256"] = json!("0".repeat(64));
                f.inner.save_evidence();
            }
        }
        assert_eq!(f.inner.call()["ok"], false, "must reject {field}");
        f.inner.assert_unresolved();
        drop(held);
    }
}

#[test]
fn interrupted_before_switch_requires_empty_backup_and_reuses_failed_receipt() {
    let mut f = Recovery::new();
    let root = f.state_path.parent().unwrap().to_owned();
    let backup = root.join("backup");
    fs::create_dir(&backup).unwrap();
    fs::set_permissions(&backup, fs::Permissions::from_mode(0o700)).unwrap();
    let challenge = "a".repeat(64);
    let scheduler = f.paired["successor_scheduler_identity"].clone();
    let baseline = json!({"core":birth(std::process::id()),"compat":birth(std::process::id())});
    let native = root.join("baseline-consumer.json");
    let http = root.join("baseline-preflight.json");
    let now = instant_ms();
    write_private(
        &native,
        &json!({"job_id":f.state["job_id"],"method":"mcp_tools",
        "ref":"AgentHerder","challenge":challenge,"observed_at_unix_ms":now,
        "provider_operation_id":"test-consumer"}),
    );
    let mut response = scheduler.clone();
    response["challenge"] = json!(challenge);
    write_private(
        &http,
        &json!({"stage":"preflight","request":{"challenge":challenge},
        "response":response,"observed_at_unix_ms":now,"provider_operation_id":"test-scheduler"}),
    );
    f.state["challenge"] = json!(challenge);
    f.state["backup"] = json!(backup);
    f.state["error_type"] = json!("FileExistsError");
    f.state["baseline_runtime"] = baseline.clone();
    f.state["scheduler_identity"] = scheduler.clone();
    f.state["recovery_evidence"] = json!({"outcome":"baseline","runtime":baseline,
        "scheduler":{"identity":scheduler},"consumer_receipt_sha256":digest(&native),
        "scheduler_proof_sha256":digest(&http)});
    f.paired["validated_at_unix_ms"] = json!(now);
    f.evidence["validated_at_unix_ms"] = json!(now);
    for key in ["selector", "launcher"] {
        f.state[format!("{key}_before_sha256")] = f.state[format!("{key}_after_sha256")].clone();
        f.state[format!("{key}_after_sha256")] = json!("b".repeat(64));
    }
    f.paired["kind"] = json!("herder-paired-rollout-failed-reconciliation-v1");
    f.paired["failure_stage"] = json!("before_native_switch");
    f.paired["native_consumer"] = pin(&native);
    f.paired["scheduler_preflight"] = pin(&http);
    f.paired["outcome"] = json!("failed");
    f.evidence["outcome"] = json!("failed");
    f.request["action"] = json!("reconcile_failed");
    f.save_state();
    let artifact = backup.join("selector.before.json");
    write_private(&artifact, &json!({}));
    assert_eq!(f.call()["error"], "backup_has_install_artifacts");
    f.assert_unresolved();
    fs::remove_file(artifact).unwrap();
    let refreshed = instant_ms();
    for (path, hash_field) in [
        (&native, "consumer_receipt_sha256"),
        (&http, "scheduler_proof_sha256"),
    ] {
        let mut receipt: Value = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        receipt["observed_at_unix_ms"] = json!(refreshed);
        write_private(path, &receipt);
        f.state["recovery_evidence"][hash_field] = json!(digest(path));
    }
    f.paired["native_consumer"] = pin(&native);
    f.paired["scheduler_preflight"] = pin(&http);
    f.paired["validated_at_unix_ms"] = json!(refreshed);
    f.evidence["validated_at_unix_ms"] = json!(refreshed);
    f.save_state();
    let result = f.call();
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["result"]["operationalReadiness"], false);
    assert_eq!(f.call(), result);
}
