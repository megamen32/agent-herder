use crate::process::{remote::*, *};
use std::path::PathBuf;

pub(super) fn config() -> RemoteEndpointConfig {
    RemoteEndpointConfig {
        version: REMOTE_VERSION,
        controller_node_ref: "controller-node".into(),
        executor_ref: "fixture-executor".into(),
        node_ref: "executor-node".into(),
        worker: PathBuf::from("/bin/true"),
        worker_sha256: "b".repeat(64),
        execution_root: PathBuf::from("/fixture/store"),
        root_device: 7,
        root_inode: 11,
        max_runtime_ms: 1_000,
        deadline_capability: RemoteDeadlineCapability::LinuxBootWatchdogV1,
    }
}

pub(super) fn command() -> StartRequest {
    StartRequest {
        principal_ref: "principal".into(),
        session_ref: "session".into(),
        request_key: "request".into(),
        argv: vec!["/bin/true".into()],
        cwd: PathBuf::from("/fixture"),
        deadline_unix_ms: Some(2_000),
        stop_grace_ms: 100,
        scratch: None,
        io: None,
    }
}

pub(super) fn handle(config: &RemoteEndpointConfig) -> RemoteHandle {
    RemoteHandle {
        version: REMOTE_VERSION,
        controller_node_ref: config.controller_node_ref.clone(),
        executor_node_ref: config.node_ref.clone(),
        executor_ref: config.executor_ref.clone(),
        execution_ref: "exec-fixture".into(),
        controller_payload_hash: "c".repeat(64),
        command_hash: "f".repeat(64),
        nonce: "e".repeat(64),
        worker_sha256: config.worker_sha256.clone(),
        endpoint_config_sha256: "d".repeat(64),
        root_device: config.root_device,
        root_inode: config.root_inode,
        boot_id: "boot-one".into(),
        deadline_boot_ms: 5_000,
        deadline_unix_ms: 2_000,
    }
}

pub(super) fn request(operation: RemoteAction) -> RemoteRequest {
    RemoteRequest {
        version: REMOTE_VERSION,
        request_id: "a".repeat(64),
        controller_node_ref: "controller-node".into(),
        executor_node_ref: "executor-node".into(),
        executor_ref: "fixture-executor".into(),
        operation,
    }
}
