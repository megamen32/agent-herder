use super::*;

/// Seen live: six hand-out starts in one second, one refused at admission with
/// `node_busy` (nothing sent, no worker session). The refusal must be waited out
/// and the same start tried again, not ended as an unknown "lost" outcome.
#[tokio::test]
async fn a_start_refused_as_node_busy_is_tried_again_and_gives_one_worker() {
    struct BusyOnce {
        child: Arc<RetryingChild>,
        refused: AtomicUsize,
    }
    impl ApplicationPort for BusyOnce {
        fn call<'a>(
            &'a self,
            identity: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                if matches!(request, catalog::Request::Create(_))
                    && self.refused.fetch_add(1, Ordering::SeqCst) == 0
                {
                    // The exact reply of the MCP transport's admission (admission.rs).
                    return Some(CallToolResult::structured_error(
                        json!({"code":"node_busy","effect":"none"}),
                    ));
                }
                self.child.call(identity, request).await
            })
        }
    }
    struct Completed;
    impl WorkflowCompletionReader for Completed {
        fn completion(&self, _: &str, _: Option<&str>) -> Result<Option<WorkflowCompletion>, String> {
            Ok(Some(WorkflowCompletion { message_id: "final".into(), text: "done".into() }))
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(RetryingChild::default());
    let busy = Arc::new(BusyOnce { child: child.clone(), refused: AtomicUsize::new(0) });
    let mut application = retry_host(directory.path(), &child, Arc::new(Completed));
    Arc::get_mut(application.host.as_mut().unwrap()).unwrap().create = busy.clone();
    // The shape of hand-out.ts: one place with `retries: 2`, an error ends the item as
    // lost unless the engine proved that nothing was sent.
    let source = "async function main() {
      try {
        const answer = await ask('work', { route: [{ model: 'm', retries: 2, backoffMs: 1 }] });
        return { outcome: answer === 'done' ? 'done' : 'not_done' };
      } catch (error: any) { return { outcome: error.unsent === true ? 'unsent' : 'lost', error: String(error) }; }
    }";
    compile_workflow(source).unwrap();
    let run = application.start_run("busy-start".into(), source.into(), Value::Null).unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;
    assert_eq!(done.result, Some(json!({"outcome":"done"})), "{done:?}");
    assert_eq!(busy.refused.load(Ordering::SeqCst), 2, "refused once, accepted the second start");
    let events = child.0.lock().unwrap();
    assert_eq!(events.iter().filter(|event| event["op"] == "create").count(), 1, "one worker: {events:?}");
}

/// Seen live 30.12: the worker session was created, but its first letter was refused with
/// `node_busy` (nothing sent). The item was called lost and went back to its author.
#[tokio::test]
async fn a_first_letter_refused_as_node_busy_is_sent_again_to_the_same_worker() {
    struct BusyLetter {
        child: Arc<RetryingChild>,
        refused: AtomicUsize,
        busy: usize,
    }
    impl ApplicationPort for BusyLetter {
        fn call<'a>(
            &'a self,
            identity: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                if matches!(request, catalog::Request::Deliver(_))
                    && self.refused.fetch_add(1, Ordering::SeqCst) < self.busy
                {
                    return Some(CallToolResult::structured_error(
                        json!({"code":"node_busy","effect":"none"}),
                    ));
                }
                self.child.call(identity, request).await
            })
        }
    }
    struct Completed;
    impl WorkflowCompletionReader for Completed {
        fn completion(&self, _: &str, _: Option<&str>) -> Result<Option<WorkflowCompletion>, String> {
            Ok(Some(WorkflowCompletion { message_id: "final".into(), text: "done".into() }))
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(RetryingChild::default());
    let busy = Arc::new(BusyLetter { child: child.clone(), refused: AtomicUsize::new(0), busy: 3 });
    let mut application = retry_host(directory.path(), &child, Arc::new(Completed));
    Arc::get_mut(application.host.as_mut().unwrap()).unwrap().deliver = busy.clone();
    let source = "async function main() {
      try { return { outcome: await ask('work', { route: [{ model: 'm', retries: 2, backoffMs: 1 }] }) }; }
      catch (error: any) { return { outcome: error.unsent === true ? 'unsent' : 'lost', error: String(error) }; }
    }";
    compile_workflow(source).unwrap();
    let run = application.start_run("busy-letter".into(), source.into(), Value::Null).unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;
    assert_eq!(done.result, Some(json!({"outcome":"done"})), "{done:?}");
    let events = child.0.lock().unwrap();
    assert_eq!(events.iter().filter(|event| event["op"] == "create").count(), 1, "one worker: {events:?}");
}
