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
