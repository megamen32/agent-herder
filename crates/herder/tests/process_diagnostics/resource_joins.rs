#[test]
fn current_installed_authority_and_admin_grants_control_resource_join() {
    let f = Fixture::new();
    f.hooks().tick(&f.record).unwrap();
    let path = f.dir().join("bindings.json");
    let mut delegation: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let foreign = f.root.join("not-an-authority");
    delegation["authority"]["root"] = json!(foreign);
    private(&path, &delegation);
    let mismatch = f.observe();
    assert_eq!(
        mismatch.binding_set_availability,
        ObservationAvailability::Unavailable
    );
    assert_eq!(
        mismatch.binding_set_error,
        Some(DiagnosticError::PermissionDenied)
    );
    assert!(
        mismatch.resources.is_empty(),
        "join accepted a mismatched delegated authority"
    );
    assert!(!mismatch.resources_complete);
    assert!(!foreign.exists());
    let mut config = f.config.clone();
    config.administrators.clear();
    let observed = process_diagnostics::observe(
        &f.store,
        &f.snapshot(),
        &config,
        &PrincipalId("alice".into()),
        std::slice::from_ref(&f.binding),
        context("armed"),
        process::unix_millis().unwrap(),
    );
    assert_eq!(
        observed.renewal.availability,
        ObservationAvailability::Unauthorized
    );
    assert!(observed.renewal.recorded.is_none());
    assert_eq!(
        observed.binding_set_availability,
        ObservationAvailability::Unauthorized
    );
    assert!(observed.resources.is_empty());
    assert!(!observed.resources_complete);
}

#[test]
fn existing_binding_lock_serializes_counters_across_worker_instances() {
    let f = Fixture::new();
    std::thread::scope(|scope| {
        for _ in 0..8 {
            let f = &f;
            scope.spawn(move || f.hooks().tick(&f.record).unwrap());
        }
    });
    let observed = f.observe();
    let telemetry = observed.renewal.recorded.unwrap();
    assert_eq!(telemetry.history.attempt_count, 8);
    assert_eq!(telemetry.history.success_count, 8);
    assert_eq!(telemetry.history.failure_count, 0);
    assert_eq!(telemetry.resources.len(), 1);
    assert_eq!(telemetry.resources[0].history.attempt_count, 8);
    assert_eq!(f.current().claim_id, NONCE);
}

#[test]
fn late_binding_is_joined_without_changing_the_original_rule_or_renewing_on_read() {
    let mut f = Fixture::new();
    f.hooks().tick(&f.record).unwrap();
    let resource_ref = ResourceRef("late-build-slot".into());
    resource::register_or_update(
        &f.config.resources,
        ResourceDescriptor::new(
            resource_ref.clone(),
            ResourceScope::Global,
            ResourceKind::Device,
            "late-fixture".into(),
            f.config.resources.storage_id.0.clone(),
            None,
            0,
        ),
        Authorization::Authorized,
        None,
    )
    .unwrap();
    let now = claim::now_seconds().unwrap();
    let late_nonce = "fedcba98-7654-4321-8abc-fedcba987654";
    claim::claim(
        &f.config.resources,
        &resource_ref,
        Authorization::Authorized,
        ResourceClaim {
            resource_ref: resource_ref.clone(),
            principal_ref: "alice".into(),
            session_ref: Some(SessionRef("session-fixture".into())),
            claim_id: late_nonce.into(),
            purpose: "late diagnostic fixture".into(),
            acquired_at: format!("unix-seconds:{now}"),
            expires_at: Some(format!("unix-seconds:{}", now + 60)),
        },
    )
    .unwrap();
    let late = ProcessLeaseBinding {
        resource_ref: resource_ref.clone(),
        claim_id: late_nonce.into(),
        revision: 1,
        ttl_seconds: 10,
        on_exit: ProcessLeaseExit::Release,
        handback_seconds: None,
    };
    // This is the existing admission fixture: the test process supplies a real
    // immutable birth identity and held worker lock. No child command is started.
    let worker_lock = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .open(f.dir().join("worker.lock"))
        .unwrap();
    worker_lock.lock().unwrap();
    let identity = process::capture_process(std::process::id(), f.store.node_ref()).unwrap();
    f.record.worker = Some(identity.clone());
    f.record.process = Some(identity);
    f.record.state = ExecutionState::Running;
    f.record.started_at_unix_ms = Some(process::unix_millis().unwrap());
    f.record.heartbeat_at_unix_ms = f.record.started_at_unix_ms;
    private(&f.dir().join("record.json"), &f.record);
    assert!(f.snapshot().confirmed_live);
    add_delegation(&f.store, &f.record.execution_ref, "alice", late).unwrap();
    let owner_path = f
        .config
        .resources
        .root
        .join("resources")
        .join(&resource_ref.0)
        .join("owner.json");
    let before = fs::read(&owner_path).unwrap();
    let observed = f.observe();
    assert_eq!(observed.resources_scope, "current_validated_delegation");
    assert_eq!(
        observed.binding_set_availability,
        ObservationAvailability::Available
    );
    assert!(observed.resources_complete);
    assert_eq!(
        observed.resources.len(),
        2,
        "late delegation was omitted by the original single-binding rule"
    );
    let joined = observed
        .resources
        .iter()
        .find(|r| r.expected_generation.resource_ref == resource_ref)
        .unwrap();
    assert_eq!(
        joined.current_generation.as_ref().unwrap().claim_id,
        late_nonce
    );
    assert_eq!(joined.claim_generation_matches, Some(true));
    assert_eq!(joined.execution_binding_matches, Some(true));
    assert_eq!(
        fs::read(&owner_path).unwrap(),
        before,
        "diagnostic read changed the late claim"
    );
}

#[test]
fn missing_or_untrusted_current_delegation_never_looks_like_a_complete_rule_only_join() {
    for damage in [
        "missing",
        "json",
        "oversize",
        "symlink",
        "hardlink",
        "principal",
        "omitted-binding",
    ] {
        let f = Fixture::new();
        let path = f.dir().join("bindings.json");
        let before = fs::read(f.owner_path()).unwrap();
        let victim = f.root.join("unrelated");
        private(&victim, &json!({"secret":"private-credential"}));
        match damage {
            "missing" => fs::remove_file(&path).unwrap(),
            "json" => fs::write(&path, "private-credential-invalid-json").unwrap(),
            "oversize" => fs::write(&path, vec![b'x'; 262_145]).unwrap(),
            "symlink" => {
                fs::remove_file(&path).unwrap();
                symlink(&victim, &path).unwrap();
            }
            "hardlink" => {
                fs::remove_file(&path).unwrap();
                fs::hard_link(&victim, &path).unwrap();
            }
            "principal" | "omitted-binding" => {
                let mut d: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
                if damage == "principal" {
                    d["principal_ref"] = json!("mallory");
                } else {
                    d["bindings"] = json!([]);
                }
                private(&path, &d);
            }
            _ => unreachable!(),
        }
        let observed = f.observe();
        assert_ne!(
            observed.binding_set_availability,
            ObservationAvailability::Available,
            "{damage}"
        );
        assert!(!observed.resources_complete, "{damage}");
        assert!(observed.resources.is_empty(), "{damage}");
        assert_eq!(fs::read(f.owner_path()).unwrap(), before);
        assert!(
            !serde_json::to_string(&observed)
                .unwrap()
                .contains("private-credential")
        );
    }
}
