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
