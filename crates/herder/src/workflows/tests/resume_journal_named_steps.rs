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
