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
    let path = f.database.with_extension("workflow-jobs.json");
    let index: Value = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    let row = index["jobs"].as_array().unwrap().iter().find(|job| job["id"] == id).unwrap();
    let serialized = fs::read_to_string(path.with_extension(format!("run-{}", row["digest"].as_str().unwrap()))).unwrap();
    assert!(
        !serialized.contains("private-stdin"),
        "runtime inputs/output must not be copied into workflow snapshots"
    );
    // Public status omits replay data. Check the durable receipt in the same snapshot.
    assert!(run["metadata"].get("journal").is_none());
    let job: Value = serde_json::from_str(&serialized).unwrap();
    let journal = &job["metadata"]["journal"]["0:exec"]["settlement"]["result"]["native_exec"];
    assert!(journal["optionsHash"].is_string());
    assert!(journal["prepared"]["executionId"].is_string());
    assert!(journal.get("value").is_none());
    assert!(journal.get("stdout").is_none());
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
