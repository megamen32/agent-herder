#![cfg(any(target_os = "linux", target_os = "macos"))]
use herder::{
    application::{
        process_bindings::ProcessRuntimeConfig,
        scoped_stop::{
            BoundedFreshRootCreate, BoundedNativeHandoff, ScopeGenerationIssuer, ScopedAuthority,
            create_prompt::FreshSessionGrantPolicy, mcp_deliver::ScopedDeliverApplication,
            process_automation::ProcessAutomationApplication,
            task_reconcile::ScopedReceiptReconciler,
        },
        target::{CreateRequest, CreateResult, RegistryUnavailable, SessionRefIssuer},
        target_gate::acquire_pinned,
    },
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
    },
    domain::{
        adapter::{
            Admission, DispatchPlan, NativeReceipt, NativeSessionReader, Observation, ReadError,
            RequestKey, SendMode, SessionActivity, SessionSnapshot, SubmitError,
        },
        address::{
            Authorization, Availability, Capability, CapabilityVersion, InstanceRef, NodeRef,
            SessionAddress, SessionRef, Support,
        },
        resource::{ResourceClaim, ResourceDescriptor, ResourceKind, ResourceRef, ResourceScope},
    },
    mcp::{catalog, transport::ApplicationPort},
    ownership::{
        claim,
        manifest::{AuthorityRoute, StorageAuthority, StorageId, StorageMarker},
        resource,
    },
    process::{ExecutionSnapshot, ExecutionStore, StartRequest, WorkerBackend},
    store::Writer,
};
use rmcp::model::CallToolResult;
use rusqlite::{Connection, functions::FunctionFlags};
use serde_json::Value;
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const CLAIM: &str = "01234567-89ab-4cde-8fab-0123456789ab";

