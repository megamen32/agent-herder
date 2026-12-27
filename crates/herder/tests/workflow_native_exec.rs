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
                    source: source.into(),
                    triggers: None,
                    expected_revision: None,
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

#[test]
fn review_native_cancel_reconciles_proven_reboot_without_a_supervisor() {
    let f = Fixture::new();
    let executor = f.executor();
    let prepared = executor.prepare("alice", "lost-worker", "0:exec", &json!({"argv":["/usr/bin/true"]})).unwrap();
    let store = ExecutionStore::from_existing_root(&f.runtime.execution_root).unwrap();
    let mut record = store.status(&prepared.execution_id).unwrap().record;
    record.state = herder::process::ExecutionState::Running;
    let mut worker = herder::process::capture_process(std::process::id(), "native-test-node").unwrap();
    worker.boot_id = "synthetic-previous-boot".into();
    record.worker = Some(worker);
    fs::write(store.execution_directory(&prepared.execution_id).unwrap().join("record.json"), serde_json::to_vec(&record).unwrap()).unwrap();
    let cancelled = executor.cancel("alice", "lost-worker", &prepared).expect("lost worker must be reconciled without restarting it");
    assert!(matches!(cancelled, herder::workflows::native_exec::ExecCancellation::Stopped(_)));
    let receipt = store.status(&prepared.execution_id).unwrap().record.receipt.unwrap();
    assert_eq!(receipt.reason, herder::process::CompletionReason::ObservationLost);
    assert!(receipt.tree_complete && !receipt.process_may_be_running);
    assert!(executor.result("alice", "lost-worker", &prepared).is_err());
}

#[tokio::test]
async fn review_native_accepted_stop_survives_authority_revocation() {
    let f = Fixture::new();
    let app = f.application();
    app.start_tick();
    let id = f.save_run(&app, "accepted-stop", r#"export default async function main() {
        return await exec({argv:["/bin/sh","-c","echo ready > accepted.ready; /bin/sleep 30"],timeoutMs:60000});
    }"#, json!({})).await;
    tokio::time::timeout(Duration::from_secs(8), async {
        while !f.workspace.join("accepted.ready").exists() { tokio::time::sleep(Duration::from_millis(10)).await; }
    }).await.unwrap();
    let response = app.call(&identity("alice"), catalog::Request::Workflow(catalog::Workflow::Cancel {instance_ref:None,run_id:id.clone()})).await.unwrap();
    assert_ne!(response.is_error, Some(true));
    f.allowed.store(false, Ordering::SeqCst);
    let jobs = WorkflowApplication::open_jobs(&f.database).unwrap();
    tokio::time::timeout(Duration::from_secs(8), async {
        while jobs.get(&id).unwrap().unwrap().state != herder::application::automation_jobs::JobState::Cancelled {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    }).await.expect("accepted STOP must finish without restoring revoked launch/read authority");
}

#[tokio::test]
async fn review_native_status_uses_metadata_when_user_result_has_dispatch_field() {
    let f = Fixture::new();
    let app = f.application();
    app.start_tick();
    let id = f.save_run(&app, "user-dispatch", r#"export default async function main() {
        await exec({argv:["/usr/bin/true"]}); return {dispatch:{}};
    }"#, json!({})).await;
    let run = terminal(&app, &id).await;
    assert_eq!(run["result"], json!({"dispatch":{}}));
    assert_eq!(run["executions"].as_array().unwrap().len(), 1);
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

#[tokio::test]
async fn workflow_native_exec_runs_without_host_model_or_gptadmin_and_reuses_result() {
    let f = Fixture::new();
    let app = f.application();
    app.start_tick();
    let source = r#"export default async function main() {
        const [left,right] = await Promise.all([
            exec({argv:["/bin/sh","-c","printf ready > left.ready; i=0; while [ ! -f right.ready ]; do i=$((i + 1)); [ $i -lt 100 ] || exit 75; sleep 0.02; done; printf left; printf marker >> effect"],stdin:"ignored"}),
            exec({argv:["/bin/sh","-c","printf ready > right.ready; i=0; while [ ! -f left.ready ]; do i=$((i + 1)); [ $i -lt 100 ] || exit 75; sleep 0.02; done; printf right; printf error >&2; exit 7"]})
        ]);
        return {left,right};
    }"#;
    let id = f
        .save_run(&app, "native-standalone", source, json!({}))
        .await;
    let run = terminal(&app, &id).await;
    assert_eq!(run["state"], "completed", "{run}");
    assert_eq!(run["result"]["left"]["stdout"], "left");
    assert_eq!(
        run["result"]["left"]["exitCode"], 0,
        "both processes must reach the file barrier; serial execution cannot pass"
    );
    assert_eq!(run["result"]["right"]["stdout"], "right");
    assert_eq!(run["result"]["right"]["stderr"], "error");
    assert_eq!(run["result"]["right"]["exitCode"], 7);
    assert_ne!(
        run["result"]["left"]["executionId"],
        run["result"]["right"]["executionId"]
    );
    assert_eq!(run["owner_session_id"], Value::Null);
    assert_eq!(run["executions"].as_array().unwrap().len(), 2);
    for _ in 0..3 {
        assert_eq!(status(&app, &id).await["result"], run["result"]);
    }
    assert_eq!(
        f.save_run(&app, "native-standalone", source, json!({}))
            .await,
        id
    );
    assert_eq!(
        fs::read_to_string(f.workspace.join("effect")).unwrap(),
        "marker"
    );
}

#[tokio::test]
async fn workflow_native_exec_journal_omits_inputs_and_keeps_only_result_references() {
    let f = Fixture::new();
    let app = f.application();
    app.start_tick();
    let source = r#"export default async function main() {
        const value = [112,114,105,118,97,116,101,45,115,116,100,105,110].map(n => String.fromCharCode(n)).join("");
        const result = await exec({argv:["/bin/cat"],stdin:value,env:{VISIBLE:value}});
        return result.exitCode;
    }"#;
    let id = f
        .save_run(&app, "native-private-inputs", source, json!({}))
        .await;
    let run = terminal(&app, &id).await;
    assert_eq!(run["state"], "completed", "{run}");
    let serialized = fs::read_to_string(f.database.with_extension("workflow-jobs.json")).unwrap();
    assert!(
        !serialized.contains("private-stdin"),
        "runtime inputs/output must not be copied into workflow snapshots"
    );
    // Public status omits replay data. Check the durable receipt in the same snapshot.
    assert!(run["metadata"].get("journal").is_none());
    let store: Value = serde_json::from_str(&serialized).unwrap();
    let job = store["jobs"].as_array().unwrap().iter().find(|job| job["id"] == id).unwrap();
    let journal = &job["metadata"]["journal"]["0:exec"]["settlement"]["result"]["native_exec"];
    assert!(journal["optionsHash"].is_string());
    assert!(journal["prepared"]["executionId"].is_string());
    assert!(journal.get("value").is_none());
    assert!(journal.get("stdout").is_none());
}

