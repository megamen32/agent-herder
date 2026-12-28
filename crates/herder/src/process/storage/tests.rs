    use super::*;

    #[test]
    fn lost_supervisor_decision_table() {
        let facts = LostSupervisorFacts {
            request: LostSupervisorRequest::Start,
            state: ExecutionState::Running,
            has_receipt: false,
            worker_lock_held: false,
            worker: WorkerObservation::Observed(ProcessObservation::Gone),
            scope: Some(LostSupervisorScope {
                rebooted: false,
                empty: false,
            }),
        };
        let positive_scope = Some(LostSupervisorScope {
            rebooted: true,
            empty: true,
        });
        let mut cases = vec![
            (
                "missing worker stays unchanged",
                LostSupervisorFacts {
                    worker: WorkerObservation::Missing,
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::Keep,
            ),
            (
                "worker must be observed before scope",
                LostSupervisorFacts {
                    worker: WorkerObservation::NotObserved,
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::ObserveWorker,
            ),
            (
                "live worker stays unchanged",
                LostSupervisorFacts {
                    worker: WorkerObservation::Observed(ProcessObservation::Alive),
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::Keep,
            ),
            (
                "unproven worker identity stays unchanged",
                LostSupervisorFacts {
                    worker: WorkerObservation::Observed(ProcessObservation::Unknown),
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::Keep,
            ),
            (
                "gone worker requires scope observations",
                LostSupervisorFacts {
                    scope: None,
                    ..facts
                },
                LostSupervisorDecision::ObserveScope,
            ),
            (
                "gone without kernel evidence is unknown",
                facts,
                LostSupervisorDecision::MarkUnknown,
            ),
            (
                "changed boot proves local scope ended",
                LostSupervisorFacts {
                    scope: Some(LostSupervisorScope {
                        rebooted: true,
                        empty: false,
                    }),
                    ..facts
                },
                LostSupervisorDecision::FinishObservationLost(LostSupervisorEvidence::BootChanged),
            ),
            (
                "empty owned scope proves local scope ended",
                LostSupervisorFacts {
                    scope: Some(LostSupervisorScope {
                        rebooted: false,
                        empty: true,
                    }),
                    ..facts
                },
                LostSupervisorDecision::FinishObservationLost(
                    LostSupervisorEvidence::EmptyOwnedScope,
                ),
            ),
            (
                "boot evidence keeps precedence when both are proven",
                LostSupervisorFacts {
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::FinishObservationLost(LostSupervisorEvidence::BootChanged),
            ),
            (
                "attach still observes scope after worker loss",
                LostSupervisorFacts {
                    request: LostSupervisorRequest::Attach,
                    scope: None,
                    ..facts
                },
                LostSupervisorDecision::ObserveScope,
            ),
        ];
        for (rebooted, empty) in [(false, false), (true, false), (false, true), (true, true)] {
            cases.push((
                "an attachment cannot prove its whole tree ended",
                LostSupervisorFacts {
                    request: LostSupervisorRequest::Attach,
                    scope: Some(LostSupervisorScope { rebooted, empty }),
                    ..facts
                },
                LostSupervisorDecision::MarkUnknown,
            ));
        }
        for state in [
            ExecutionState::Starting,
            ExecutionState::Running,
            ExecutionState::Unknown,
        ] {
            cases.push((
                "every active state remains uncertain without evidence",
                LostSupervisorFacts { state, ..facts },
                LostSupervisorDecision::MarkUnknown,
            ));
            cases.push((
                "every active state may finish with exact local evidence",
                LostSupervisorFacts {
                    state,
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::FinishObservationLost(LostSupervisorEvidence::BootChanged),
            ));
            for request in [LostSupervisorRequest::Start, LostSupervisorRequest::Attach] {
                cases.push((
                    "held worker lock forbids transition or probing",
                    LostSupervisorFacts {
                        state,
                        request,
                        worker_lock_held: true,
                        scope: positive_scope,
                        ..facts
                    },
                    LostSupervisorDecision::Keep,
                ));
                cases.push((
                    "a receipt forbids transition or probing",
                    LostSupervisorFacts {
                        state,
                        request,
                        has_receipt: true,
                        scope: positive_scope,
                        ..facts
                    },
                    LostSupervisorDecision::Keep,
                ));
            }
        }
        for state in [
            ExecutionState::Prepared,
            ExecutionState::Starting,
            ExecutionState::Running,
            ExecutionState::Finished,
            ExecutionState::Unknown,
        ] {
            cases.push((
                "local evidence cannot finish a remote execution",
                LostSupervisorFacts {
                    state,
                    request: LostSupervisorRequest::RemoteStart,
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::Keep,
            ));
        }
        for state in [ExecutionState::Prepared, ExecutionState::Finished] {
            cases.push((
                "inactive state forbids transition or probing",
                LostSupervisorFacts {
                    state,
                    scope: positive_scope,
                    ..facts
                },
                LostSupervisorDecision::Keep,
            ));
        }
        for (name, facts, expected) in cases {
            assert_eq!(
                lost_supervisor_decision(facts),
                expected,
                "{name}: {facts:?}"
            );
        }
    }

    #[test]
    fn replacing_a_record_keeps_an_open_private_snapshot_valid() {
        let dir = std::env::temp_dir().join(format!(
            "herder-snapshot-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        create_directory(&dir).unwrap();
        let path = dir.join("record.json");
        atomic_json(&path, &serde_json::json!({"generation": 1})).unwrap();
        let mut snapshot = OpenOptions::new().read(true).open(&path).unwrap();
        atomic_json(&path, &serde_json::json!({"generation": 2})).unwrap();
        assert_eq!(snapshot.metadata().unwrap().nlink(), 0);
        verify_private_file(&snapshot, true).unwrap();
        assert!(verify_private_file(&snapshot, false).is_err());
        let mut old = String::new();
        snapshot.read_to_string(&mut old).unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&old).unwrap()["generation"],
            1
        );
        assert_eq!(
            read_json::<serde_json::Value>(&path).unwrap()["generation"],
            2
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn unlaunched_record_proof_table() {
        let base = unlaunched_record();
        let identity = unlaunched_identity();
        let mut cases: Vec<(&str, ExecutionRecord, UnlaunchedRecordProof)> = vec![
            (
                "a pristine preparation may be cancelled",
                base.clone(),
                UnlaunchedRecordProof::MayBeCancelled,
            ),
            (
                "an attachment never proves no effect",
                ExecutionRecord {
                    request: ExecutionRequest::Attach(unlaunched_attach(&identity)),
                    ..base.clone()
                },
                UnlaunchedRecordProof::NotProven,
            ),
            (
                "a terminal receipt is already terminal",
                ExecutionRecord {
                    receipt: Some(unlaunched_receipt()),
                    ..base.clone()
                },
                UnlaunchedRecordProof::AlreadyTerminal,
            ),
            (
                "a terminal receipt outranks the prepared state",
                ExecutionRecord {
                    state: ExecutionState::Running,
                    receipt: Some(unlaunched_receipt()),
                    ..base.clone()
                },
                UnlaunchedRecordProof::AlreadyTerminal,
            ),
            (
                "a known worker forbids cancellation",
                ExecutionRecord {
                    worker: Some(identity.clone()),
                    ..base.clone()
                },
                UnlaunchedRecordProof::NotProven,
            ),
            (
                "a known tree scope forbids cancellation",
                ExecutionRecord {
                    tree_scope: Some(ProcessTreeScope::LinuxCgroup(LinuxCgroupScope {
                        cgroup_path: PathBuf::from("/owned/cgroup"),
                        device: 1,
                        inode: 2,
                        boot_id: "boot".into(),
                    })),
                    ..base.clone()
                },
                UnlaunchedRecordProof::NotProven,
            ),
            (
                "a known process forbids cancellation",
                ExecutionRecord {
                    process: Some(identity.clone()),
                    ..base.clone()
                },
                UnlaunchedRecordProof::NotProven,
            ),
            (
                "a start time forbids cancellation",
                ExecutionRecord {
                    started_at_unix_ms: Some(200),
                    ..base.clone()
                },
                UnlaunchedRecordProof::NotProven,
            ),
            (
                "a heartbeat forbids cancellation",
                ExecutionRecord {
                    heartbeat_at_unix_ms: Some(300),
                    ..base.clone()
                },
                UnlaunchedRecordProof::NotProven,
            ),
            (
                "a root exit forbids cancellation",
                ExecutionRecord {
                    root_exit: Some(ProcessExit {
                        exit_code: Some(0),
                        signal: None,
                    }),
                    ..base.clone()
                },
                UnlaunchedRecordProof::NotProven,
            ),
            (
                "an observed member forbids cancellation",
                ExecutionRecord {
                    observed_members: vec![identity.clone()],
                    ..base.clone()
                },
                UnlaunchedRecordProof::NotProven,
            ),
        ];
        for state in [
            ExecutionState::Starting,
            ExecutionState::Running,
            ExecutionState::Finished,
            ExecutionState::Unknown,
        ] {
            cases.push((
                "an active state forbids cancellation",
                ExecutionRecord {
                    state,
                    ..base.clone()
                },
                UnlaunchedRecordProof::NotProven,
            ));
        }
        for (name, record, expected) in cases {
            assert_eq!(
                unlaunched_record_proof(&record),
                expected,
                "{name}: {record:?}"
            );
        }
    }

    #[test]
    fn unlaunched_cancellation_table() {
        let base = unlaunched_record();
        let identity = unlaunched_identity();
        let cases = [
            (
                "a cancelled attempt reports its cancellation",
                UnlaunchedOutcome::Cancelled,
                unlaunched_snapshot(base.clone()),
                CancellationKind::Cancelled,
            ),
            (
                "a terminal attempt reports its terminal receipt",
                UnlaunchedOutcome::AlreadyTerminal,
                unlaunched_snapshot(base.clone()),
                CancellationKind::AlreadyTerminal,
            ),
            (
                "an unproven attempt with a terminal receipt is already terminal",
                UnlaunchedOutcome::NotProven,
                unlaunched_snapshot(ExecutionRecord {
                    receipt: Some(unlaunched_receipt()),
                    ..base.clone()
                }),
                CancellationKind::AlreadyTerminal,
            ),
            (
                "an unproven attempt without a receipt stays unproven",
                UnlaunchedOutcome::NotProven,
                unlaunched_snapshot(base.clone()),
                CancellationKind::NotProven,
            ),
            (
                "an attached attempt never gains no-effect proof",
                UnlaunchedOutcome::NotProven,
                unlaunched_snapshot(ExecutionRecord {
                    request: ExecutionRequest::Attach(unlaunched_attach(&identity)),
                    ..base.clone()
                }),
                CancellationKind::NotProven,
            ),
            (
                "an attached terminal record never gains no-effect proof",
                UnlaunchedOutcome::NotProven,
                unlaunched_snapshot(ExecutionRecord {
                    request: ExecutionRequest::Attach(unlaunched_attach(&identity)),
                    receipt: Some(unlaunched_receipt()),
                    ..base.clone()
                }),
                CancellationKind::NotProven,
            ),
        ];
        for (name, outcome, snapshot, expected) in cases {
            assert_eq!(
                cancellation_kind(&unlaunched_cancellation(outcome, snapshot)),
                expected,
                "{name}"
            );
        }
    }

    #[derive(Debug, PartialEq, Eq)]
    enum CancellationKind {
        Cancelled,
        AlreadyTerminal,
        NotProven,
    }

    fn cancellation_kind(value: &UnlaunchedCancellation) -> CancellationKind {
        match value {
            UnlaunchedCancellation::Cancelled(_) => CancellationKind::Cancelled,
            UnlaunchedCancellation::AlreadyTerminal(_) => CancellationKind::AlreadyTerminal,
            UnlaunchedCancellation::NotProven(_) => CancellationKind::NotProven,
        }
    }

    fn unlaunched_record() -> ExecutionRecord {
        ExecutionRecord {
            schema_version: 1,
            execution_ref: "execution".into(),
            node_ref: "node".into(),
            principal_ref: "principal".into(),
            session_ref: "session".into(),
            request_key: "request".into(),
            payload_hash: "payload".into(),
            request: ExecutionRequest::Start(StartRequest {
                principal_ref: "principal".into(),
                session_ref: "session".into(),
                request_key: "request".into(),
                argv: vec!["/bin/true".into()],
                cwd: PathBuf::from("/owned/work"),
                deadline_unix_ms: None,
                stop_grace_ms: 2_000,
                scratch: None,
                io: None,
            }),
            state: ExecutionState::Prepared,
            created_at_unix_ms: 100,
            started_at_unix_ms: None,
            heartbeat_at_unix_ms: None,
            worker: None,
            tree_scope: None,
            process: None,
            observed_members: Vec::new(),
            root_exit: None,
            receipt: None,
            finalization_pending: false,
            finalization_error: None,
            observation_detail: None,
            io_progress: None,
        }
    }

    fn unlaunched_attach(identity: &ProcessIdentity) -> AttachRequest {
        AttachRequest {
            principal_ref: "principal".into(),
            session_ref: "session".into(),
            request_key: "request".into(),
            process: identity.clone(),
            deadline_unix_ms: None,
        }
    }

    fn unlaunched_identity() -> ProcessIdentity {
        ProcessIdentity {
            node_ref: "node".into(),
            boot_id: "boot".into(),
            pid: 42,
            start_ticks: 7,
        }
    }

    fn unlaunched_receipt() -> CompletionReceipt {
        CompletionReceipt {
            execution_ref: "execution".into(),
            node_ref: "node".into(),
            reason: CompletionReason::Cancelled,
            started_at_unix_ms: None,
            finished_at_unix_ms: 200,
            exit_code: None,
            signal: None,
            descendant_failure: false,
            tree_complete: true,
            process_may_be_running: false,
            evidence_source: "fixture".into(),
            stdout_path: PathBuf::from("/fixture/stdout"),
            stderr_path: PathBuf::from("/fixture/stderr"),
            detail: None,
            io_result: None,
        }
    }

    fn unlaunched_snapshot(record: ExecutionRecord) -> ExecutionSnapshot {
        ExecutionSnapshot {
            record,
            observation: ExecutionObservation::Pending,
            confirmed_live: false,
            worker_lock_held: false,
            scratch: None,
        }
    }
