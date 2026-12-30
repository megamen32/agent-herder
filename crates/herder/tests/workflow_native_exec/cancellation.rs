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
                full: None,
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
async fn workflow_native_exec_cancel_waits_for_child_tree_and_preserves_foreign_process() {
    let f = Fixture::new();
    let app = f.application();
    app.start_tick();
    let mut foreign = tokio::process::Command::new("/bin/sleep")
        .kill_on_drop(true)
        .arg("30")
        .spawn()
        .unwrap();
    let id=f.save_run(&app,"native-cancel",r#"export default async function main() { return await exec({argv:["/bin/sh","-c","sleep 30 & echo $! > child.tmp && mv child.tmp child.pid; wait"],timeoutMs:60000}); }"#,json!({})).await;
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
    foreign.kill().await.unwrap();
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
    // Recreate a pre-upgrade snapshot with the missing dispatch fields.
    for row in store["jobs"].as_array_mut().unwrap() {
        let file = path.with_extension(format!("run-{}", row["digest"].as_str().unwrap()));
        *row = serde_json::from_slice(&fs::read(file).unwrap()).unwrap();
    }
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