#[tokio::test]
async fn workflow_native_exec_revocation_denies_saved_output_and_cancel_without_mutation() {
    let f = Fixture::new();
    let app = f.application();
    app.start_tick();
    let id=f.save_run(&app,"native-revoked",r#"export default async function main() { return await exec({argv:["/usr/bin/printf","private-output"]}); }"#,json!({})).await;
    let run = terminal(&app, &id).await;
    assert_eq!(run["state"], "completed", "{run}");
    let before = fs::read(f.database.with_extension("workflow-jobs.json")).unwrap();
    f.allowed.store(false, Ordering::SeqCst);
    for request in [
        catalog::Request::Workflow(catalog::Workflow::Status {
            instance_ref: None,
            run_id: id.clone(),
        }),
        catalog::Request::Workflow(catalog::Workflow::Cancel {
            instance_ref: None,
            run_id: id.clone(),
        }),
        catalog::Request::Workflow(catalog::Workflow::Artifact {
            instance_ref: None,
            run_id: id.clone(),
            id: "synthetic-artifact".into(),
        }),
        catalog::Request::Workflow(catalog::Workflow::Resume {
            instance_ref: None,
            run_id: id.clone(),
            source: None,
            rerun: vec!["build".into()],
            reconciliation: None,
        }),
    ] {
        let response = app.call(&identity("alice"), request).await.unwrap();
        assert_eq!(response.is_error, Some(true), "{response:?}");
        let value = response.structured_content.unwrap();
        assert_eq!(value["code"], "exec_not_authorized");
        assert!(!value.to_string().contains("private-output"));
    }
    for request in [
        catalog::Request::JobGet(catalog::JobGet {
            instance_ref: None,
            job_id: id.clone(),
        }),
        catalog::Request::JobCancel(catalog::JobCancel {
            instance_ref: None,
            job_id: id.clone(),
        }),
    ] {
        let response = app.call_jobs(&identity("alice"), request).await.unwrap();
        assert_eq!(response.is_error, Some(true), "{response:?}");
        let value = response.structured_content.unwrap();
        assert_eq!(value["code"], "exec_not_authorized");
        assert!(!value.to_string().contains("private-output"));
    }
    let response = app
        .call_jobs(
            &identity("alice"),
            catalog::Request::JobList(catalog::JobList {
                instance_ref: None,
                limit: None,
            }),
        )
        .await
        .unwrap();
    assert_eq!(response.structured_content.unwrap()["jobs"], json!([]));
    assert_eq!(
        fs::read(f.database.with_extension("workflow-jobs.json")).unwrap(),
        before
    );
}

#[tokio::test]
async fn workflow_native_exec_missing_program_returns_structured_os_diagnostic() {
    let f = Fixture::new();
    let app = f.application();
    app.start_tick();
    let id = f
        .save_run(
            &app,
            "native-spawn-error",
            r#"export default async function main() {
        try { await exec({argv:["/there-is-no-such-herder-test-executable"]}); }
        catch (error: any) { return {code:error.code,message:error.message}; }
    }"#,
            json!({}),
        )
        .await;
    let run = terminal(&app, &id).await;
    assert_eq!(run["state"], "completed", "{run}");
    assert_eq!(run["result"]["code"], "exec_spawn_failed");
    assert!(
        run["result"]["message"]
            .as_str()
            .unwrap()
            .contains("os error 2"),
        "real OS launch cause must remain visible: {run}"
    );
}