struct Fixture {
    root: PathBuf,
    db: PathBuf,
    gate: PathBuf,
    config: ProcessRuntimeConfig,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "herder-process-automation-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let db = root.join("state.db");
        let gate = root.join("gate");
        drop(Writer::create_file(&db).unwrap());
        let c = Connection::open(&db).unwrap();
        c.pragma_update(None, "foreign_keys", true).unwrap();
        c.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(1),
        )
        .unwrap();
        c.execute_batch(include_str!("../../src/store/migration_v1_v2.sql"))
            .unwrap();
        c.execute_batch(include_str!("../../src/store/migration_v2_v3.sql"))
            .unwrap();
        drop(c);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&gate)
            .unwrap();
        let metadata = file.metadata().unwrap();
        let guard = acquire_pinned(&gate, metadata.dev(), metadata.ino()).unwrap();
        assert!(
            Writer::open_file(&db)
                .unwrap()
                .initialize_fresh_stop_authority(&guard, "authority-1", "now")
                .unwrap()
        );
        drop(guard);
        drop(file);
        let resources = root.join("resource-authority");
        fs::create_dir(&resources).unwrap();
        fs::set_permissions(&resources, fs::Permissions::from_mode(0o700)).unwrap();
        let authority = StorageAuthority {
            storage_id: StorageId("fixture-resource-authority".into()),
            authority_node: NodeRef("node".into()),
            root: resources,
            schema: "v1".into(),
            route: AuthorityRoute::Local,
        };
        fs::write(
            authority.root.join("storage.json"),
            serde_json::to_vec(&StorageMarker {
                schema: "v1".into(),
                storage_id: authority.storage_id.clone(),
            })
            .unwrap(),
        )
        .unwrap();
        fs::set_permissions(
            authority.root.join("storage.json"),
            fs::Permissions::from_mode(0o600),
        )
        .unwrap();
        let config = ProcessRuntimeConfig {
            scratch_policy: None,
            remote_executors: Vec::new(),
            version: 1,
            node_ref: "node".into(),
            worker: PathBuf::from(env!("CARGO_BIN_EXE_herder_process_worker")),
            execution_root: root.join("executions"),
            resources: authority,
            administrators: vec!["alice".into()],
        };
        let fixture = Self {
            root,
            db,
            gate,
            config,
        };
        fixture.create_session();
        fixture
    }

    fn authority(&self) -> ScopedAuthority {
        ScopedAuthority::new(self.db.clone(), self.gate.clone(), "authority-1".into()).unwrap()
    }

    fn create_session(&self) {
        let address = SessionAddress {
            instance: instance(),
            native_session_id: "native-parent".into(),
        };
        let outcome = self
            .authority()
            .create_fresh_root(
                &identity("alice"),
                &base_grants(),
                &Creator(address),
                &Id,
                &Generation,
                CreateRequest {
                    intent_id: "create-parent",
                    task_id: "task-create-parent",
                    request_key: "parent",
                    specification: "fixture",
                    now: "now",
                    retain_until: "later",
                },
            )
            .unwrap();
        assert_eq!(outcome, CreateResult::Created(SessionRef("parent".into())));
    }

    fn store(&self) -> ExecutionStore {
        ExecutionStore::open(&self.config.execution_root, &self.config.node_ref).unwrap()
    }

    fn key(&self, name: &str) -> String {
        // systemd transient units are global to the user, while these stores are private.
        format!(
            "{}:{name}",
            self.root.file_name().unwrap().to_str().unwrap()
        )
    }

    fn held_execution(&self) -> catalog::ProcessExecution {
        catalog::ProcessExecution::Start {
            scratch: None,
            argv: vec![
                "/bin/sh".into(), "-c".into(),
                "printf 'run\\n' >> \"$1\"; i=0; while [ ! -e \"$2\" ] && [ \"$i\" -lt 120 ]; do sleep 0.05; i=$((i+1)); done".into(),
                "herder-fixture".into(), self.root.join("runs").display().to_string(),
                self.root.join("finish").display().to_string(),
            ],
            cwd: self.root.display().to_string(), deadline_unix_ms: None, stop_grace_ms: Some(100),
        }
    }

    fn create(
        &self,
        key: &str,
        bindings: Vec<catalog::ProcessLeaseBinding>,
    ) -> catalog::Automation {
        catalog::Automation::Create {
            session_ref: "parent".into(),
            request_key: self.key(key),
            rule: catalog::AutomationRule::ProcessCompletion {
                execution: self.held_execution(),
                bindings,
                wake_message: "Read the completed fixture receipt.".into(),
            },
        }
    }

    fn finish(&self) {
        fs::write(self.root.join("finish"), b"exit").unwrap();
    }

    fn lease(&self) -> catalog::ProcessLeaseBinding {
        let reference = ResourceRef("fixture-build-slot".into());
        let descriptor = resource::register_or_update(
            &self.config.resources,
            ResourceDescriptor::new(
                reference.clone(),
                ResourceScope::Global,
                ResourceKind::Other("build".into()),
                "fixture-only-build".into(),
                self.config.resources.storage_id.0.clone(),
                None,
                0,
            ),
            Authorization::Authorized,
            None,
        )
        .unwrap();
        let now = claim::now_seconds().unwrap();
        let outcome = claim::claim(
            &self.config.resources,
            &reference,
            Authorization::Authorized,
            ResourceClaim {
                resource_ref: reference.clone(),
                principal_ref: "alice".into(),
                session_ref: Some(SessionRef("parent".into())),
                claim_id: CLAIM.into(),
                purpose: "process automation integration".into(),
                acquired_at: format!("unix-seconds:{now}"),
                expires_at: Some(format!("unix-seconds:{}", now + 30)),
            },
        )
        .unwrap();
        assert_eq!(outcome, claim::ClaimOutcome::Acquired);
        catalog::ProcessLeaseBinding {
            resource_ref: reference,
            claim_id: CLAIM.into(),
            revision: descriptor.revision,
            ttl_seconds: 30,
            on_exit: catalog::ProcessLeaseExit::Release,
            handback_seconds: None,
        }
    }

    fn wake_intents(&self) -> usize {
        Connection::open(&self.db)
            .unwrap()
            .query_row(
                "SELECT COUNT(*) FROM intents WHERE request_key LIKE 'process-wake:%'",
                [],
                |r| r.get(0),
            )
            .unwrap()
    }

    async fn execution_until(
        &self,
        reference: &str,
        predicate: impl Fn(&ExecutionSnapshot) -> bool,
    ) -> ExecutionSnapshot {
        let deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let snapshot = self.store().reconcile(reference).unwrap();
            if predicate(&snapshot) {
                return snapshot;
            }
            if Instant::now() >= deadline {
                let dir = self.store().execution_directory(reference).unwrap();
                panic!(
                    "execution predicate timed out: {snapshot:?}; worker: {}",
                    fs::read_to_string(dir.join("supervisor.log")).unwrap_or_default()
                );
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        if let Ok(store) = ExecutionStore::open(&self.config.execution_root, &self.config.node_ref)
            && let Ok(entries) = fs::read_dir(&self.config.execution_root)
        {
            let references: Vec<_> = entries
                .filter_map(Result::ok)
                .filter_map(|entry| entry.file_name().into_string().ok())
                .filter(|name| name.starts_with("exec-"))
                .collect();
            for reference in &references {
                let _ = store.cancel(reference);
            }
            let deadline = Instant::now() + Duration::from_secs(3);
            while Instant::now() < deadline
                && references
                    .iter()
                    .any(|r| store.status(r).is_ok_and(|s| s.record.receipt.is_none()))
            {
                std::thread::sleep(Duration::from_millis(20));
            }
        }
        let _ = fs::remove_dir_all(&self.root);
    }
}

mod continuation;
mod doubles;
mod remote_wait_status;
mod wait_status;
mod wake;

use doubles::*;
