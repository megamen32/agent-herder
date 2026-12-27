use super::*;

#[test]
fn review3_immediate_intent_kind_keeps_state_receipts_replayable() {
    for (kind, expected) in [("state.set", false), ("state.delete", false), ("http", true), ("browser", true)] {
        let mut job = review3_record();
        job.result = Some(json!({"journal":{},"pending":[],
            "dispatch":{"original":{"immediate_intent":true,"immediate_kind":kind}}}));
        assert_eq!(immediate_requires_reconciliation(&job), expected, "{kind}");
    }
    // Older external intents remain closed even if pending was already lost.
    let mut legacy = review3_record();
    legacy.result = Some(json!({"journal":{},"pending":[],"dispatch":{"old":{"immediate_intent":true}}}));
    assert!(immediate_requires_reconciliation(&legacy));
}

fn revised_ok(value: Value, rev: u64, issued_rev: u64) -> JournalValue {
    JournalValue::Ok {
        ok: true,
        value,
        rev,
        issued_rev,
    }
}

fn revised_err(error: &str, rev: u64, issued_rev: u64) -> JournalValue {
    JournalValue::Err {
        ok: false,
        error: error.into(),
        rev,
        issued_rev,
    }
}

fn native_resume_receipt(error: Option<&str>, rev: u64, issued_rev: u64) -> JournalValue {
    JournalValue::Exec {
        native_exec: serde_json::from_value(json!({
            "optionsHash":"synthetic-options-hash",
            "error":error.map(|code| json!({"code":code,"message":"synthetic failure"}))
        })).unwrap(),
        rev,
        issued_rev,
    }
}

#[test]
fn native_main_integration_resume_retains_every_native_receipt() {
    let mut journal = Journal::from([
        ("0:mcp".into(), revised_err("failed", 1, 0)),
        ("1:exec".into(), native_resume_receipt(None, 2, 1)),
        ("2:exec".into(), native_resume_receipt(Some("exec_spawn_failed"), 3, 2)),
    ]);
    sequence_journal(&mut journal);
    let resumed = native_resume_journal(&journal, true, false, &[]).unwrap();
    assert_eq!(resumed.keys().cloned().collect::<Vec<_>>(), ["0:mcp", "1:exec", "2:exec"]);
    assert_eq!(resumed["1:exec"], journal["1:exec"]);
    assert_eq!(resumed["2:exec"], journal["2:exec"]);
}

#[test]
fn native_main_integration_resume_fences_changed_source_and_uncertainty() {
    for (used_native, changed, rerun, expected) in [
        (true, false, vec![], Ok(())),
        (true, true, vec![], Err("exec_idempotency_conflict")),
        (true, false, vec!["build".to_owned()], Err("exec_idempotency_conflict")),
        (false, true, vec!["build".to_owned()], Ok(())),
    ] {
        assert_eq!(native_resume_journal(&Journal::new(), used_native, changed, &rerun).map(|_| ()), expected);
    }
    let mut journal = Journal::from([("0:exec".into(), native_resume_receipt(Some("exec_reconcile_required"), 1, 0))]);
    sequence_journal(&mut journal);
    assert_eq!(native_resume_journal(&journal, true, false, &[]), Err("exec_reconcile_required"));
}

#[test]
fn native_main_integration_revisioned_errors_survive_sequence_wrapper() {
    let mut journal = Journal::from([
        ("0:mcp".into(), revised_ok(json!("paid"), 1, 0)),
        ("1:mcp".into(), revised_err("failed", 2, 1)),
        ("2:mcp".into(), revised_ok(json!("after failure"), 3, 2)),
    ]);
    sequence_journal(&mut journal);
    assert_eq!(resume_journal(&journal, false, &[]).keys().cloned().collect::<Vec<_>>(), ["0:mcp"]);
}

