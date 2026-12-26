use super::*;

#[tokio::test]
async fn decisions_replay_saved_answers_and_refuse_unknown_names() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let (run, compiled) = immediate_fixture(&app, "decisions", r#"
        async function main() {
            const answer = await decide('limit.carry', 'pending');
            try { await decide('unknown', {}); }
            catch (error) { return [answer, String(error).includes('unknown decision')]; }
            return [answer, false];
        }
    "#);
    app.advance(run.id.clone(), compiled.clone(), Journal::new()).await;
    let done = app.jobs.get(&run.id).unwrap().unwrap();
    assert_eq!(done.result, Some(json!(["drain", true])));
    let mut journal: Journal = serde_json::from_value(done.metadata.unwrap()["journal"].clone()).unwrap();
    assert_eq!(journal.len(), 2);
    // A previous version returned a different answer. Replay must not recompute it.
    for entry in journal.values_mut() {
        if let JournalValue::Ok { value, .. } = entry {
            *value = json!("previous");
        }
    }
    assert_eq!(run_step(&compiled, &journal, &Value::Null),
        StepResult::Completed(json!(["previous", true])));
}