#[tokio::test]
async fn workflow_native_exec_cancel_waits_for_child_tree_and_preserves_foreign_process() {
    let f = Fixture::new();
    let app = f.application();
    app.start_tick();
    let mut foreign = std::process::Command::new("/bin/sleep")
        .arg("30")
        .spawn()
        .unwrap();
    let id=f.save_run(&app,"native-cancel",r#"export default async function main() { return await exec({argv:["/bin/sh","-c","sleep 30 & echo $! > child.pid; wait"],timeoutMs:60000}); }"#,json!({})).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        while !f.workspace.join("child.pid").exists() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    let child: u32 = fs::read_to_string(f.workspace.join("child.pid"))
        .unwrap()
        .trim()
        .parse()
        .unwrap();
    app.call(
        &identity("alice"),
        catalog::Request::Workflow(catalog::Workflow::Cancel {
            instance_ref: None,
            run_id: id.clone(),
        }),
    )
    .await
    .unwrap();
    let run = terminal(&app, &id).await;
    assert_eq!(run["state"], "cancelled", "{run}");
    assert!(
        !Path::new(&format!("/proc/{child}")).exists(),
        "owned descendant must be reaped before reporting cancelled"
    );
    assert!(
        foreign.try_wait().unwrap().is_none(),
        "foreign process must not be signalled"
    );
    foreign.kill().unwrap();
    foreign.wait().unwrap();
}

#[tokio::test]
async fn workflow_native_exec_cancel_recovers_prepared_record_before_dispatch_was_saved() {
    let f = Fixture::new();
    let app = f.application();
    // No tick: the command is prepared, but no supervisor has been launched.
    let id = f
        .save_run(
            &app,
            "native-orphan-prepare",
            r#"export default async function main() {
        return await exec({argv:["/bin/sh","-c","printf forbidden > effect"]});
    }"#,
            json!({}),
        )
        .await;
    let execution_id = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            let run = status(&app, &id).await;
            if let Some(id) = run["executions"][0]["executionId"].as_str() {
                break id.to_owned();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    tokio::task::yield_now().await;
    drop(app);
    // Reproduce the crash after process preparation committed but before the
    // workflow registry persisted its dispatch descriptor.
    let path = f.database.with_extension("workflow-jobs.json");
    let mut store: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let job = store["jobs"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|job| job["id"] == id)
        .unwrap();
    job["result"]["dispatch"] = json!({});
    job["metadata"]["dispatch"] = json!({});
    fs::write(&path, serde_json::to_vec(&store).unwrap()).unwrap();
    let reopened = f.application();
    let cancelled = reopened
        .call(
            &identity("alice"),
            catalog::Request::Workflow(catalog::Workflow::Cancel {
                instance_ref: None,
                run_id: id.clone(),
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        cancelled.structured_content.unwrap()["run"]["state"],
        "cancelling",
        "STOP must survive the Interrupted state before the first recovery tick"
    );
    reopened.start_tick();
    let run = terminal(&reopened, &id).await;
    assert_eq!(run["state"], "cancelled", "{run}");
    assert!(!f.workspace.join("effect").exists());
    let process = ExecutionStore::from_existing_root(&f.runtime.execution_root)
        .unwrap()
        .status(&execution_id)
        .unwrap();
    assert!(
        process.record.receipt.unwrap().tree_complete,
        "the orphaned Prepared reservation must be retired"
    );
}

#[tokio::test]
async fn workflow_native_exec_missing_supervisor_retires_only_proven_unlaunched_reservation() {
    let mut f = Fixture::new();
    f.runtime.worker = "/missing-herder-native-test-worker".into();
    let app = f.application();
    app.start_tick();
    let id = f
        .save_run(
            &app,
            "native-missing-supervisor",
            r#"export default async function main() {
        try { await exec({argv:["/bin/true"]}); }
        catch(error:any) { return error.code; }
    }"#,
            json!({}),
        )
        .await;
    let run = terminal(&app, &id).await;
    assert_eq!(run["state"], "completed", "{run}");
    assert_eq!(
        run["result"], "exec_spawn_failed",
        "saved launch errors must not be reinterpreted during replay"
    );
    let execution = run["executions"][0]["executionId"].as_str().unwrap();
    let process = ExecutionStore::from_existing_root(&f.runtime.execution_root)
        .unwrap()
        .status(execution)
        .unwrap();
    assert!(
        process.record.receipt.unwrap().tree_complete,
        "definitely unlaunched reservations must not hold capacity forever"
    );
}

#[tokio::test]
async fn workflow_native_exec_mixed_sleep_branch_replays_without_false_conflict() {
    let f = Fixture::new();
    let app = f.application();
    app.start_tick();
    let id = f.save_run(&app,"native-mixed-continuations",r#"export default async function main() {
        return await Promise.all([
            (async () => { await exec({argv:["/usr/bin/printf","a1"]}); return await exec({argv:["/usr/bin/printf","a2"]}); })(),
            (async () => { await sleep(1500); return await exec({argv:["/usr/bin/printf","b2"]}); })()
        ]);
    }"#,json!({})).await;
    let run = terminal(&app, &id).await;
    assert_eq!(
        run["state"], "completed",
        "mixed helper continuation order must survive replay: {run}"
    );
    assert_eq!(run["result"][0]["stdout"], "a2");
    assert_eq!(run["result"][1]["stdout"], "b2");
}

async fn assert_native_tree_retired(f: &Fixture, run: &Value) {
    let store = ExecutionStore::from_existing_root(&f.runtime.execution_root).unwrap();
    // Discover the actual execution artifacts independently of the terminal
    // workflow response. An accidentally empty dispatch must fail the test,
    // not silently make the ownership assertion vacuously true.
    let ids: Vec<String> = fs::read_dir(&f.runtime.execution_root)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.starts_with("exec-"))
        .collect();
    assert!(!ids.is_empty(), "expected an admitted native sibling");
    let reported: Vec<_> = run["executions"].as_array().unwrap().iter()
        .map(|status| status["executionId"].as_str().unwrap().to_owned())
        .collect();
    assert!(ids.iter().all(|id| reported.contains(id)),
        "terminal workflow omitted an execution persisted in the process store: {ids:?}; {run}");
    let unfinished: Vec<_> = ids
        .iter()
        .filter(|id| {
            !store
                .status(id)
                .unwrap()
                .record
                .receipt
                .as_ref()
                .is_some_and(|receipt| receipt.tree_complete && !receipt.process_may_be_running)
        })
        .cloned()
        .collect();
    // Keep an intentional RED run from leaving test children behind.
    for id in &unfinished {
        store.try_cancel_unlaunched(id).unwrap();
        store.cancel(id).unwrap();
    }
    tokio::time::timeout(Duration::from_secs(10), async {
        while unfinished.iter().any(|id| {
            !store
                .status(id)
                .unwrap()
                .record
                .receipt
                .as_ref()
                .is_some_and(|receipt| receipt.tree_complete && !receipt.process_may_be_running)
        }) {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        unfinished.is_empty(),
        "terminal workflow left native operations without a cancel route: {unfinished:?}"
    );
}

async fn terminal_failure_retires_sibling(first: &str) {
    let f = Fixture::new();
    let app = f.application();
    app.start_tick();
    let source = format!(
        r#"export default async function main() {{ return await Promise.all([
            {first}, exec({{argv:["/bin/sh","-c","echo ready > running-sibling.ready; sleep 30 & wait"],timeoutMs:60000}})
        ]); }}"#
    );
    let id = f
        .save_run(&app, "native-terminal-failure", &source, json!({}))
        .await;
    let run = terminal(&app, &id).await;
    assert_eq!(run["state"], "failed", "{run}");
    assert!(
        run["error"].is_string(),
        "the original error must remain visible"
    );
    assert_native_tree_retired(&f, &run).await;
}

