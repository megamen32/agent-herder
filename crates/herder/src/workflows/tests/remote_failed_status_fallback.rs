use super::*;

const KEY: &str = "0:agent.ask";

/// A Claude Code owner on another instance: its status says `failed` with the failure text and no `event`.
struct FailedOwner(Value);

impl ApplicationPort for FailedOwner {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        let answer = match request {
            catalog::Request::Session(catalog::Session::Messages { .. }) => json!({"messages": []}),
            _ => self.0.clone(),
        };
        Box::pin(async move { Some(CallToolResult::structured(answer)) })
    }
}

/// The first model's chat never answers by itself; the second model's chat does.
struct SecondAnswers;

impl WorkflowCompletionReader for SecondAnswers {
    fn completion(&self, native: &str, _: Option<&str>) -> Result<Option<WorkflowCompletion>, String> {
        Ok((native != "native-0").then(|| WorkflowCompletion { message_id: "final".into(), text: "done".into() }))
    }
}

/// Herder c0163545, 29.12 17:18-17:23 MSK: a remote Claude Code worker ended its turn at once with
/// `quota exhausted`, and the ask failed for good instead of going to the next model of its route.
#[tokio::test]
async fn a_remote_turn_failed_without_an_event_goes_to_the_next_model_but_an_unknown_one_is_never_sent_again() {
    let failure = json!({"message": "quota exhausted", "resetsAt": 1798557600u64});
    for (status, state, models) in [
        (json!({"status": "failed", "failure": failure.clone()}), JobState::Completed, vec!["first", "second"]),
        // The child says nothing about its turn: the prompt may be running there, so it is not sent anywhere again.
        (json!({"status": "unknown", "failure": failure}), JobState::Failed, vec!["first"]),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(RetryingChild::default());
        let application = retry_host(directory.path(), &child, Arc::new(SecondAnswers));
        let source = "async function main() { return await ask('work', { route: [{ model: 'first', retries: 0 }, { model: 'second' }] }); }";
        let run = application.start_run("remote-failed-status".into(), source.into(), Value::Null).unwrap();
        wait_for_dispatch(&application, &run.id, "dispatched").await;
        // The first model's chat lives on another instance, and its prompt was accepted there.
        application
            .jobs
            .update(&run.id, |job| {
                let dispatch = &mut job.result.as_mut().unwrap()["dispatch"][KEY];
                dispatch["remote"] = json!(true);
                dispatch["turn_id"] = json!("turn-1");
            })
            .unwrap();
        let saved = application.jobs.get(&run.id).unwrap().unwrap().result.unwrap();
        let call: PendingCall = serde_json::from_value(
            saved["pending"].as_array().unwrap().iter().find(|call| call["key"] == KEY).unwrap().clone(),
        )
        .unwrap();
        let port: Arc<dyn ApplicationPort> = Arc::new(FailedOwner(status.clone()));
        application.poll_remote_through(&port, &run.id, source, &Journal::default(), &call, &saved["dispatch"][KEY]);
        while !application.inflight.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let done = terminal_with_ticks(&application, &run.id).await;
        assert_eq!(done.state, state, "{status}: {:?}", done.error);
        let events = child.0.lock().unwrap().clone();
        let created: Vec<_> = events.iter().filter(|event| event["op"] == "create").map(|event| event["model"].clone()).collect();
        assert_eq!(created, models.iter().map(|model| json!(model)).collect::<Vec<_>>(), "{status}: {events:?}");
        assert_eq!(
            events.iter().filter(|event| event["op"] == "deliver").count(),
            models.len(),
            "{status}: one delivery per model, never the same prompt twice to one chat"
        );
        if state == JobState::Completed {
            assert_eq!(done.result, Some(json!("done")), "{done:?}");
        }
    }
}
