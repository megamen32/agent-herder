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
    let runs = queued_behind(directory, child, "async function main() { return await ask('expired', { model: 'sol', maxMs: 20000 }); }").await;
    set(&runs.0, &runs.1, "started_at", json!(1));
    runs
}

async fn queued_behind(directory: &std::path::Path, child: &Arc<DeadChat>, source: &str) -> (Arc<WorkflowApplication>, String, String) {
    let mut application = hosted(directory, child.clone());
    Arc::get_mut(Arc::get_mut(&mut application).unwrap().host.as_mut().unwrap()).unwrap().reader = child.clone();
    application.slots.lock().unwrap().limits.insert(("test-instance".into(), "sol".into()), 1);
    let first = application.start_run("expired".into(), source.into(), Value::Null).unwrap().id;
    wait_for_dispatch(&application, &first, "dispatched").await;
    let second = application.start_run("queued".into(),
        "async function main() { return await ask('queued', { model: 'sol' }); }".into(), Value::Null).unwrap().id;
    wait_for_dispatch(&application, &second, "queued_for_slot").await;
    (application, first, second)
}

fn set(application: &WorkflowApplication, id: &str, field: &str, value: Value) {
    application.jobs.update(id, |job| job.result.as_mut().unwrap()["dispatch"][FIRST][field] = value.clone()).unwrap();
}

#[tokio::test]
async fn an_abandoned_predecessor_releases_its_slot_while_the_run_keeps_waiting() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(DeadChat::default());
    let source = "async function main() {
        try { return await ask('first', { model: 'sol', maxMs: 20000, retries: 1 }); }
        catch (error) { if (!String(error).includes('outcome unknown')) throw error; await sleep(60000); }
    }";
    let (application, first, second) = queued_behind(directory.path(), &child, source).await;

    let result = application.jobs.get(&first).unwrap().unwrap().result.unwrap();
    let journal = serde_json::from_value(result["journal"].clone()).unwrap();
    let call = serde_json::from_value(result["pending"][0].clone()).unwrap();
    application.fail_ask(&first, source, &journal, &call, "quota");
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let result = application.jobs.get(&first).unwrap().unwrap().result.unwrap();
            if result["pending"][0]["args"]["continue_key"] == FIRST { break; }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }).await.expect("retry is pending before it takes over the slot");
    assert!(first_dispatch(&application, &first)["slot"].is_array());
    set(&application, &first, "started_at", json!(1));
    set(&application, &first, "expiry_seen_at", json!(1));
    application.tick();
    assert!(first_dispatch(&application, &first)["slot"].is_null());
    wait_for_dispatch(&application, &second, "dispatched").await;
    assert_eq!(count(&child, "deliver"), 2);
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
