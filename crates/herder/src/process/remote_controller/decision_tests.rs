use super::*;
use std::path::PathBuf;

#[test]
fn remote_tick_decision_table() {
    let handle = RemoteHandle {
        version: 1,
        controller_node_ref: "controller".into(),
        executor_node_ref: "executor".into(),
        executor_ref: "worker".into(),
        execution_ref: "execution".into(),
        controller_payload_hash: "controller-hash".into(),
        command_hash: "command-hash".into(),
        worker_sha256: "worker-hash".into(),
        endpoint_config_sha256: "config-hash".into(),
        nonce: "nonce".into(),
        root_device: 1,
        root_inode: 2,
        boot_id: "boot".into(),
        deadline_boot_ms: 10_000,
        deadline_unix_ms: 50_000,
    };
    let request = RemoteStartRequest {
        principal_ref: "principal".into(),
        session_ref: "session".into(),
        request_key: "request".into(),
        argv: vec!["/fixture/command".into()],
        cwd: PathBuf::from("/fixture"),
        deadline_unix_ms: handle.deadline_unix_ms,
        stop_grace_ms: 500,
        executor: RemoteExecutorConfig {
            executor_ref: handle.executor_ref.clone(),
            node_ref: handle.executor_node_ref.clone(),
            transport: RemoteTransportConfig {
                node_binary: PathBuf::from("/fixture/node"),
                node_sha256: "node-hash".into(),
                bridge: PathBuf::from("/fixture/bridge"),
                bridge_sha256: "bridge-hash".into(),
                fleet_mesh_config: PathBuf::from("/fixture/mesh"),
                credential_pin: "pin".into(),
                target: "fixture".into(),
            },
            worker: PathBuf::from("/fixture/worker"),
            worker_sha256: handle.worker_sha256.clone(),
            endpoint_config: PathBuf::from("/fixture/config"),
            endpoint_config_sha256: handle.endpoint_config_sha256.clone(),
            execution_root: PathBuf::from("/fixture/executions"),
            root_device: handle.root_device,
            root_inode: handle.root_inode,
            max_runtime_ms: 60_000,
            deadline_capability: RemoteDeadlineCapability::LinuxBootWatchdogV1,
        },
    };
    let record = ExecutionRecord {
        schema_version: 1,
        execution_ref: handle.execution_ref.clone(),
        node_ref: handle.controller_node_ref.clone(),
        principal_ref: request.principal_ref.clone(),
        session_ref: request.session_ref.clone(),
        request_key: request.request_key.clone(),
        payload_hash: handle.controller_payload_hash.clone(),
        request: ExecutionRequest::RemoteStart(request.clone()),
        state: ExecutionState::Prepared,
        created_at_unix_ms: 100,
        started_at_unix_ms: Some(200),
        heartbeat_at_unix_ms: None,
        worker: None,
        tree_scope: None,
        process: None,
        observed_members: vec![],
        root_exit: None,
        receipt: None,
        finalization_pending: false,
        finalization_error: None,
        observation_detail: None,
        io_progress: None,
    };
    let pending = RemoteObservation {
        handle: handle.clone(),
        observed_boot_id: handle.boot_id.clone(),
        observed_boot_ms: 1_000,
        snapshot: ExecutionSnapshot {
            record: record.clone(),
            observation: ExecutionObservation::Pending,
            confirmed_live: false,
            worker_lock_held: false,
            scratch: None,
        },
        source: serde_json::Value::Null,
    };
    let mut live = pending.clone();
    live.snapshot.confirmed_live = true;
    live.snapshot.observation = ExecutionObservation::ConfirmedLive;
    let receipt = CompletionReceipt {
        execution_ref: handle.execution_ref.clone(),
        node_ref: handle.executor_node_ref.clone(),
        reason: CompletionReason::Exited,
        started_at_unix_ms: Some(200),
        finished_at_unix_ms: 300,
        exit_code: Some(0),
        signal: None,
        descendant_failure: false,
        tree_complete: true,
        process_may_be_running: false,
        evidence_source: "fixture".into(),
        stdout_path: PathBuf::from("/fixture/stdout"),
        stderr_path: PathBuf::from("/fixture/stderr"),
        detail: None,
        io_result: None,
    };
    let mut terminal = pending.clone();
    terminal.snapshot.record.receipt = Some(receipt.clone());
    let mut invalid_request = record.clone();
    invalid_request.request = ExecutionRequest::Start(request.command());
    let mut different_boot = pending.clone();
    different_boot.observed_boot_id = "other-boot".into();
    let mut deadline_handle = handle.clone();
    deadline_handle.deadline_boot_ms = 2_500;
    let mut expired_handle = handle.clone();
    expired_handle.deadline_boot_ms = pending.observed_boot_ms;

    #[derive(Debug, PartialEq, Eq)]
    enum Expected {
        Prepare,
        Reconcile,
        Finish,
        ReadCancellation,
        Authorize,
        ReadPermitValidity,
        Renew,
        Cancel(bool, bool),
        Start(u64),
        ReadClock,
        Persist(ExecutionState, Option<u64>),
        Refuse(&'static str),
    }
    let cases = [
        (
            "missing handle prepares",
            RemoteTickFacts::Poll {
                record: &record,
                handle: None,
            },
            Expected::Prepare,
        ),
        (
            "existing handle reconciles",
            RemoteTickFacts::Poll {
                record: &record,
                handle: Some(&handle),
            },
            Expected::Reconcile,
        ),
        (
            "wrong request is refused",
            RemoteTickFacts::Poll {
                record: &invalid_request,
                handle: None,
            },
            Expected::Refuse("remote_controller_request_mismatch"),
        ),
        (
            "terminal precedes missing handle",
            RemoteTickFacts::Observed {
                observed: &terminal,
                handle: None,
            },
            Expected::Finish,
        ),
        (
            "observation needs handle",
            RemoteTickFacts::Observed {
                observed: &pending,
                handle: None,
            },
            Expected::Refuse("remote_handle_missing"),
        ),
        (
            "read cancellation after observation",
            RemoteTickFacts::Observed {
                observed: &pending,
                handle: Some(&handle),
            },
            Expected::ReadCancellation,
        ),
        (
            "explicit cancel",
            RemoteTickFacts::Cancellation {
                observed: &pending,
                handle: &handle,
                requested: true,
                can_start: true,
                start_dispatched: false,
            },
            Expected::Cancel(false, false),
        ),
        (
            "explicit cancel precedes live renewal",
            RemoteTickFacts::Cancellation {
                observed: &live,
                handle: &handle,
                requested: true,
                can_start: false,
                start_dispatched: true,
            },
            Expected::Cancel(false, false),
        ),
        (
            "resumed unstarted cannot start",
            RemoteTickFacts::Cancellation {
                observed: &pending,
                handle: &handle,
                requested: false,
                can_start: false,
                start_dispatched: false,
            },
            Expected::Cancel(false, false),
        ),
        (
            "fresh launch asks authorization",
            RemoteTickFacts::Cancellation {
                observed: &pending,
                handle: &handle,
                requested: false,
                can_start: true,
                start_dispatched: false,
            },
            Expected::Authorize,
        ),
        (
            "dispatched live only renews",
            RemoteTickFacts::Cancellation {
                observed: &live,
                handle: &handle,
                requested: false,
                can_start: false,
                start_dispatched: true,
            },
            Expected::Renew,
        ),
        (
            "uncertain start never replays",
            RemoteTickFacts::Cancellation {
                observed: &pending,
                handle: &handle,
                requested: false,
                can_start: true,
                start_dispatched: true,
            },
            Expected::Persist(ExecutionState::Unknown, None),
        ),
        (
            "authorization accepted",
            RemoteTickFacts::Authorization {
                handle: &handle,
                admitted: true,
            },
            Expected::ReadPermitValidity,
        ),
        (
            "authorization denied persists cancel",
            RemoteTickFacts::Authorization {
                handle: &handle,
                admitted: false,
            },
            Expected::Cancel(true, true),
        ),
        (
            "valid permit starts",
            RemoteTickFacts::Permit {
                observed: &pending,
                handle: &handle,
                valid_for_ms: 2_000,
            },
            Expected::Start(3_000),
        ),
        (
            "permit has maximum duration",
            RemoteTickFacts::Permit {
                observed: &pending,
                handle: &handle,
                valid_for_ms: u64::MAX,
            },
            Expected::Start(5_000),
        ),
        (
            "permit respects remote deadline",
            RemoteTickFacts::Permit {
                observed: &pending,
                handle: &deadline_handle,
                valid_for_ms: 2_000,
            },
            Expected::Start(2_500),
        ),
        (
            "zero authorization expires",
            RemoteTickFacts::Permit {
                observed: &pending,
                handle: &handle,
                valid_for_ms: 0,
            },
            Expected::Refuse("remote_start_authorization_expired"),
        ),
        (
            "changed boot rejects permit",
            RemoteTickFacts::Permit {
                observed: &different_boot,
                handle: &handle,
                valid_for_ms: 2_000,
            },
            Expected::Refuse("remote_start_permit_expired"),
        ),
        (
            "deadline boundary rejects permit",
            RemoteTickFacts::Permit {
                observed: &pending,
                handle: &expired_handle,
                valid_for_ms: 2_000,
            },
            Expected::Refuse("remote_start_permit_expired"),
        ),
        (
            "live tick error persists cancel",
            RemoteTickFacts::Renewal {
                handle: &handle,
                admitted: false,
            },
            Expected::Cancel(true, false),
        ),
        (
            "live renewal reads clock",
            RemoteTickFacts::Renewal {
                handle: &handle,
                admitted: true,
            },
            Expected::ReadClock,
        ),
        (
            "terminal action completes",
            RemoteTickFacts::Applied {
                observed: &terminal,
                authorization_denied: false,
            },
            Expected::Finish,
        ),
        (
            "terminal wins over authorization failure",
            RemoteTickFacts::Applied {
                observed: &terminal,
                authorization_denied: true,
            },
            Expected::Finish,
        ),
        (
            "denied unfinished cancel remains error",
            RemoteTickFacts::Applied {
                observed: &pending,
                authorization_denied: true,
            },
            Expected::Refuse("remote_start_authorization_unavailable"),
        ),
        (
            "live start reads clock",
            RemoteTickFacts::Applied {
                observed: &live,
                authorization_denied: false,
            },
            Expected::ReadClock,
        ),
        (
            "nonlive action stays unknown",
            RemoteTickFacts::Applied {
                observed: &pending,
                authorization_denied: false,
            },
            Expected::Persist(ExecutionState::Unknown, None),
        ),
        (
            "heartbeat uses provided clock",
            RemoteTickFacts::Clock {
                observed: &live,
                now_ms: 12_345,
            },
            Expected::Persist(ExecutionState::Running, Some(12_345)),
        ),
    ];
    for (name, facts, expected) in cases {
        let actual = match remote_tick_decision(facts) {
            RemoteTickDecision::Observe(RemoteAction::Prepare {
                controller_payload_hash,
                command,
            }) => {
                assert_eq!(controller_payload_hash, record.payload_hash, "{name}");
                assert_eq!(command, request.command(), "{name}");
                Expected::Prepare
            }
            RemoteTickDecision::Observe(RemoteAction::Reconcile { handle: actual }) => {
                assert_eq!(actual, handle, "{name}");
                Expected::Reconcile
            }
            RemoteTickDecision::Observe(other) => panic!("{name}: unexpected RPC {other:?}"),
            RemoteTickDecision::Finish(actual) => {
                assert_eq!(actual, receipt, "{name}");
                Expected::Finish
            }
            RemoteTickDecision::ReadCancellation => Expected::ReadCancellation,
            RemoteTickDecision::Authorize => Expected::Authorize,
            RemoteTickDecision::ReadPermitValidity => Expected::ReadPermitValidity,
            RemoteTickDecision::Renew => Expected::Renew,
            RemoteTickDecision::Cancel {
                handle: actual,
                persist_request,
                authorization_denied,
            } => {
                assert_eq!(actual, handle, "{name}");
                Expected::Cancel(persist_request, authorization_denied)
            }
            RemoteTickDecision::Start {
                handle: actual,
                permit,
            } => {
                assert_eq!(actual.execution_ref, handle.execution_ref, "{name}");
                assert_eq!(permit.boot_id, handle.boot_id, "{name}");
                assert_eq!(permit.observed_boot_ms, pending.observed_boot_ms, "{name}");
                assert!(permit.expires_boot_ms <= actual.deadline_boot_ms, "{name}");
                Expected::Start(permit.expires_boot_ms)
            }
            RemoteTickDecision::ReadClock => Expected::ReadClock,
            RemoteTickDecision::Persist {
                started_at_unix_ms,
                state,
                heartbeat_at_unix_ms,
                detail,
            } => {
                assert_eq!(started_at_unix_ms, record.started_at_unix_ms, "{name}");
                assert_eq!(
                    detail,
                    if state == ExecutionState::Running {
                        "verified remote execution is live; controller and executor identities remain distinct"
                    } else {
                        "remote execution is not proven live; no command replay and no lease renewal"
                    },
                    "{name}"
                );
                Expected::Persist(state, heartbeat_at_unix_ms)
            }
            RemoteTickDecision::Refuse(error) => {
                let Expected::Refuse(expected_error) = expected else {
                    panic!("{name}: unexpected error {error}")
                };
                assert_eq!(error.kind(), io::ErrorKind::InvalidData, "{name}");
                assert_eq!(error.to_string(), expected_error, "{name}");
                Expected::Refuse(expected_error)
            }
        };
        assert_eq!(actual, expected, "{name}");
    }
}
