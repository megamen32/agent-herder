use super::*;

/// The engine writes in the journal what class of failure ended an ask, and the guest's `ask` tells
/// the workflow which place refused the sign-in: the hand-out names it to herder (hand_out_route.rs).
#[tokio::test]
async fn a_refused_sign_in_reaches_the_workflow_with_its_place() {
    for (error, refused) in [
        (r#"OpenCode turn reported an error: {"cause":"auth","class":null,"httpStatus":401,"message":"invalid api key"}"#, true),
        ("model not found", false),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(RetryingChild::default());
        let application = retry_host(directory.path(), &child, Arc::new(RetryObservation { events: child.clone(), error, terminal: true }));
        let source = r#"async function main() {
  try { return await ask('do it', { route: [{ instance: 'test-instance', model: 'p/m' }] }); }
  catch (error) { const fault = error as any; return { refused: fault.signInRefused === true, place: fault.signInRefused === true ? fault.place : null, said: String(error) }; }
}"#;
        let run = application.start_run("workflow-refused".into(), source.into(), Value::Null).unwrap();
        let done = terminal_with_ticks(&application, &run.id).await;
        assert_eq!(done.state, JobState::Completed, "{error}");
        let result = done.result.expect("the workflow answers");
        assert_eq!((result["refused"].clone(), result["place"].clone()), (json!(refused), if refused { json!("test-instance/p/m") } else { Value::Null }), "{error}: {result}");
        assert!(result["said"].as_str().unwrap().contains(error), "{result}");
    }
}
