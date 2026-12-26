//! An expired ask whose turn never proves its end must not hold the run for ever.
use super::*;

/// A chat that takes the prompt and then never answers, not even to a stop.
#[derive(Default)]
struct DeadChat(RetryingChild);

impl ApplicationPort for DeadChat {
    fn call<'a>(&'a self, identity: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let mut stop = false;
            if let catalog::Request::Stop(catalog::Stop::Stop { expected_delivery_key, .. }) = &request {
                stop = true;
                // A late stop must name this delivery, or it may hit the next turn of the chat.
                let sent = self.0.0.lock().unwrap().iter().find(|event| event["op"] == "deliver").unwrap()["key"].clone();
                assert_eq!(json!(expected_delivery_key), sent);
            }
            let answer = self.0.call(identity, request).await;
            if stop { None } else { answer }
        })
    }
}

impl WorkflowCompletionReader for DeadChat {
    fn completion(&self, _: &str, _: Option<&str>) -> Result<Option<WorkflowCompletion>, String> {
        Ok(None)
    }
}

const FIRST: &str = "0:agent.ask";

fn count(child: &DeadChat, op: &str) -> usize {
    child.0.0.lock().unwrap().iter().filter(|event| event["op"] == op).count()
}

/// One run holds the only slot with an expired ask, a second one waits for the slot.
async fn expired_and_queued(directory: &std::path::Path, child: &Arc<DeadChat>) -> (Arc<WorkflowApplication>, String, String) {
    let mut application = hosted(directory, child.clone());
    Arc::get_mut(Arc::get_mut(&mut application).unwrap().host.as_mut().unwrap()).unwrap().reader = child.clone();
    application.slots.lock().unwrap().limits.insert(("test-instance".into(), "sol".into()), 1);
    let start = |id: &str, options: &str| {
        let source = format!("async function main() {{ return await ask('{id}', {{ model: 'sol'{options} }}); }}");
        application.start_run(id.into(), source, Value::Null).unwrap().id
    };
    let first = start("expired", ", maxMs: 20000");
    wait_for_dispatch(&application, &first, "dispatched").await;
    let second = start("queued", "");
    wait_for_dispatch(&application, &second, "queued_for_slot").await;
    set(&application, &first, "started_at", json!(1));
    (application, first, second)
}

fn set(application: &WorkflowApplication, id: &str, field: &str, value: Value) {
    application.jobs.update(id, |job| job.result.as_mut().unwrap()["dispatch"][FIRST][field] = value.clone()).unwrap();
}

#[tokio::test]
async fn an_unconfirmed_stop_ends_the_ask_after_the_grace_and_frees_its_slot() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(DeadChat::default());
    let (application, first, second) = expired_and_queued(directory.path(), &child).await;
    tokio::time::timeout(Duration::from_secs(5), async {
        while count(&child, "stop") == 0 {
            application.tick();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.expect("an ask that expired long ago is still stopped first");
    let waiting = first_dispatch(&application, &first);
    assert!(waiting["slot"].is_array() && waiting["expiry_seen_at"].is_u64(), "{waiting}");

    set(&application, &first, "expiry_seen_at", json!(1));
    let done = terminal_with_ticks(&application, &first).await;
    assert_eq!(done.state, JobState::Failed);
    assert!(done.error.unwrap().contains("outcome unknown"));
    wait_for_dispatch(&application, &second, "dispatched").await;
    assert_eq!(count(&child, "deliver"), 2, "one send for each run, none again");
}

#[tokio::test]
async fn a_delivery_without_a_receipt_ends_too() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(DeadChat::default());
    let (application, first, second) = expired_and_queued(directory.path(), &child).await;
    set(&application, &first, "schema_attempts", json!(1)); // a correction has no receipt deadline of its own
    set(&application, &first, "awaiting_receipt", json!(true));
    application.tick();
    let waiting = first_dispatch(&application, &first);
    assert!(waiting["expiry_seen_at"].is_u64() && waiting["slot"].is_array(), "{waiting}");
    assert!(!application.jobs.get(&first).unwrap().unwrap().state.terminal(), "the grace is kept");

    set(&application, &first, "expiry_seen_at", json!(1));
    let done = terminal_with_ticks(&application, &first).await;
    assert!(done.error.unwrap().contains("outcome unknown"));
    wait_for_dispatch(&application, &second, "dispatched").await;
    assert_eq!(count(&child, "deliver"), 2);
}

#[tokio::test]
async fn an_ask_with_a_hung_read_gets_its_stop_before_the_slot_is_freed() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(DeadChat::default());
    let (application, first, second) = expired_and_queued(directory.path(), &child).await;
    let read = format!("poll:{first}:{FIRST}");
    tokio::time::timeout(Duration::from_secs(5), async {
        while !application.claim_ask_task(&read, &first) {
            tokio::task::yield_now().await;
        }
    }).await.expect("the last read ends");

    application.tick();
    assert_eq!(count(&child, "stop"), 0, "a read in flight may still bring the answer");
    set(&application, &first, "expiry_seen_at", json!(1));
    let done = terminal_with_ticks(&application, &first).await;
    assert!(done.error.unwrap().contains("outcome unknown"));
    wait_for_dispatch(&application, &second, "dispatched").await;
    assert_eq!(count(&child, "stop"), 1);
    assert_eq!(count(&child, "deliver"), 2);
}
