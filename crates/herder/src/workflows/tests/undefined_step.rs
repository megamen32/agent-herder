use super::*;

#[test]
fn explicit_rerun_reexecutes_a_step_whose_saved_result_is_undefined() {
    let source = r#"async function main() {
        const value = await step("empty", async () => {});
        return value === undefined ? "undefined" : "not-undefined";
    }"#;
    let StepResult::Suspended(first) = run_step(source, &Journal::new(), &Value::Null) else {
        panic!("the first execution must persist its step result");
    };
    assert_eq!(first[0].args, json!({"undefined": true}));
    let mut journal = Journal::new();
    journal.insert(
        first[0].key.clone(),
        workflows_core::journal::step_journal_value(&first[0].args),
    );
    assert_eq!(
        run_step(source, &journal, &Value::Null),
        StepResult::Completed(json!("undefined"))
    );

    let mut rerun = workflows_core::resume::resume_journal(&journal, false, &["empty".into()]);
    assert!(rerun.is_empty());
    let StepResult::Suspended(repeated) = run_step(source, &rerun, &Value::Null) else {
        panic!("an explicitly rerun step must execute again");
    };
    assert_eq!(repeated[0].key, first[0].key);
    assert_eq!(repeated[0].args, json!({"undefined": true}));
    rerun.insert(
        repeated[0].key.clone(),
        workflows_core::journal::step_journal_value(&repeated[0].args),
    );
    assert_eq!(
        run_step(source, &rerun, &Value::Null),
        StepResult::Completed(json!("undefined"))
    );
}

#[tokio::test]
async fn live_workflow_observes_undefined_on_the_first_step_completion() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .start_run(
            "undefined-live".into(),
            r#"async function main() {
            const value = await step("empty", async () => {});
            return value === undefined ? "undefined" : "not-undefined";
        }"#
            .into(),
            Value::Null,
        )
        .unwrap();
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Completed);
    assert_eq!(done.result, Some(json!("undefined")));
}

#[tokio::test]
async fn undefined_step_journal_replays_after_workflow_registry_restart() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("owner.db");
    let source = r#"async function main() {
        const value = await step("empty", async () => {});
        await sleep(60000);
        return value === undefined ? "undefined" : "not-undefined";
    }"#;
    let application = WorkflowApplication::open(&database).unwrap();
    let job = application
        .start_run("undefined-restart".into(), source.into(), Value::Null)
        .unwrap();
    for _ in 0..100 {
        if application.jobs.get(&job.id).unwrap().unwrap().state == JobState::Waiting {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let saved = application.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(saved.state, JobState::Waiting);
    let saved_journal = saved.result.as_ref().unwrap()["journal"].clone();
    assert!(saved_journal
        .as_object()
        .unwrap()
        .keys()
        .any(|key| key.starts_with("step:empty#1@")));
    drop(application);

    let reopened = WorkflowApplication::open(&database).unwrap();
    let recovered = reopened.jobs.get(&job.id).unwrap().unwrap();
    let journal: Journal =
        serde_json::from_value(recovered.result.unwrap()["journal"].clone()).unwrap();
    let saved_step = journal
        .iter()
        .find(|(key, _)| key.starts_with("step:empty#1@"))
        .unwrap();
    fn is_undefined(value: &JournalValue) -> bool {
        match value {
            JournalValue::Undefined {
                undefined: true, ..
            } => true,
            JournalValue::Sequenced { settlement } => is_undefined(&settlement.result),
            _ => false,
        }
    }
    assert!(is_undefined(saved_step.1));
    let StepResult::Suspended(pending) = run_step(source, &journal, &Value::Null) else {
        panic!("the restarted workflow must continue at its pending sleep");
    };
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].kind, "sleep");
}