#[tokio::test]
async fn workflow_native_exec_terminal_invalid_arguments_retires_prepared_sibling() {
    terminal_failure_retires_sibling("exec({argv:[]})").await;
}

#[tokio::test]
async fn workflow_native_exec_terminal_spawn_failure_retires_running_sibling() {
    terminal_failure_retires_sibling(r#"(async () => { await exec({argv:["/bin/sh","-c","while [ ! -f running-sibling.ready ]; do /bin/sleep 0.02; done"]}); return await exec({argv:["/missing-native-test-program"]}); })()"#).await;
}

#[tokio::test]
async fn review_resume_refuses_a_missing_completed_process_output() {
    let f = Fixture::new();
    let app = f.application();
    app.start_tick();
    let source = r#"export default async function main() {
        await exec({argv:["/usr/bin/printf","recover-me"]});
        throw new Error("later-workflow-failure");
    }"#;
    let id = f.save_run(&app, "native-missing-output", source, json!({})).await;
    let run = terminal(&app, &id).await;
    assert_eq!(run["state"], "failed", "{run}");
    let execution_id = run["executions"][0]["executionId"].as_str().unwrap();
    let stdout = f.runtime.execution_root.join(execution_id).join("stdout.log");
    assert_eq!(fs::read(&stdout).unwrap(), b"recover-me");
    fs::remove_file(stdout).unwrap();
    let resume = app.call(&identity("alice"),
        catalog::Request::Workflow(catalog::Workflow::Resume {
            instance_ref: None, run_id: id.clone(), source: None, rerun: vec![],
            reconciliation: None,
        })).await.unwrap();
    assert_eq!(resume.is_error, Some(true), "{resume:?}");
    assert_eq!(resume.structured_content.unwrap()["code"], "exec_reconcile_required");
    assert_eq!(status(&app, &id).await["state"], "failed",
        "resume must not be accepted before verifying its saved output");
}

