#![allow(dead_code)]
#![cfg(any(target_os = "linux", target_os = "macos"))]

#[path = "support/fixture_root.rs"]
mod fixture_root;
use herder::{
    application::{
        process_bindings::{BindingHooks, ProcessRuntimeConfig, add_delegation, write_delegation},
        process_diagnostics::{
            self, DiagnosticError, NextAction, ObservationAvailability, ProcessDiagnostics,
            RENEWAL_OBSERVATIONS_FILE, WaitDiagnosticContext,
        },
    },
    auth::identity::PrincipalId,
    domain::{
        address::{Authorization, NodeRef, SessionRef},
        resource::{ResourceClaim, ResourceDescriptor, ResourceKind, ResourceRef, ResourceScope},
    },
    mcp::catalog::{ProcessLeaseBinding, ProcessLeaseExit},
    ownership::{
        claim::{self, OwnerRecord},
        manifest::{AuthorityRoute, StorageAuthority, StorageId, StorageMarker},
        resource,
    },
    process::{
        self, CompletionReason, CompletionReceipt, ExecutionHooks, ExecutionObservation,
        ExecutionRecord, ExecutionSnapshot, ExecutionState, ExecutionStore, StartRequest,
    },
};
use serde_json::{Value, json};
use std::{
    fs::{self, OpenOptions},
    io::Write,
    os::unix::fs::{MetadataExt, OpenOptionsExt, symlink},
    path::{Path, PathBuf},
};

const NONCE: &str = "01234567-89ab-4cde-8fab-0123456789ab";

struct Fixture {
    root: PathBuf,
    config: ProcessRuntimeConfig,
    store: ExecutionStore,
    record: ExecutionRecord,
    binding: ProcessLeaseBinding,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap().join(fixture_root::unique("herder-diagnostics"));
        let resources = root.join("authority");
        fs::create_dir_all(&resources).unwrap();
        let authority = StorageAuthority {
            storage_id: StorageId("diagnostic-fixture".into()),
            authority_node: NodeRef("fixture-node".into()),
            root: resources,
            schema: "v1".into(),
            route: AuthorityRoute::Local,
        };
        private(
            &authority.root.join("storage.json"),
            &StorageMarker {
                schema: "v1".into(),
                storage_id: authority.storage_id.clone(),
            },
        );
        let store = ExecutionStore::open(root.join("executions"), "fixture-node").unwrap();
        let config = ProcessRuntimeConfig {
            scratch_policy: None,
            version: 1,
            node_ref: "fixture-node".into(),
            worker: "/bin/true".into(),
            execution_root: store.root().into(),
            resources: authority,
            administrators: vec!["alice".into()],
            remote_executors: vec![],
        };
        let resource_ref = ResourceRef("fixture-build-slot".into());
        resource::register_or_update(
            &config.resources,
            ResourceDescriptor::new(
                resource_ref.clone(),
                ResourceScope::Global,
                ResourceKind::Other("build".into()),
                "diagnostic-fixture".into(),
                config.resources.storage_id.0.clone(),
                None,
                0,
            ),
            Authorization::Authorized,
            None,
        )
        .unwrap();
        let now = claim::now_seconds().unwrap();
        claim::claim(
            &config.resources,
            &resource_ref,
            Authorization::Authorized,
            ResourceClaim {
                resource_ref: resource_ref.clone(),
                principal_ref: "alice".into(),
                session_ref: Some(SessionRef("session-fixture".into())),
                claim_id: NONCE.into(),
                purpose: "diagnostic fixture".into(),
                acquired_at: format!("unix-seconds:{now}"),
                expires_at: Some(format!("unix-seconds:{}", now + 60)),
            },
        )
        .unwrap();
        let binding = ProcessLeaseBinding {
            resource_ref,
            claim_id: NONCE.into(),
            revision: 1,
            ttl_seconds: 10,
            on_exit: ProcessLeaseExit::Release,
            handback_seconds: None,
        };
        let record = store
            .prepare_start(StartRequest {
                scratch: None,
                io: None,
                principal_ref: "alice".into(),
                session_ref: "session-fixture".into(),
                request_key: "fixture-request".into(),
                argv: vec!["/bin/true".into()],
                cwd: root.clone(),
                deadline_unix_ms: Some(process::unix_millis().unwrap() + 60_000),
                stop_grace_ms: 100,
            })
            .unwrap();
        write_delegation(
            &store,
            &record.execution_ref,
            "alice",
            &config.resources,
            vec![binding.clone()],
        )
        .unwrap();
        Self {
            root,
            config,
            store,
            record,
            binding,
        }
    }
    fn hooks(&self) -> BindingHooks {
        BindingHooks::new(&self.store, &self.record.execution_ref, "alice").unwrap()
    }
    fn dir(&self) -> PathBuf {
        self.store
            .execution_directory(&self.record.execution_ref)
            .unwrap()
    }
    fn owner_path(&self) -> PathBuf {
        self.config
            .resources
            .root
            .join("resources")
            .join(&self.binding.resource_ref.0)
            .join("owner.json")
    }
    fn expire(&self) {
        let mut owner: OwnerRecord =
            serde_json::from_slice(&fs::read(self.owner_path()).unwrap()).unwrap();
        owner.claim.expires_at = Some("unix-seconds:0".into());
        private(&self.owner_path(), &owner);
    }
    fn current(&self) -> ResourceClaim {
        claim::read_current(
            &self.config.resources,
            &self.binding.resource_ref,
            Authorization::Authorized,
        )
        .unwrap()
        .unwrap()
    }
    fn snapshot(&self) -> ExecutionSnapshot {
        self.store.status(&self.record.execution_ref).unwrap()
    }
    fn observe(&self) -> ProcessDiagnostics {
        process_diagnostics::observe(
            &self.store,
            &self.snapshot(),
            &self.config,
            &PrincipalId("alice".into()),
            std::slice::from_ref(&self.binding),
            context("armed"),
            process::unix_millis().unwrap(),
        )
    }
    fn receipt(&self, complete: bool) -> CompletionReceipt {
        CompletionReceipt {
            io_result: None,
            execution_ref: self.record.execution_ref.clone(),
            node_ref: self.record.node_ref.clone(),
            reason: if complete {
                CompletionReason::Exited
            } else {
                CompletionReason::ObservationLost
            },
            started_at_unix_ms: None,
            finished_at_unix_ms: process::unix_millis().unwrap(),
            exit_code: complete.then_some(0),
            signal: None,
            descendant_failure: false,
            tree_complete: complete,
            process_may_be_running: !complete,
            evidence_source: "test-fixture".into(),
            stdout_path: self.dir().join("stdout.log"),
            stderr_path: self.dir().join("stderr.log"),
            detail: None,
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

fn private(path: &Path, value: &impl serde::Serialize) {
    let mut file = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(path)
        .unwrap();
    file.write_all(&serde_json::to_vec(value).unwrap()).unwrap();
    file.sync_all().unwrap();
}
fn context(phase: &str) -> WaitDiagnosticContext<'_> {
    WaitDiagnosticContext {
        phase,
        intent_state: Ok(None),
        hold_active: None,
        native_idle_blocked: None,
    }
}

// Keep the tests at crate scope so existing --exact filters still match.
include!("process_diagnostics/observations.rs");
include!("process_diagnostics/resource_joins.rs");
include!("process_diagnostics/guidance_and_gauges.rs");
