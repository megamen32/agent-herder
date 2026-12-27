#[test]
fn historical_absence_stays_null_and_read_projection_does_not_create_metadata() {
    let f = Fixture::new();
    let before = fs::read(f.owner_path()).unwrap();
    let observed = f.observe();
    assert_eq!(
        observed.renewal.availability,
        ObservationAvailability::NoEvidence
    );
    assert!(observed.renewal.recorded.is_none());
    assert!(!observed.renewal.history_complete);
    assert_eq!(observed.hold_active, None);
    assert_eq!(observed.native_idle_blocked, None);
    assert_eq!(observed.next_action, NextAction::EndTurn);
    assert!(!f.dir().join(RENEWAL_OBSERVATIONS_FILE).exists());
    assert_eq!(fs::read(f.owner_path()).unwrap(), before);
    assert_eq!(
        observed.resources[0]
            .current_generation
            .as_ref()
            .unwrap()
            .claim_id,
        NONCE
    );
    assert_eq!(observed.resources[0].claim_generation_matches, Some(true));
    assert_eq!(observed.resources[0].claim_live, Some(true));
    assert!(observed.resources[0].remaining_ttl_ms.unwrap() <= 60_000);
    let gauges = process_diagnostics::list_gauges(&[json!({"diagnostics":observed})], true);
    assert_eq!(gauges.recorded_renewal_attempts, None);
    assert_eq!(gauges.lifetime_renewal_attempts, None);
    assert!(gauges.complete);
}

#[test]
fn renewal_results_keep_exact_generation_and_expiry_is_read_from_canonical_owner() {
    let f = Fixture::new();
    let mut hooks = f.hooks();
    hooks.before_spawn(&f.record).unwrap();
    hooks.tick(&f.record).unwrap();
    let current = f.current();
    let first = f.observe();
    let recorded = first.renewal.recorded.unwrap();
    assert_eq!(
        (
            recorded.history.attempt_count,
            recorded.history.success_count,
            recorded.history.failure_count
        ),
        (2, 2, 0)
    );
    let success = recorded.history.last_success.unwrap();
    assert_eq!(success.generation.claim_id, NONCE);
    assert_eq!(success.generation.principal_ref, "alice");
    assert_eq!(success.generation.resource_revision, 1);
    assert_eq!(success.renewed_expires_at, current.expires_at);
    let metadata = fs::metadata(f.dir().join(RENEWAL_OBSERVATIONS_FILE)).unwrap();
    assert_eq!(metadata.mode() & 0o777, 0o600);
    assert_eq!(metadata.nlink(), 1);
    f.expire();
    let before = fs::read(f.owner_path()).unwrap();
    let failure = hooks.tick(&f.record).unwrap_err();
    assert_eq!(failure.kind(), std::io::ErrorKind::TimedOut);
    let failed = f.observe();
    let telemetry = failed.renewal.recorded.unwrap();
    assert_eq!(
        (
            telemetry.history.attempt_count,
            telemetry.history.success_count,
            telemetry.history.failure_count
        ),
        (3, 2, 1)
    );
    assert_eq!(
        telemetry.history.last_failure.unwrap().reason,
        Some(DiagnosticError::TimedOut)
    );
    assert_eq!(failed.resources[0].claim_live, Some(false));
    assert_eq!(failed.resources[0].remaining_ttl_ms, Some(0));
    assert_eq!(fs::read(f.owner_path()).unwrap(), before);
    assert!(
        claim::read_execution_binding(
            &f.config.resources,
            &f.binding.resource_ref,
            Authorization::Authorized
        )
        .unwrap()
        .unwrap()
        .resolved_receipt
        .is_none()
    );
}

#[test]
fn telemetry_storage_failure_never_changes_success_or_canonical_error() {
    let f = Fixture::new();
    fs::create_dir(f.dir().join(RENEWAL_OBSERVATIONS_FILE)).unwrap();
    f.hooks().tick(&f.record).unwrap();
    assert_eq!(f.current().claim_id, NONCE);
    assert!(f.current().expires_at.is_some());
    assert_eq!(
        f.observe().renewal.availability,
        ObservationAvailability::Unavailable
    );
    f.expire();
    let before = fs::read(f.owner_path()).unwrap();
    assert_eq!(
        f.hooks().tick(&f.record).unwrap_err().kind(),
        std::io::ErrorKind::TimedOut
    );
    assert_eq!(fs::read(f.owner_path()).unwrap(), before);
}

#[test]
fn untrusted_observation_files_are_not_followed_repaired_or_used_as_authority() {
    for damage in ["identity", "json", "oversize", "symlink", "hardlink"] {
        let f = Fixture::new();
        f.hooks().tick(&f.record).unwrap();
        let path = f.dir().join(RENEWAL_OBSERVATIONS_FILE);
        let victim = f.root.join("unrelated-private-file");
        private(
            &victim,
            &json!({"secret":"never expose credential details"}),
        );
        let victim_before = fs::read(&victim).unwrap();
        match damage {
            "identity" => {
                let mut data: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                data["execution_ref"] = json!("execution-another");
                private(&path, &data);
            }
            "json" => fs::write(&path, b"credential=secret-not-json").unwrap(),
            "oversize" => fs::write(&path, vec![b'x'; 262_145]).unwrap(),
            "symlink" => {
                fs::remove_file(&path).unwrap();
                symlink(&victim, &path).unwrap();
            }
            "hardlink" => {
                fs::remove_file(&path).unwrap();
                fs::hard_link(&victim, &path).unwrap();
            }
            _ => unreachable!(),
        }
        let damaged = fs::symlink_metadata(&path).unwrap();
        f.hooks().tick(&f.record).unwrap();
        let observed = f.observe();
        assert_eq!(
            observed.renewal.availability,
            ObservationAvailability::Unavailable,
            "{damage}"
        );
        assert!(observed.renewal.recorded.is_none());
        assert_eq!(observed.resources[0].claim_live, Some(true));
        assert_eq!(fs::read(&victim).unwrap(), victim_before);
        assert_eq!(fs::symlink_metadata(&path).unwrap().ino(), damaged.ino());
        assert!(
            !serde_json::to_string(&observed)
                .unwrap()
                .contains("secret-not-json")
        );
    }
}
