use super::shell::start_endpoint_with;
use super::{fixtures::*, types::*};
use crate::process::{
    remote::*,
    storage::{atomic_json, read_json},
    *,
};
use std::io;

#[cfg(target_os = "linux")]
#[test]
fn persisted_start_permit_survives_lost_ack_without_relaunch() {
    use std::{cell::Cell, os::unix::fs::MetadataExt};
    let root = tempfile::tempdir().unwrap();
    let store = ExecutionStore::open(root.path().join("store"), "executor-node").unwrap();
    let mut config = config();
    config.execution_root = store.root().to_path_buf();
    let metadata = std::fs::metadata(store.root()).unwrap();
    config.root_device = metadata.dev();
    config.root_inode = metadata.ino();
    config.max_runtime_ms = 60_000;
    let config_hash = "d".repeat(64);
    let mut command = command();
    command.cwd = root.path().canonicalize().unwrap();
    command.deadline_unix_ms = Some(unix_millis().unwrap() + 60_000);
    let record = store.prepare_start(command).unwrap();
    let boot = EndpointBoot {
        id: "boot-one".into(),
        milliseconds: 1_000,
    };
    let boot_ms = boot.milliseconds;
    let mut handle = handle(&config);
    handle.execution_ref = record.execution_ref.clone();
    handle.command_hash = record.payload_hash.clone();
    handle.boot_id = boot.id.clone();
    handle.deadline_unix_ms = record.request.deadline().unwrap();
    handle.deadline_boot_ms = boot_ms + 60_000;
    let dir = store.execution_directory(&handle.execution_ref).unwrap();
    atomic_json(
        &dir.join("remote-origin.json"),
        &RemoteOrigin {
            handle: handle.clone(),
            config: config.clone(),
        },
    )
    .unwrap();
    let permit = StartPermit {
        boot_id: boot.id.clone(),
        observed_boot_ms: boot_ms,
        expires_boot_ms: boot_ms + MAX_PERMIT_MS,
    };
    let start = request(RemoteAction::Start {
        handle: handle.clone(),
        permit: permit.clone(),
    });
    let marker = dir.join("remote-start-permit.json");
    let launches = Cell::new(0);
    let failed = start_endpoint_with(
        &store,
        &config,
        &config_hash,
        &start,
        || Ok(boot.clone()),
        || {
            // This effect cannot run until the exact permit is durable.
            assert_eq!(read_json::<StartPermit>(&marker).unwrap(), permit);
            launches.set(launches.get() + 1);
            Err(io::Error::other("fixture lost ACK"))
        },
    );
    assert_eq!(failed.unwrap_err().to_string(), "fixture lost ACK");
    assert_eq!(launches.get(), 1);
    let persisted = std::fs::read(&marker).unwrap();
    drop(store);
    let reopened = ExecutionStore::from_existing_root(&config.execution_root).unwrap();
    let reused = start_endpoint_with(
        &reopened,
        &config,
        &config_hash,
        &start,
        || panic!("saved permit must not observe boot"),
        || {
            launches.set(launches.get() + 1);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(reused, handle);
    let different = request(RemoteAction::Start {
        handle,
        permit: StartPermit {
            expires_boot_ms: permit.expires_boot_ms - 1,
            ..permit
        },
    });
    let rejected = start_endpoint_with(
        &reopened,
        &config,
        &config_hash,
        &different,
        || panic!("conflicting permit must not observe boot"),
        || {
            launches.set(launches.get() + 1);
            Ok(())
        },
    );
    assert_eq!(
        rejected.unwrap_err().to_string(),
        "remote_start_already_attempted"
    );
    assert_eq!(launches.get(), 1);
    assert_eq!(std::fs::read(&marker).unwrap(), persisted);
}