#[test]
fn native_main_integration_named_step_exposes_exec_with_a_stable_scoped_key() {
    let source = r#"async function main() {
            return await step("build", async s => s.exec({argv:["synthetic-tool", "literal ; argument"]}));
        }"#;
    let StepResult::Suspended(pending) = run_step(source, &Journal::new(), &Value::Null) else {
        panic!("a scoped native command must suspend without invoking another facade");
    };
    assert_eq!(pending, [PendingCall {
        key: "step:build#1@-/0:exec".into(), kind: "exec".into(),
        args: json!({"argv":["synthetic-tool", "literal ; argument"]}), issued_rev: 0,
    }]);
}

#[test]
fn native_main_integration_completed_named_steps_keep_mixed_completion_order() {
    let source = r#"async function main() {
            return await Promise.all([
                (async () => { await step("slow", async s => s.log("slow")); return await exec({argv:["slow"]}); })(),
                (async () => { await step("fast", async s => s.log("fast")); return await exec({argv:["fast"]}); })()
            ]);
        }"#;
    let mut journal = Journal::from([("step:fast#1@-".into(), revised_ok(Value::Null, 1, 0))]);
    sequence_journal(&mut journal);
    journal.insert("step:slow#1@-".into(), revised_ok(Value::Null, 2, 0));
    sequence_journal(&mut journal);
    let StepResult::Suspended(pending) = run_step(source, &journal, &Value::Null) else {
        panic!("native continuations must retain their recorded order");
    };
    assert_eq!(pending.iter().map(|call| (call.key.as_str(), call.args["argv"][0].as_str())).collect::<Vec<_>>(),
               [("0:exec", Some("fast")), ("1:exec", Some("slow"))]);
}

#[test]
fn native_main_integration_preserves_legacy_named_step_microtask_order() {
    let source = r#"async function main() {
            return await Promise.all([
                (async () => { await step("saved", async s => s.log("never")); return mcp("from-step", "read", {}); })(),
                (async () => { await Promise.resolve(); return mcp("microtask", "read", {}); })()
            ]);
        }"#;
    let journal = Journal::from([("step:saved#1@-".into(), revised_ok(Value::Null, 1, 0))]);
    let StepResult::Suspended(pending) = run_step(source, &journal, &Value::Null) else {
        panic!("legacy continuations remain suspended at their original MCP keys");
    };
    assert_eq!(pending.iter().map(|call| (call.key.as_str(), call.args["target"].as_str())).collect::<Vec<_>>(),
               [("0:mcp", Some("from-step")), ("1:mcp", Some("microtask"))]);
}

#[test]
fn resume_journal_keeps_paid_promise_all_siblings() {
    let journal = Journal::from([
        ("0:agent.ask".into(), revised_ok(json!("a"), 1, 0)),
        ("1:agent.ask".into(), revised_err("failed", 2, 0)),
        ("2:agent.ask".into(), revised_ok(json!("c"), 3, 0)),
    ]);
    let resumed = resume_journal(&journal, false, &[]);
    assert_eq!(
        resumed.keys().cloned().collect::<Vec<_>>(),
        ["0:agent.ask", "2:agent.ask"]
    );
}

#[test]
fn resume_journal_drops_calls_issued_after_failure_and_retry_fallback() {
    let journal = Journal::from([
        ("0:agent.ask".into(), revised_ok(json!("a"), 1, 0)),
        ("1:mcp".into(), revised_err("failed", 2, 1)),
        ("2:mcp".into(), revised_ok(json!("branched"), 3, 2)),
        ("3:agent.ask:0:2".into(), revised_ok(json!("retry"), 4, 2)),
    ]);
    assert_eq!(
        resume_journal(&journal, false, &[])
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        ["0:agent.ask"]
    );
}

