use super::*;
use crate::application::coordination::{
    channel::{GoalState, Task},
    hand_out::{self, Answer, Ended},
};
use tokio::sync::Notify;

struct BusyDelivery {
    child: Arc<RetryingChild>,
    deliveries: AtomicUsize,
    effect: &'static str,
    confirm_receipt: bool,
    hold_second_refusal: Option<(Arc<Notify>, Arc<Notify>)>,
}

impl ApplicationPort for BusyDelivery {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if let catalog::Request::Deliver(catalog::Deliver::Receipt {
                session_ref,
                request_key,
                reconcile,
            }) = &request
            {
                if !self.confirm_receipt {
                    return None;
                }
                assert_eq!(self.effect, "unknown");
                assert!(reconcile);
                let mut events = self.child.0.lock().unwrap();
                assert_eq!(events[1]["key"].as_str(), Some(request_key.as_str()));
                events.push(json!({"op":"receipt","ref":session_ref}));
                return Some(CallToolResult::structured(json!({
                    "found": true,
                    "state": "confirmed",
                    "native_receipt": {"native_id": "fixture-turn"}
                })));
            }
            let number = matches!(request, catalog::Request::Deliver(catalog::Deliver::Session { .. }))
                .then(|| self.deliveries.fetch_add(1, Ordering::SeqCst));
            // The fake records the wire request even when this port refuses it.
            let result = self.child.call(identity, request).await;
            if number == Some(1)
                && let Some((entered, release)) = &self.hold_second_refusal
            {
                entered.notify_one();
                release.notified().await;
            }
            if number == Some(0) || number == Some(1) && self.hold_second_refusal.is_some() {
                Some(CallToolResult::structured_error(
                    json!({"code":"node_busy","effect":self.effect}),
                ))
            } else {
                result
            }
        })
    }
}

struct Completed;

impl WorkflowCompletionReader for Completed {
    fn completion(&self, _: &str, _: Option<&str>) -> Result<Option<WorkflowCompletion>, String> {
        Ok(Some(WorkflowCompletion {
            message_id: "final".into(),
            text: "done".into(),
        }))
    }
}

fn busy_host(
    directory: &Path,
    effect: &'static str,
    confirm_receipt: bool,
    hold_second_refusal: Option<(Arc<Notify>, Arc<Notify>)>,
) -> (WorkflowApplication, Arc<RetryingChild>) {
    let child = Arc::new(RetryingChild::default());
    let mut application = retry_host(directory, &child, Arc::new(Completed));
    Arc::get_mut(application.host.as_mut().unwrap())
        .unwrap()
        .deliver = Arc::new(BusyDelivery {
        child: child.clone(),
        deliveries: AtomicUsize::new(0),
        effect,
        confirm_receipt,
        hold_second_refusal,
    });
    (application, child)
}

const ASK: &str = "async function main() {
  try {
    const answer = await ask('work', { route: [
      { model: 'm', retries: 2, backoffMs: 1 }, { model: 'fallback' }
    ] });
    return { outcome: answer === 'done' ? 'done' : 'not_done' };
  } catch (error: any) {
    return { outcome: error.unsent === true && error.busy === true ? 'unsent' : 'lost',
             result: String(error) };
  }
}";

#[tokio::test]
async fn busy_delivery_retries_the_original_message_on_the_same_chat() {
    let directory = tempfile::tempdir().unwrap();
    let (application, child) = busy_host(directory.path(), "none", false, None);
    let run = application
        .start_run("busy-delivery".into(), ASK.into(), Value::Null)
        .unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;

    assert_eq!(done.result, Some(json!({"outcome":"done"})), "{done:?}");
    let events = child.0.lock().unwrap();
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(events[0]["op"], "create");
    for event in &events[1..] {
        assert_eq!(event["op"], "deliver");
        assert_eq!(event["ref"], "child-0");
        assert_eq!(event["text"], "work");
    }
}

