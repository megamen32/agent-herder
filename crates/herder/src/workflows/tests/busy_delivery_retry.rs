use super::*;

struct BusyDelivery {
    child: Arc<RetryingChild>,
    deliveries: AtomicUsize,
    effect: &'static str,
    always_busy: bool,
    hold: Option<(Arc<tokio::sync::Notify>, Arc<tokio::sync::Notify>)>,
}

impl ApplicationPort for BusyDelivery {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let is_delivery = matches!(request, catalog::Request::Deliver(_));
            let delivery_number =
                is_delivery.then(|| self.deliveries.fetch_add(1, Ordering::SeqCst));
            let result = self.child.call(identity, request).await;
            let refused = delivery_number.is_some_and(|number| self.always_busy || number == 0);
            if refused && let Some((entered, release)) = &self.hold {
                entered.notify_one();
                release.notified().await;
            }
            if refused {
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

#[tokio::test]
async fn a_delivery_refused_as_node_busy_is_retried_on_the_same_chat() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(RetryingChild::default());
    let busy = Arc::new(BusyDelivery {
        child: child.clone(),
        deliveries: AtomicUsize::new(0),
        effect: "none",
        always_busy: false,
        hold: None,
    });
    let mut application = retry_host(directory.path(), &child, Arc::new(Completed));
    Arc::get_mut(application.host.as_mut().unwrap())
        .unwrap()
        .create = busy.clone();
    Arc::get_mut(application.host.as_mut().unwrap())
        .unwrap()
        .deliver = busy;

    let source = "async function main() {
      try {
        const answer = await ask('work', { route: [{ model: 'm', retries: 2, backoffMs: 1 }] });
        return { outcome: answer === 'done' ? 'done' : 'not_done' };
      } catch (error: any) {
        return { outcome: error.unsent === true ? 'unsent' : 'lost', error: String(error) };
      }
    }";
    compile_workflow(source).unwrap();
    let run = application
        .start_run("busy-delivery".into(), source.into(), Value::Null)
        .unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;

    assert_eq!(done.result, Some(json!({"outcome":"done"})), "{done:?}");
    let events = child.0.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event["op"] == "create")
            .count(),
        1,
        "one worker chat: {events:?}"
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event["op"] == "deliver")
            .count(),
        2,
        "the same chat receives the message twice: {events:?}"
    );
}

#[tokio::test]
async fn busy_past_the_window_returns_unsent_without_closing_the_item() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(RetryingChild::default());
    let entered = Arc::new(tokio::sync::Notify::new());
    let release = Arc::new(tokio::sync::Notify::new());
    let busy = Arc::new(BusyDelivery {
        child: child.clone(),
        deliveries: AtomicUsize::new(0),
        effect: "none",
        always_busy: true,
        hold: Some((entered.clone(), release.clone())),
    });
    let mut application = retry_host(directory.path(), &child, Arc::new(Completed));
    Arc::get_mut(application.host.as_mut().unwrap())
        .unwrap()
        .create = busy.clone();
    Arc::get_mut(application.host.as_mut().unwrap())
        .unwrap()
        .deliver = busy;

    let source = "async function main() {
      try {
        await ask('work', { route: [{ model: 'm', retries: 2, backoffMs: 1 }] });
        return { outcome: 'done' };
      } catch (error: any) {
        return { outcome: error.unsent === true ? 'unsent' : 'lost', error: String(error) };
      }
    }";
    compile_workflow(source).unwrap();
    let run = application
        .start_run("busy-delivery-window".into(), source.into(), Value::Null)
        .unwrap();

    let entered_wait = entered.notified();
    entered_wait.await;
    application
        .jobs
        .update(&run.id, |job| {
            job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["started_at"] = json!(1);
        })
        .unwrap();
    release.notify_one();

    let done = terminal_with_ticks(&application, &run.id).await;
    assert_eq!(
        done.result.as_ref().unwrap()["outcome"],
        "unsent",
        "{done:?}"
    );
    assert_eq!(
        done.state,
        JobState::Completed,
        "the workflow reports an open item: {done:?}"
    );
    let events = child.0.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event["op"] == "create")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event["op"] == "deliver")
            .count(),
        1
    );
}

#[tokio::test]
async fn unknown_delivery_effect_is_not_retried() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(RetryingChild::default());
    let busy = Arc::new(BusyDelivery {
        child: child.clone(),
        deliveries: AtomicUsize::new(0),
        effect: "unknown",
        always_busy: false,
        hold: None,
    });
    let mut application = retry_host(directory.path(), &child, Arc::new(Completed));
    Arc::get_mut(application.host.as_mut().unwrap())
        .unwrap()
        .create = busy.clone();
    Arc::get_mut(application.host.as_mut().unwrap())
        .unwrap()
        .deliver = busy;

    let source = "async function main() {
      try {
        const answer = await ask('work', { route: [{ model: 'm', retries: 2, backoffMs: 1 }] });
        return { outcome: answer === 'done' ? 'done' : 'not_done' };
      } catch (error: any) {
        return { outcome: error.unsent === true ? 'unsent' : 'lost', error: String(error) };
      }
    }";
    compile_workflow(source).unwrap();
    let run = application
        .start_run("unknown-delivery".into(), source.into(), Value::Null)
        .unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;

    let events = child.0.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event["op"] == "create")
            .count(),
        1
    );
    assert_eq!(
        events
            .iter()
            .filter(|event| event["op"] == "deliver")
            .count(),
        1,
        "an unknown effect is never sent twice: {events:?}"
    );
    assert_ne!(
        done.result.as_ref().unwrap()["outcome"],
        "unsent",
        "{done:?}"
    );
}