#[test]
fn resume_journal_handles_failed_steps_source_changes_reruns_and_loops() {
    let journal = Journal::from([
        ("0:mcp".into(), revised_ok(json!("top"), 1, 0)),
        (
            "step:build#1@hash/0:mcp".into(),
            revised_ok(json!("inner"), 2, 1),
        ),
        ("step:build#1@hash".into(), revised_ok(json!("built"), 3, 2)),
        ("step:review#1@a/0:mcp".into(), revised_ok(json!(1), 4, 3)),
        ("step:review#1@a".into(), revised_ok(json!(1), 5, 4)),
        ("step:review#2@b/0:mcp".into(), revised_err("failed", 6, 5)),
        (
            "step:review#2@b/1:mcp".into(),
            revised_ok(json!("late"), 7, 6),
        ),
    ]);
    let normal = resume_journal(&journal, false, &[]);
    assert!(normal.contains_key("step:review#1@a"));
    assert!(!normal.contains_key("step:review#2@b/0:mcp"));
    assert!(!normal.contains_key("step:review#2@b/1:mcp"));
    let latest = resume_journal(&journal, true, &[]);
    assert!(!latest.contains_key("0:mcp"));
    assert!(latest.contains_key("step:build#1@hash/0:mcp"));
    let rerun = resume_journal(&journal, false, &["review".into()]);
    assert!(rerun.keys().all(|key| !key.starts_with("step:review#")));
    assert!(rerun.contains_key("step:build#1@hash"));
}

#[test]
fn legacy_resume_drops_first_error_and_higher_positions() {
    let journal = Journal::from([
        ("0:mcp".into(), revised_ok(json!(0), 0, 0)),
        ("2:mcp".into(), revised_err("old", 0, 0)),
        ("3:mcp".into(), revised_ok(json!(3), 0, 0)),
        ("9:mcp".into(), revised_ok(json!(9), 0, 0)),
        ("10:mcp".into(), revised_err("later", 0, 0)),
    ]);
    assert_eq!(
        resume_journal(&journal, false, &[])
            .keys()
            .cloned()
            .collect::<Vec<_>>(),
        ["0:mcp"]
    );
}

#[test]
fn rerun_completed_step_dispatches_it_and_completed_downstream_steps_again() {
    let source = r#"async function main() {
            const a = await step("a", async s => s.ask("a"));
            const b = await step("b", { deps: { a } }, async s => s.ask("b"));
            return step("c", { deps: { b } }, async s => s.ask("c"));
        }"#;
    let mut journal = Journal::new();
    for answer in [
        json!("A"),
        json!("A"),
        json!("B"),
        json!("B"),
        json!("C"),
        json!("C"),
    ] {
        let StepResult::Suspended(calls) = run_step(source, &journal, &Value::Null) else {
            panic!("step must dispatch before completion")
        };
        add(&mut journal, &calls[0].key, answer);
    }
    assert!(matches!(
        run_step(source, &journal, &Value::Null),
        StepResult::Completed(_)
    ));

    let mut resumed = resume_journal(&journal, false, &["b".into()]);
    let StepResult::Suspended(b) = run_step(source, &resumed, &Value::Null) else {
        panic!("b must dispatch again")
    };
    assert!(b[0].key.starts_with("step:b#1@"));
    add(&mut resumed, &b[0].key, json!("B2"));
    let StepResult::Suspended(b_done) = run_step(source, &resumed, &Value::Null) else {
        panic!("b completion must be journaled again")
    };
    add(&mut resumed, &b_done[0].key, json!("B2"));
    let StepResult::Suspended(c) = run_step(source, &resumed, &Value::Null) else {
        panic!("c must dispatch again")
    };
    assert!(c[0].key.starts_with("step:c#1@"));
}

#[test]
fn resumed_step_engine_reuses_a_and_b_then_dispatches_c_or_changed_b() {
    let source = r#"async function main(args) {
            const a = await step("a", async s => s.ask("a"));
            const b = await step("b", { deps: { a, version: args.version } }, async s => s.ask("b"));
            return step("c", { deps: { b } }, async s => s.ask("c"));
        }"#;
    let mut journal = Journal::new();
    for answer in [json!("A"), json!("A"), json!("B"), json!("B")] {
        let StepResult::Suspended(calls) = run_step(source, &journal, &json!({"version":1}))
        else {
            panic!()
        };
        add(&mut journal, &calls[0].key, answer);
    }
    let StepResult::Suspended(c) = run_step(source, &journal, &json!({"version":1})) else {
        panic!()
    };
    assert!(c[0].key.starts_with("step:c#1@"));
    let resumed = resume_journal(&journal, false, &[]);
    let StepResult::Suspended(c_again) = run_step(source, &resumed, &json!({"version":1}))
    else {
        panic!()
    };
    assert_eq!(c_again[0].key, c[0].key);
    let StepResult::Suspended(changed_b) = run_step(source, &resumed, &json!({"version":2}))
    else {
        panic!()
    };
    assert!(changed_b[0].key.starts_with("step:b#1@"));
}