#[tokio::test]
async fn repeated_busy_delivery_past_the_window_leaves_the_item_open() {
    let directory = tempfile::tempdir().unwrap();
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let (application, child) = busy_host(
        directory.path(),
        "none",
        false,
        Some((entered.clone(), release.clone())),
    );
    let run = application
        .start_run("busy-delivery-window".into(), ASK.into(), Value::Null)
        .unwrap();

    // Expire the original window on the second refusal without sleeping five minutes.
    tokio::time::timeout(std::time::Duration::from_secs(10), async {
        let entered = entered.notified();
        tokio::pin!(entered);
        loop {
            application.tick();
            tokio::select! {
                _ = &mut entered => break,
                _ = tokio::time::sleep(std::time::Duration::from_millis(10)) => {}
            }
        }
    })
    .await
    .expect("the same chat should reach the second delivery");
    application
        .jobs
        .update(&run.id, |job| {
            let result = job.result.as_mut().unwrap();
            let key = result["pending"][0]["key"].as_str().unwrap().to_owned();
            result["dispatch"][key]["started_at"] = json!(1);
        })
        .unwrap();
    release.notify_one();

    let done = terminal_with_ticks(&application, &run.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    let answer: Answer = serde_json::from_value(done.result.unwrap()).unwrap();
    assert_eq!(answer.outcome, Ended::Unsent);
    let task = Task {
        tries: 2, // A Lost outcome would block the item and return it to its author.
        ..Task::default()
    };
    let change = hand_out::change(&task, &answer, 0);
    assert_eq!(change.state, GoalState::Open);
    assert_eq!(change.due, None);
    assert_eq!(change.tries, None);
    let events = child.0.lock().unwrap();
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(events[0]["op"], "create");
    for event in &events[1..] {
        assert_eq!(event["op"], "deliver");
        assert_eq!(event["ref"], "child-0");
    }
}

#[tokio::test]
async fn unknown_delivery_effect_is_not_retried() {
    let directory = tempfile::tempdir().unwrap();
    let (application, child) = busy_host(directory.path(), "unknown", false, None);
    let run = application
        .start_run("unknown-delivery".into(), ASK.into(), Value::Null)
        .unwrap();
    wait_for_dispatch(&application, &run.id, "awaiting_receipt").await;
    application
        .jobs
        .update(&run.id, |job| {
            let result = job.result.as_mut().unwrap();
            let key = result["pending"][0]["key"].as_str().unwrap().to_owned();
            // The ask has no wall clock limit here, so the receipt deadline is what ends it:
            // past it herder gives the unknown effect up and never sends the message again.
            result["dispatch"][key]["dispatched_at"] = json!(1);
        })
        .unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;

    let events = child.0.lock().unwrap();
    assert_eq!(events.len(), 2, "{events:?}");
    assert_eq!(events[0]["op"], "create");
    assert_eq!(events[1]["op"], "deliver");
    let result = done.result.as_ref().expect("caught delivery error");
    assert_eq!(result["outcome"], "lost", "{done:?}");
    assert!(
        result["result"].as_str().unwrap().contains("outcome unknown"),
        "{done:?}"
    );
}

#[tokio::test]
async fn unknown_delivery_effect_is_confirmed_by_receipt_without_resending() {
    let directory = tempfile::tempdir().unwrap();
    let (application, child) = busy_host(directory.path(), "unknown", true, None);
    let run = application
        .start_run("unknown-delivery-confirmed".into(), ASK.into(), Value::Null)
        .unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;

    assert_eq!(done.result, Some(json!({"outcome":"done"})), "{done:?}");
    let events = child.0.lock().unwrap();
    assert_eq!(events.len(), 3, "{events:?}");
    assert_eq!(events[0]["op"], "create");
    assert_eq!(events[1]["op"], "deliver");
    assert_eq!(events[2], json!({"op":"receipt","ref":"child-0"}));
}