#[tokio::test]
async fn review_native_capacity_wait_does_not_starve_a_racing_timer() {
    let mut f = Fixture::new();
    f.config.max_workflow_processes = 1;
    f.config.max_owner_processes = 1;
    let executor = f.executor();
    let held = executor
        .prepare("alice", "held-owner-slot", "0:exec", &json!({"argv":["/usr/bin/true"]}))
        .unwrap();
    let app = f.application();
    app.start_tick();
    let id = f.save_run(&app, "timer-with-full-capacity", r#"export default async function main() {
        return await Promise.race([
            exec({argv:["/usr/bin/touch","forbidden-effect"]}),
            sleep(25).then(() => "timer")
        ]);
    }"#, json!({})).await;
    let outcome = tokio::time::timeout(Duration::from_secs(8), terminal(&app, &id)).await;
    if outcome.is_err() {
        app.call(&identity("alice"), catalog::Request::Workflow(catalog::Workflow::Cancel {
            instance_ref: None, run_id: id.clone(),
        })).await.unwrap();
    }
    executor.cancel("alice", "held-owner-slot", &held).unwrap();
    let run = outcome.expect("a settled timer must progress while owner capacity stays occupied");
    assert_eq!(run["state"], "completed", "{run}");
    assert_eq!(run["result"], "timer");
    assert!(!f.workspace.join("forbidden-effect").exists());
}

#[tokio::test]
async fn workflow_native_exec_terminal_race_preserves_winner_and_retires_loser() {
    let f = Fixture::new();
    let app = f.application();
    app.start_tick();
    let id = f
        .save_run(
            &app,
            "native-terminal-race",
            r#"export default async function main() {
        return await Promise.race([
            exec({argv:["/usr/bin/printf","winner"]}),
            exec({argv:["/bin/sh","-c","sleep 30 & wait"],timeoutMs:60000})
        ]);
    }"#,
            json!({}),
        )
        .await;
    let run = terminal(&app, &id).await;
    assert_eq!(run["state"], "completed", "{run}");
    assert_eq!(run["result"]["stdout"], "winner");
    assert_native_tree_retired(&f, &run).await;
}