#[tokio::test]
async fn workflow_resume_action_keeps_completed_steps_and_reissues_failed_c() {
    let source = r#"async function main() {
            const a = await step("a", async s => s.ask("a"));
            const b = await step("b", { deps: { a } }, async s => s.ask("b"));
            return step("c", { deps: { b } }, async s => s.ask("c"));
        }"#;
    let mut journal = Journal::new();
    for answer in [json!("A"), json!("A"), json!("B"), json!("B")] {
        let StepResult::Suspended(calls) = run_step(source, &journal, &Value::Null) else {
            panic!()
        };
        add(&mut journal, &calls[0].key, answer);
    }
    let StepResult::Suspended(c) = run_step(source, &journal, &Value::Null) else {
        panic!()
    };
    journal.insert(c[0].key.clone(), revised_err("c failed", 5, 4));

    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .jobs
        .start("workflow", "resume-action", None)
        .unwrap();
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Failed;
        job.result = Some(json!({"source":"user-result","journal":{"bogus":revised_ok(json!(1), 99, 0)}}));
        job.metadata = Some(json!({"workflow_name":"resume-action","args":null,"source":source,"journal":journal,"dispatch":{},"events":[]}));
    }).unwrap();
    application
        .call(
            &principal(),
            catalog::Request::Workflow(catalog::Workflow::Resume {
                instance_ref: None,
                run_id: job.id.clone(),
                source: Some(catalog::WorkflowResumeSource::Same),
                rerun: vec![],
                reconciliation: None,
            }),
        )
        .await
        .unwrap();
    for _ in 0..100 {
        let resumed = application.jobs.get(&job.id).unwrap().unwrap();
        if resumed.state == JobState::Waiting {
            let pending = resumed.result.unwrap()["pending"]
                .as_array()
                .unwrap()
                .clone();
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0]["key"], c[0].key);
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!(
        "resumed workflow did not suspend at c: {:?}",
        application.jobs.get(&job.id).unwrap()
    );
}

#[tokio::test]
async fn workflow_resume_blocks_unknown_deepseek_reconciliation() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .jobs
        .start("workflow", "deepseek-reconcile", None)
        .unwrap();
    let key = "0:agent.ask";
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Failed;
            job.metadata = Some(json!({
                "source":"async function main() {}",
                "journal":{(key):revised_err("UNKNOWN", 1, 0)},
                "dispatch":{(key):{"stage":"reconcile"}},
            }));
        })
        .unwrap();
    assert_eq!(
        application
            .resume_run(&job.id, catalog::WorkflowResumeSource::Same, &[])
            .await,
        Err("workflow_resume_requires_reconciliation")
    );
}


#[tokio::test]
async fn cancelled_workflow_cannot_resume_unresolved_dispatch_without_journal_entry() {
    for (snapshot_dispatch, live_dispatch) in [
        (json!({"orphan":{"stage":"reconcile"}}), json!({})),
        (json!({}), json!({"orphan":{"stage":"executing","tool_loop_state":{
            "rounds":1,"toolCalls":1,"mutations":{"fixture":"started"}}}})),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let job = application.jobs.start("workflow", "cancelled-with-dispatch", None).unwrap();
        let before = application.jobs.update(&job.id, |job| {
            job.state = JobState::Cancelled;
            job.metadata = Some(json!({"source":"async function main() { return 7; }",
                "journal":{},"dispatch":snapshot_dispatch}));
            job.result = Some(json!({"journal":{},"dispatch":live_dispatch,"pending":[]}));
        }).unwrap().unwrap();
        assert_eq!(application.resume_run(&job.id, catalog::WorkflowResumeSource::Same, &[]).await,
            Err("workflow_resume_requires_reconciliation"));
        assert_eq!(application.jobs.get(&job.id).unwrap().unwrap(), before);
    }
}


