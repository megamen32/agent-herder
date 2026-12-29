#![cfg(target_os = "linux")]

use herder::{
    application::process_bindings::ProcessRuntimeConfig,
    auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
    mcp::{catalog, transport::ApplicationPort},
    process::ExecutionStore,
    workflows::{
        WorkflowApplication,
        native_exec::NativeExec,
        native_policy::{NativeExecConfig, NativeExecPolicy},
    },
};
use serde_json::{Value, json};
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

fn identity(owner: &str) -> ConnectionIdentity {
    ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId(owner.into()),
        }),
        None,
    )
}
struct Fixture {
    _root: tempfile::TempDir,
    workspace: PathBuf,
    database: PathBuf,
    runtime: ProcessRuntimeConfig,
    config: NativeExecConfig,
    allowed: Arc<AtomicBool>,
}
impl Fixture {
    fn new() -> Self {
        let root = tempfile::tempdir().unwrap();
        let workspace = root.path().join("work");
        fs::create_dir(&workspace).unwrap();
        let database = root.path().join("owner.db");
        let runtime = serde_json::from_value(json!({
            "version":1,"node_ref":"native-test-node","worker":env!("CARGO_BIN_EXE_herder_process_worker"),
            "execution_root":root.path().join("processes"),"administrators":["alice"],
            "resources":{"storage_id":"native-test","authority_node":"native-test-node","root":root.path().join("resources"),"schema":"v1","route":{"type":"local"}}
        })).unwrap();
        let config = serde_json::from_value(json!({
            "enabled":true,"uid":unsafe{libc::geteuid()},"gid":unsafe{libc::getegid()},
            "allowed_cwds":[workspace],"default_cwd":workspace,
            "env":{"PATH":"/usr/bin:/bin","LANG":"C.UTF-8"},"allowed_env":["VISIBLE"],
            "isolation":{"kind":"trusted_user"}
        }))
        .unwrap();
        Self {
            _root: root,
            workspace,
            database,
            runtime,
            config,
            allowed: Arc::new(AtomicBool::new(true)),
        }
    }
    fn executor(&self) -> Arc<NativeExec> {
        let allowed = self.allowed.clone();
        let policy = NativeExecPolicy::new(
            self.config.clone(),
            "alice",
            "native-test-node",
            "native-test-instance",
            "test-generation",
            &self.runtime,
            vec![self.database.clone()],
        )
        .unwrap()
        .with_authority_check(Arc::new(move || allowed.load(Ordering::SeqCst)));
        Arc::new(NativeExec::new(
            ExecutionStore::open(&self.runtime.execution_root, &self.runtime.node_ref).unwrap(),
            self.runtime.worker.clone(),
            policy,
            identity("alice"),
            "native-test-instance".into(),
        ))
    }
    fn application(&self) -> Arc<WorkflowApplication> {
        // No WorkflowHost, AI adapter, model port, or GPTAdmin relay is attached.
        Arc::new(
            WorkflowApplication::open(&self.database)
                .unwrap()
                .with_native_exec(self.executor()),
        )
    }
    async fn save_run(
        &self,
        app: &WorkflowApplication,
        name: &str,
        source: &str,
        args: Value,
    ) -> String {
        let saved = app
            .call(
                &identity("alice"),
                catalog::Request::Workflow(catalog::Workflow::Save {
                    instance_ref: None,
                    name: name.into(),
                    source: Some(source.into()),
                    triggers: None,
                    expected_revision: None,
                    keep_days: None,
                }),
            )
            .await
            .unwrap();
        assert_ne!(saved.is_error, Some(true), "{saved:?}");
        let started = app
            .call(
                &identity("alice"),
                catalog::Request::Workflow(catalog::Workflow::Run {
                    instance_ref: None,
                    name: name.into(),
                    args,
                    limits: None,
                    leader: None,
                    request_key: None,
                }),
            )
            .await
            .unwrap();
        assert_ne!(started.is_error, Some(true), "{started:?}");
        started.structured_content.unwrap()["run_id"]
            .as_str()
            .unwrap()
            .into()
    }
}

async fn status(app: &WorkflowApplication, id: &str) -> Value {
    let response = app
        .call(
            &identity("alice"),
            catalog::Request::Workflow(catalog::Workflow::Status {
                instance_ref: None,
                run_id: id.into(),
            }),
        )
        .await
        .unwrap();
    assert_ne!(response.is_error, Some(true), "{response:?}");
    response.structured_content.unwrap()["run"].clone()
}
async fn terminal(app: &WorkflowApplication, id: &str) -> Value {
    tokio::time::timeout(Duration::from_secs(30), async {
        loop {
            let run = status(app, id).await;
            if matches!(
                run["state"].as_str(),
                Some("completed" | "failed" | "cancelled")
            ) {
                return run;
            }
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .expect("native workflow should reach a durable terminal state")
}

// Keep tests at crate root so existing --exact filters still work.
include!("workflow_native_exec/execution.rs");
include!("workflow_native_exec/cancellation.rs");
include!("workflow_native_exec/concurrency.rs");
