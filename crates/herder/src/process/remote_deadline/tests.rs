use super::*;

#[test]
fn deadline_admission_decision_table() {
    let permit = StartPermit {
        boot_id: "boot".into(),
        observed_boot_ms: 1_000,
        expires_boot_ms: 2_000,
    };
    let other_boot_permit = StartPermit {
        boot_id: "next-boot".into(),
        ..permit.clone()
    };
    let scope = LinuxCgroupScope {
        cgroup_path: "/sys/fs/cgroup/herder-process-example.service".into(),
        device: 1,
        inode: 2,
        boot_id: "boot".into(),
    };
    let tree_scope = ProcessTreeScope::LinuxCgroup(scope.clone());
    let other_scope = ProcessTreeScope::DarwinCoalition(DarwinCoalitionScope {
        coalition_id: 1,
        boot_id: "boot".into(),
        launchd_domain: "example".into(),
        launchd_label: "example".into(),
    });
    let handle = RemoteHandle {
        version: 1,
        controller_node_ref: "controller".into(),
        executor_node_ref: "executor".into(),
        executor_ref: "example".into(),
        execution_ref: "example".into(),
        controller_payload_hash: "a".repeat(64),
        command_hash: "b".repeat(64),
        worker_sha256: "c".repeat(64),
        endpoint_config_sha256: "d".repeat(64),
        nonce: "e".repeat(64),
        root_device: 1,
        root_inode: 2,
        boot_id: "boot".into(),
        deadline_boot_ms: 10_000,
        deadline_unix_ms: 20_000,
    };
    let desired = DeadlineState {
        version: 1,
        handle: handle.clone(),
        scope: scope.clone(),
        worker: "/example/worker".into(),
        worker_sha256: handle.worker_sha256.clone(),
    };
    let mut changed_state = desired.clone();
    changed_state.scope.inode += 1;
    let ready = Ready {
        state_digest: "digest".into(),
        watchdog: ProcessIdentity {
            node_ref: "executor".into(),
            boot_id: "boot".into(),
            pid: 7,
            start_ticks: 11,
        },
    };
    let mut wrong_digest = ready.clone();
    wrong_digest.state_digest = "different".into();
    let mut wrong_node = ready.clone();
    wrong_node.watchdog.node_ref = "other-node".into();
    let mut wrong_boot = ready.clone();
    wrong_boot.watchdog.boot_id = "other-boot".into();

    use DeadlineAdmissionFacts as Facts;
    let permit_facts = |permit, boot_id, scope| Facts::Permit {
        permit,
        boot_id,
        handle: &handle,
        scope,
    };
    let ready_facts = |ready| Facts::Ready {
        ready,
        digest: "digest",
        node_ref: "executor",
        boot_id: "boot",
    };
    let recheck_facts = Facts::RecheckPermit {
        permit: &permit,
        boot_id: "boot",
        deadline_boot_ms: handle.deadline_boot_ms,
    };
    let cases = [
        ("local", 0, Facts::Origin(false), Ok("admit")),
        ("remote", 0, Facts::Origin(true), Ok("validate_remote")),
        (
            "permit before observation",
            999,
            permit_facts(&permit, "boot", Some(&tree_scope)),
            Err((io::ErrorKind::InvalidData, "remote_start_permit_expired")),
        ),
        (
            "permit at observation",
            1_000,
            permit_facts(&permit, "boot", Some(&tree_scope)),
            Ok("prepare_scope"),
        ),
        (
            "permit before expiry",
            1_999,
            permit_facts(&permit, "boot", Some(&tree_scope)),
            Ok("prepare_scope"),
        ),
        (
            "permit at expiry",
            2_000,
            permit_facts(&permit, "boot", Some(&tree_scope)),
            Err((io::ErrorKind::InvalidData, "remote_start_permit_expired")),
        ),
        (
            "permit checked before changed boot",
            1_000,
            permit_facts(&permit, "next-boot", Some(&tree_scope)),
            Err((io::ErrorKind::InvalidData, "remote_start_permit_expired")),
        ),
        (
            "boot changed",
            1_000,
            permit_facts(&other_boot_permit, "next-boot", Some(&tree_scope)),
            Err((io::ErrorKind::InvalidData, "remote_boot_changed")),
        ),
        (
            "missing scope",
            1_000,
            permit_facts(&permit, "boot", None),
            Err((
                io::ErrorKind::Unsupported,
                "remote_private_cgroup_unavailable",
            )),
        ),
        (
            "non-linux scope",
            1_000,
            permit_facts(&permit, "boot", Some(&other_scope)),
            Err((
                io::ErrorKind::Unsupported,
                "remote_private_cgroup_unavailable",
            )),
        ),
        (
            "missing state",
            0,
            Facts::State {
                previous: Err(io::Error::from(io::ErrorKind::NotFound)),
                desired: &desired,
            },
            Ok("persist_state"),
        ),
        (
            "matching state",
            0,
            Facts::State {
                previous: Ok(desired.clone()),
                desired: &desired,
            },
            Ok("retain_state"),
        ),
        (
            "different state",
            0,
            Facts::State {
                previous: Ok(changed_state),
                desired: &desired,
            },
            Err((
                io::ErrorKind::InvalidData,
                "remote_deadline_identity_changed",
            )),
        ),
        (
            "unreadable state",
            0,
            Facts::State {
                previous: Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    "state denied",
                )),
                desired: &desired,
            },
            Err((io::ErrorKind::PermissionDenied, "state denied")),
        ),
        (
            "no ready observation",
            0,
            ready_facts(None),
            Ok("await_readiness"),
        ),
        (
            "different ready digest",
            0,
            ready_facts(Some(&wrong_digest)),
            Ok("await_readiness"),
        ),
        (
            "different watchdog node",
            0,
            ready_facts(Some(&wrong_node)),
            Ok("await_readiness"),
        ),
        (
            "different watchdog boot",
            0,
            ready_facts(Some(&wrong_boot)),
            Ok("await_readiness"),
        ),
        (
            "matching ready identity",
            0,
            ready_facts(Some(&ready)),
            Ok("observe_watchdog"),
        ),
        (
            "live watchdog",
            0,
            Facts::Watchdog(ProcessObservation::Alive),
            Ok("inspect_lock"),
        ),
        (
            "gone watchdog",
            0,
            Facts::Watchdog(ProcessObservation::Gone),
            Ok("await_readiness"),
        ),
        (
            "unknown watchdog",
            0,
            Facts::Watchdog(ProcessObservation::Unknown),
            Ok("await_readiness"),
        ),
        (
            "held watchdog lock",
            0,
            Facts::Lock(true),
            Ok("recheck_permit"),
        ),
        (
            "free watchdog lock",
            0,
            Facts::Lock(false),
            Ok("await_readiness"),
        ),
        ("ready with valid permit", 1_999, recheck_facts, Ok("admit")),
        (
            "delayed ready at permit expiry",
            2_000,
            Facts::RecheckPermit {
                permit: &permit,
                boot_id: "boot",
                deadline_boot_ms: handle.deadline_boot_ms,
            },
            Err((io::ErrorKind::InvalidData, "remote_start_permit_expired")),
        ),
        (
            "before acknowledgement deadline",
            0,
            Facts::Waiting(Duration::from_millis(1_999)),
            Ok("await_readiness"),
        ),
        (
            "at acknowledgement deadline",
            0,
            Facts::Waiting(Duration::from_secs(2)),
            Err((
                io::ErrorKind::Unsupported,
                "remote_deadline_ack_unavailable",
            )),
        ),
    ];
    for (name, now_boot_ms, facts, expected) in cases {
        let actual = match deadline_admission_decision(now_boot_ms, facts) {
            DeadlineAdmissionDecision::Admit => Ok("admit"),
            DeadlineAdmissionDecision::ValidateRemote => Ok("validate_remote"),
            DeadlineAdmissionDecision::PrepareScope(actual) => {
                assert_eq!(actual, scope, "{name}");
                Ok("prepare_scope")
            }
            DeadlineAdmissionDecision::PersistState => Ok("persist_state"),
            DeadlineAdmissionDecision::RetainState => Ok("retain_state"),
            DeadlineAdmissionDecision::ObserveWatchdog(actual) => {
                assert_eq!(actual, ready.watchdog, "{name}");
                Ok("observe_watchdog")
            }
            DeadlineAdmissionDecision::InspectLock => Ok("inspect_lock"),
            DeadlineAdmissionDecision::RecheckPermit => Ok("recheck_permit"),
            DeadlineAdmissionDecision::AwaitReadiness => Ok("await_readiness"),
            DeadlineAdmissionDecision::Reject(error) => Err((error.kind(), error.to_string())),
        };
        assert_eq!(
            actual,
            expected.map_err(|(kind, code)| (kind, code.to_owned())),
            "{name}"
        );
    }
}

#[test]
fn local_admission_leaves_remote_deadline_state_absent() {
    let home = tempfile::TempDir::new().unwrap();
    let store = ExecutionStore::open(home.path().join("store"), "local-node").unwrap();
    let record = store
        .prepare_start(StartRequest {
            scratch: None,
            io: None,
            principal_ref: "test-owner".into(),
            session_ref: "test-session".into(),
            request_key: "local-admission".into(),
            argv: vec!["/bin/true".into()],
            cwd: home.path().canonicalize().unwrap(),
            deadline_unix_ms: None,
            stop_grace_ms: 200,
        })
        .unwrap();

    admit(&store, &record).unwrap();

    let dir = store.execution_directory(&record.execution_ref).unwrap();
    for name in [
        "remote-start-permit.json",
        "remote-deadline.json",
        "remote-deadline-ready.json",
    ] {
        assert!(!dir.join(name).exists(), "unexpected remote state: {name}");
    }
}