#[tokio::test]
async fn retained_ask_error_cannot_hide_live_unknown_dispatch() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application.jobs.start("workflow", "cancelled-retained-error", None).unwrap();
    let key = "0:agent.ask";
    let journal = Journal::from([
        (key.into(), revised_err("synthetic unknown", 1, 0)),
        ("1:exec".into(), native_resume_receipt(Some("exec_spawn_failed"), 2, 0)),
    ]);
    let before = application.jobs.update(&job.id, |job| {
        job.state = JobState::Cancelled;
        job.metadata = Some(json!({"source":"async function main() { return 7; }",
            "journal":journal,"dispatch":{}}));
        job.result = Some(json!({"journal":journal,"dispatch":{(key):{
            "stage":"reconcile","tool_loop_state":{"rounds":1,"toolCalls":1,
            "mutations":{"fixture":"unknown"}}}},"pending":[]}));
    }).unwrap().unwrap();
    assert_eq!(application.resume_run(&job.id, catalog::WorkflowResumeSource::Same, &[]).await,
        Err("workflow_resume_requires_reconciliation"));
    assert_eq!(application.jobs.get(&job.id).unwrap().unwrap(), before);
}


#[tokio::test]
async fn exact_same_generation_success_keeps_confirmed_dispatch() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application.jobs.start("workflow", "cancelled-settled-ask", None).unwrap();
    let key = "0:agent.ask";
    let journal = Journal::from([
        (key.into(), revised_ok(json!(7), 1, 0)),
        ("1:exec".into(), native_resume_receipt(Some("exec_spawn_failed"), 2, 0)),
    ]);
    let dispatch = json!({(key):{"stage":"awaiting","session_ref":"fixture",
        "tool_loop_state":{"rounds":1,"toolCalls":1,"mutations":{"fixture":"accepted"}}}});
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Cancelled;
        job.metadata = Some(json!({"source":"async function main() { return 7; }",
            "journal":journal,"dispatch":dispatch,"generations":{(key):3}}));
        job.result = Some(json!({"journal":journal,"dispatch":dispatch,
            "generations":{(key):3},"pending":[]}));
    }).unwrap();
    let resumed = application.resume_run(&job.id, catalog::WorkflowResumeSource::Same, &[]).await.unwrap();
    let metadata = resumed.metadata.as_ref().unwrap();
    assert_eq!(metadata["journal"], json!(journal));
    assert_eq!(metadata["dispatch"], dispatch);
    assert_eq!(metadata["generations"][key], 3);
}

#[tokio::test]
async fn a_rerun_of_a_failed_answer_records_the_generation_its_chat_is_named_after() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application.jobs.start("workflow", "named-rerun", None).unwrap();
    let key = "0:agent.ask";
    let journal = Journal::from([(key.into(), revised_err("answer lost", 1, 0))]);
    let dispatch = json!({(key):{"stage":"answered"}});
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Failed;
        job.metadata = Some(json!({"source":"async function main() { return 7; }",
            "journal":journal,"dispatch":dispatch,"generations":{(key):3}}));
        job.result = Some(json!({"journal":journal,"dispatch":dispatch,"generations":{(key):3},"pending":[]}));
    }).unwrap();
    let resumed = application.resume_run(&job.id, catalog::WorkflowResumeSource::Same, &[]).await.unwrap();
    let result = resumed.result.as_ref().unwrap();
    assert_eq!(result["generations"][key], 4);
    assert_eq!(resumed.metadata.as_ref().unwrap()["named_generations"][key], 4);
}

#[tokio::test]
async fn named_step_completes_through_the_application() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .start_run(
            "named-step".into(),
            "async function main() { return step('arch', async () => 42); }".into(),
            Value::Null,
        )
        .unwrap();
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.result, Some(json!(42)));
}

#[test]
fn named_step_replay_preserves_undefined_separately_from_null() {
    let source = r#"async function main() { const missing = await step("missing", async () => {}); const explicitNull = await step("explicit-null", async () => null); return [missing === undefined ? "undefined" : "not-undefined", explicitNull === null ? "null" : "not-null"]; }"#;
    let StepResult::Suspended(first) = run_step(source, &Journal::new(), &Value::Null) else { panic!("first step must be journaled"); };
    assert_eq!(first[0].args, json!({"undefined": true})); let mut journal = Journal::new();
    journal.insert(first[0].key.clone(), workflows_core::journal::step_journal_value(&first[0].args));
    let StepResult::Suspended(second) = run_step(source, &journal, &Value::Null) else { panic!("null step must be journaled"); };
    assert_eq!(second[0].args, json!({"value": null}));
    journal.insert(second[0].key.clone(), workflows_core::journal::step_journal_value(&second[0].args));
    assert_eq!(run_step(source, &journal, &Value::Null), StepResult::Completed(json!(["undefined", "null"])));
}

#[test]
fn named_step_replays_without_running_its_body() {
    let source = r#"async function main() {
            return step("arch", async s => s.mcp("target", "inspect", {}));
        }"#;
    let StepResult::Suspended(calls) = run_step(source, &Journal::new(), &Value::Null) else {
        panic!("step must suspend on its scoped call");
    };
    assert_eq!(calls[0].key, "step:arch#1@-/0:mcp");
    let mut journal = Journal::new();
    add(&mut journal, &calls[0].key, json!({"answer": 7}));
    let StepResult::Suspended(completed) = run_step(source, &journal, &Value::Null) else {
        panic!("step completion must be journaled");
    };
    assert_eq!(completed[0].key, "step:arch#1@-");
    add(&mut journal, &completed[0].key, json!({"answer": 7}));
    assert_eq!(
        run_step(source, &journal, &Value::Null),
        StepResult::Completed(json!({"answer": 7}))
    );
}

#[test]
fn step_occurrences_and_changed_dependencies_have_distinct_keys() {
    let source = r#"async function main(args) {
            const first = await step("review", { deps: { round: args.round } }, async s => s.now());
            return step("review", { deps: { round: args.round + 1 } }, async s => s.now());
        }"#;
    let StepResult::Suspended(first) = run_step(source, &Journal::new(), &json!({"round": 1}))
    else {
        panic!()
    };
    assert!(first[0].key.starts_with("step:review#1@"));
    let first_key = first[0].key.clone();
    let mut journal = Journal::new();
    add(&mut journal, &first_key, json!(1));
    let StepResult::Suspended(done) = run_step(source, &journal, &json!({"round": 1})) else {
        panic!()
    };
    let step_key = done[0].key.clone();
    add(&mut journal, &step_key, json!(1));
    let StepResult::Suspended(second) = run_step(source, &journal, &json!({"round": 1})) else {
        panic!()
    };
    assert!(second[0].key.starts_with("step:review#2@"));
    assert_ne!(first_key.split('/').next(), second[0].key.split('/').next());
    let StepResult::Suspended(changed) =
        run_step(source, &Journal::new(), &json!({"round": 2}))
    else {
        panic!()
    };
    assert_ne!(first_key, changed[0].key);
}

#[test]
fn nested_step_keys_are_scoped_by_their_parent() {
    let source = r#"async function main() {
            await step("left", async s => s.step("check", async n => n.now()));
            return step("right", async s => s.step("check", async n => n.now()));
        }"#;
    let StepResult::Suspended(left) = run_step(source, &Journal::new(), &Value::Null) else {
        panic!()
    };
    assert!(left[0].key.starts_with("step:left#1@-/step:check#1@-"));
    let mut journal = Journal::new();
    add(&mut journal, &left[0].key, json!(1));
    let StepResult::Suspended(left_inner_done) = run_step(source, &journal, &Value::Null)
    else {
        panic!()
    };
    add(&mut journal, &left_inner_done[0].key, json!(1));
    let StepResult::Suspended(left_done) = run_step(source, &journal, &Value::Null) else {
        panic!()
    };
    add(&mut journal, &left_done[0].key, json!(1));
    let StepResult::Suspended(right) = run_step(source, &journal, &Value::Null) else {
        panic!()
    };
    assert!(right[0].key.starts_with("step:right#1@-/step:check#1@-"));
}

#[test]
fn save_rejects_bare_facade_calls_inside_step_body() {
    for (call, expected) in [("ask(\"wrong\")", "use s.ask()"), ("exec({argv:[\"true\"]})", "use s.exec()") ] {
        let error = validate_source(&format!(
            "export default async function main() {{ return step(\"bad\", async s => {call}); }}"
        )).unwrap_err().to_string();
        assert!(error.contains(expected), "{error}");
    }
    validate_source(r#"export default async function main() {
            return step("build", async s => s.exec({argv:["true"]}));
        }"#).unwrap();
}

#[test]
fn save_allows_a_local_function_named_step() {
    validate_source(
        r#"export default async function main() {
                const step = (_name: string, fn: () => unknown) => fn();
                return step("local", async () => log("allowed outside facade step"));
            }"#,
    )
    .unwrap();
}

#[test]
fn artifact_helper_suspends_through_run_step() {
    let StepResult::Suspended(calls) = run_step(
        r##"async function main() { await artifact("report", "# Ready", {title:"Report", kind:"markdown", primary:true}); }"##,
        &Journal::new(),
        &Value::Null,
    ) else {
        panic!("artifact must be a durable call");
    };
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].kind, "artifact");
    assert_eq!(calls[0].args["id"], "report");
}

#[path = "resume_frontier_same_value.rs"]
mod resume_frontier_same_value;

#[test]
fn slash_in_step_name_survives_source_change_and_matches_rerun_filter() {
    let source = r#"async function main() {
            return step("build/test", async s => s.ask("build"));
        }"#;
    let changed_source = r#"async function main() {
            const changed = true;
            return step("build/test", async s => s.ask(changed ? "build v2" : "build"));
        }"#;
    let StepResult::Suspended(call) = run_step(source, &Journal::new(), &Value::Null) else {
        panic!("step must dispatch its effect")
    };
    assert!(call[0].key.starts_with("step:build%2Ftest#1@-/"), "{}", call[0].key);
    let mut distinct_keys = Vec::new();
    for name in ["a%b", "a/b", "a#b", "a@b", "plain-name_1.test", "two words"] {
        let source = format!("async function main() {{ return step(\"{name}\", async s => s.ask(\"effect\")); }}");
        let StepResult::Suspended(calls) = run_step(&source, &Journal::new(), &Value::Null) else {
            panic!("{name} must dispatch")
        };
        distinct_keys.push(calls[0].key.clone());
        let expected = match name {
            "a%b" => "step:a%25b#1@-",
            "a/b" => "step:a%2Fb#1@-",
            "a#b" => "step:a%23b#1@-",
            "a@b" => "step:a%40b#1@-",
            "plain-name_1.test" => "step:plain-name_1.test#1@-",
            "two words" => "step:two words#1@-",
            _ => unreachable!(),
        };
        assert!(calls[0].key.starts_with(expected), "{name}: {}", calls[0].key);
    }
    let distinct: std::collections::HashSet<_> = distinct_keys.iter().collect();
    assert_eq!(distinct.len(), distinct_keys.len());
    let mut journal = Journal::new();
    add(&mut journal, &call[0].key, json!("built"));
    let StepResult::Suspended(done) = run_step(source, &journal, &Value::Null) else {
        panic!("step completion must be journaled")
    };
    assert_eq!(done[0].key, "step:build%2Ftest#1@-");
    add(&mut journal, &done[0].key, json!("built"));
    assert!(matches!(run_step(source, &journal, &Value::Null), StepResult::Completed(_)));

    let after_source_change = resume_journal(&journal, true, &[]);
    assert!(after_source_change.contains_key("step:build%2Ftest#1@-"));
    assert!(matches!(
        run_step(changed_source, &after_source_change, &Value::Null),
        StepResult::Completed(_)
    ));

    let rerun = resume_journal(&journal, false, &["build/test".into()]);
    assert!(!rerun.contains_key("step:build%2Ftest#1@-"));
    let StepResult::Suspended(reissued) = run_step(source, &rerun, &Value::Null) else {
        panic!("rerun by the original step name must dispatch again")
    };
    assert!(reissued[0].key.starts_with("step:build%2Ftest#1@-/"), "{}", reissued[0].key);
}
