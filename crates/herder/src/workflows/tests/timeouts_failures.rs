use super::*;

#[tokio::test]
async fn workflow_quota_fallback_interrupts_before_changing_models() {
    let (done, events) = workflow_retry_case(
        "usage limit reached",
        "[{ model: 'sol' }, { model: 'terra' }]",
    )
    .await;
    assert_eq!(done.result, Some(json!("done")), "{done:?}");
    assert_eq!(events[3], json!({"op":"stop","ref":"child-0"}));
    assert_eq!(events[4]["op"], "create");
    assert_eq!(events[4]["model"], "terra");
    let prompt = events[5]["text"].as_str().unwrap();
    assert!(
        prompt.contains("original prompt")
            && prompt.contains("left a commit")
            && prompt.contains("check git log")
    );
    assert_eq!(events[6]["native"], "native-1");
}

#[tokio::test]
async fn workflow_long_quota_release_passes_the_reset_to_the_guest() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(RetryingChild::default());
    let application = retry_host(
        directory.path(),
        &child,
        Arc::new(RetryObservation {
            events: child.clone(),
            error: r#"usage limit reached {"reset_at_ms":4102444800000}"#,
            terminal: true,
        }),
    );
    let run = application
        .start_run(
            "long-quota".into(),
            "async function main() { try { return await ask('work', { route: [{ model: 'sol' }], releaseLongQuota: true }); } catch (error) { return { resetsAt: (error as any).resetsAt }; } }".into(),
            Value::Null,
        )
        .unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(done.result, Some(json!({"resetsAt": 4102444800000u64})));
}

#[tokio::test]
async fn workflow_route_cwd_change_replaces_the_child() {
    let (done, events) = workflow_retry_case(
        "usage limit reached",
        "[{ model: 'sol', cwd: '/work/a' }, { model: 'sol', cwd: '/work/b' }]",
    )
    .await;
    assert_eq!(done.result, Some(json!("done")));
    assert_eq!(events[0]["cwd"], "/work/a");
    assert_eq!(events[3]["op"], "stop");
    assert_eq!(events[4]["cwd"], "/work/b");
    assert_eq!(events[6]["native"], "native-1");
}

#[tokio::test]
async fn workflow_expired_create_saves_the_session_without_delivering() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(RetryingChild(
        Mutex::default(),
        Duration::from_millis(400),
        false,
    ));
    let application = retry_host(
        directory.path(),
        &child,
        Arc::new(RetryObservation {
            events: child.clone(),
            error: "",
            terminal: false,
        }),
    );
    let run = application
        .start_run(
            "slow-create".into(),
            "async function main() { return await ask('work', { maxMs: 200 }); }".into(),
            Value::Null,
        )
        .unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;
    assert_eq!(done.state, JobState::Failed);
    assert_eq!(
        done.metadata.unwrap()["dispatch"]["0:agent.ask"]["session_ref"],
        "child-0"
    );
    assert!(
        !child
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|event| event["op"] == "deliver")
    );
}

#[tokio::test]
async fn workflow_scope_busy_retries_original_delivery_and_key() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(RetryingChild(Mutex::default(), Duration::ZERO, true));
    let application = retry_host(
        directory.path(),
        &child,
        Arc::new(RetryObservation {
            events: child.clone(),
            error: "",
            terminal: false,
        }),
    );
    let run = application
        .start_run(
            "scope-busy".into(),
            "async function main() { return await ask('original', { retries: 0 }); }".into(),
            Value::Null,
        )
        .unwrap();
    let done = terminal_with_ticks(&application, &run.id).await;
    assert_eq!(done.result, Some(json!("done")), "{done:?}");
    let events = child.0.lock().unwrap();
    assert_eq!(
        events
            .iter()
            .filter(|event| event["op"] == "create")
            .count(),
        1
    );
    assert_eq!(events[1]["text"], "original");
    assert_eq!(events[1], events[2]);
}

/// Stand run 23.12: the fifth attempt was sending the question to ChatGPT when the next tick called the limit reached.
/// The ask failed as not sent, and the question that did arrive was asked again.
#[tokio::test]
async fn the_last_allowed_attempt_is_not_failed_while_it_is_still_sending() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(RetryingChild::default());
    let application = retry_host(directory.path(), &child, Arc::new(RetryObservation { events: child.clone(), error: "", terminal: false }));
    let run = application.jobs.start("workflow", "last-attempt", None).unwrap();
    application
        .advance(run.id.clone(), "async function main() { return await ask('work', { retries: 0 }); }".into(), Journal::new())
        .await;
    application
        .jobs
        .update(&run.id, |job| job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["attempts"] = json!(5))
        .unwrap();
    application.jobs.update(&run.id, |job| job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["create_error"] = json!("code: no room")).unwrap();
    let sending = format!("{}:0:agent.ask", run.id);
    application.inflight.lock().unwrap().insert(sending.clone(), run.id.clone());
    application.tick();
    assert!(first_dispatch(&application, &run.id)["error"].is_null(), "{:?}", first_dispatch(&application, &run.id));
    assert_eq!(application.jobs.get(&run.id).unwrap().unwrap().state, JobState::Waiting);

    application.inflight.lock().unwrap().remove(&sending);
    let done = terminal_with_ticks(&application, &run.id).await;
    assert_eq!(done.state, JobState::Failed);
    assert!(format!("{done:?}").contains("attempt limit reached: code: no room"), "{done:?}");
    assert!(child.0.lock().unwrap().is_empty(), "no sixth attempt");
}

#[tokio::test]
async fn workflow_wall_timeout_waits_for_correction_before_stopping() {
    #[derive(Default)]
    struct Correction {
        child: RetryingChild,
        started: tokio::sync::Notify,
        finish: tokio::sync::Notify,
    }
    impl ApplicationPort for Correction {
        fn call<'a>(
            &'a self,
            identity: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                match &request {
                    catalog::Request::Deliver(catalog::Deliver::Session {
                        request_key,
                        ..
                    }) if request_key.ends_with(":schema:1") => {
                        self.started.notify_one();
                        self.finish.notified().await;
                        return Some(CallToolResult::structured(
                            json!({"outcome":"confirmed","native_receipt_id":"T2"}),
                        ));
                    }
                    catalog::Request::Stop(catalog::Stop::Stop { request_key, expected_delivery_key, .. }) => {
                        assert!(request_key.ends_with(":schema:1"));
                        assert_eq!(expected_delivery_key.as_ref(), Some(request_key));
                    }
                    _ => {}
                }
                self.child.call(identity, request).await
            })
        }
    }
    impl WorkflowCompletionReader for Correction {
        fn completion(
            &self,
            _: &str,
            _: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            unreachable!()
        }

        fn observe(&self, _: &str, turn: Option<&str>, _: Option<&str>) -> AskObservation {
            if turn == Some("T2") {
                return AskObservation::default();
            }
            AskObservation {
                terminal_turn: true,
                activity: Some("T1 completed".into()),
                outcome: Ok(Some(WorkflowCompletion {
                    message_id: "m1".into(),
                    text: "not JSON".into(),
                })),
                ..AskObservation::default()
            }
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(Correction::default());
    let mut application = hosted(directory.path(), child.clone());
    Arc::get_mut(
        Arc::get_mut(&mut application)
            .unwrap()
            .host
            .as_mut()
            .unwrap(),
    )
    .unwrap()
    .reader = child.clone();
    let run = application.start_run("correction-expiry".into(), "async function main() { return await ask('work', { maxMs: 20000, schema: { type: 'object' } }); }".into(), Value::Null).unwrap();
    wait_for_dispatch(&application, &run.id, "dispatched").await;
    application.tick();
    tokio::time::timeout(Duration::from_secs(5), child.started.notified())
        .await
        .unwrap();
    application
        .jobs
        .update(&run.id, |job| {
            let dispatch = &mut job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"];
            dispatch["started_at"] = json!(1);
            dispatch["idle_probe"] = json!(true); // an earlier probe whose receipt never came
            dispatch["idle_delivery_key"] = json!("earlier-probe");
        })
        .unwrap();
    application.tick();
    let dispatch = first_dispatch(&application, &run.id);
    child.finish.notify_one();
    assert!(
        dispatch["slot"].is_array() || dispatch["slot"].is_object(),
        "{dispatch}"
    );
    let done = terminal_with_ticks(&application, &run.id).await;
    assert!(done.error.unwrap().contains("wall clock limit"));
    assert_eq!(child.child.0.lock().unwrap().last().unwrap()["op"], "stop");
}

#[tokio::test]
async fn workflow_wall_timeout_stops_before_releasing_slot() {
    struct StillRunning;
    impl WorkflowCompletionReader for StillRunning {
        fn completion(
            &self,
            _: &str,
            _: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            Ok(None)
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(RetryingChild::default());
    let application = retry_host(directory.path(), &child, Arc::new(StillRunning));
    application
        .slots
        .lock()
        .unwrap()
        .limits
        .insert(("test-instance".into(), "sol".into()), 1);
    let first = application.start_run("expired".into(), "async function main() { return await ask('first', { model: 'sol', maxMs: 20000 }); }".into(), Value::Null).unwrap();
    wait_for_dispatch(&application, &first.id, "dispatched").await;
    let second = application
        .start_run(
            "queued".into(),
            "async function main() { return await ask('second', { model: 'sol' }); }".into(),
            Value::Null,
        )
        .unwrap();
    wait_for_dispatch(&application, &second.id, "queued_for_slot").await;
    application
        .jobs
        .update(&first.id, |job| {
            job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["started_at"] = json!(1);
        })
        .unwrap();
    // Also exercise the observation path where the clock expires after
    // its first deadline check, just before it handles the idle timer.
    let result = application
        .jobs
        .get(&first.id)
        .unwrap()
        .unwrap()
        .result
        .unwrap();
    let pending: Vec<PendingCall> = serde_json::from_value(result["pending"].clone()).unwrap();
    application.poll_ask_timeout(
        &first.id,
        result["source"].as_str().unwrap(),
        &Journal::new(),
        &pending[0],
        &result["dispatch"]["0:agent.ask"],
        application.host.as_ref().unwrap(),
    );
    assert!(first_dispatch(&application, &first.id)["slot"].is_array());
    let done = terminal_with_ticks(&application, &first.id).await;
    assert_eq!(done.state, JobState::Failed);
    assert!(done.error.unwrap().contains("wall clock limit"));
    wait_for_dispatch(&application, &second.id, "dispatched").await;
    let events = child.0.lock().unwrap();
    assert_eq!(events[2], json!({"op":"stop","ref":"child-0"}));
    assert_eq!(events[3]["op"], "create");
}

#[tokio::test]
async fn workflow_local_read_does_not_block_ticks_or_duplicate_poll() {
    struct BlockingRead {
        entered: Mutex<Option<tokio::sync::oneshot::Sender<()>>>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
        calls: AtomicUsize,
    }
    impl WorkflowCompletionReader for BlockingRead {
        fn completion(
            &self,
            _: &str,
            _: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            self.entered
                .lock()
                .unwrap()
                .take()
                .unwrap()
                .send(())
                .unwrap();
            self.release
                .lock()
                .unwrap()
                .recv_timeout(Duration::from_secs(3))
                .unwrap();
            Ok(Some(WorkflowCompletion {
                message_id: "done".into(),
                text: "original answer".into(),
            }))
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(RetryingChild::default());
    let (entered_tx, entered) = tokio::sync::oneshot::channel();
    let (release, release_rx) = std::sync::mpsc::channel();
    let reader = Arc::new(BlockingRead {
        entered: Mutex::new(Some(entered_tx)),
        release: Mutex::new(release_rx),
        calls: AtomicUsize::new(0),
    });
    let application = retry_host(directory.path(), &child, reader.clone());
    let run = application
        .start_run(
            "blocking-read".into(),
            "async function main() { return await ask('work'); }".into(),
            Value::Null,
        )
        .unwrap();
    wait_for_dispatch(&application, &run.id, "dispatched").await;
    application.tick();
    tokio::time::timeout(Duration::from_secs(2), entered)
        .await
        .unwrap()
        .unwrap();
    application.tick();
    tokio::task::yield_now().await;
    release.send(()).unwrap();
    assert_eq!(
        terminal_with_ticks(&application, &run.id).await.result,
        Some(json!("original answer"))
    );
    assert_eq!(reader.calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn workflow_permanent_failure_skips_retries_and_fallback() {
    let (done, events) =
        workflow_retry_case("model not found", "[{ model: 'sol' }, { model: 'terra' }]").await;
    assert_eq!(done.state, JobState::Failed);
    assert_eq!(events.len(), 3);
}

#[test]
fn workflow_retry_classes_choose_backoff_reset_or_failure() {
    for error in [
        "429",
        "500",
        "502",
        "503",
        "504",
        "overloaded",
        "model at capacity",
        "connection reset",
        "transport timeout",
        "Codex turn reported an error",
    ] {
        assert!(classify(error) == AskError::Transient, "{error}");
    }
    for error in [
        "invalid_request",
        "empty prompt",
        "auth refused",
        "model not found",
        "invalid request schema",
    ] {
        assert!(classify(error) == AskError::Permanent, "{error}");
    }
    let quota =
        r#"failure: {"message":"usage limit reached with HTTP 429","reset_at_ms":91234}"#;
    assert!(classify(quota) == AskError::Quota);
    let mut call = PendingCall {
        key: "0:agent.ask".into(),
        kind: "agent.ask".into(),
        args: json!({"attempt":1}),
        issued_rev: 0,
    };
    let retry = |call: &PendingCall, error| retry_at(call, classify(error), error, 100, "job");
    assert!((100..=10100).contains(&retry(&call, "429").unwrap()));
    assert_eq!(retry(&call, quota), Some(91234));
    assert_eq!(retry(&call, "quota exhausted"), Some(300100));
    assert_eq!(retry(&call, "empty prompt"), None);
    call.args = json!({"attempt":1000});
    assert!((100..=300100).contains(&retry(&call, "503").unwrap()));
    call.args = json!({"attempt":2,"retries":1,"has_fallback":true});
    assert_eq!(retry(&call, "429"), None);
    assert_eq!(retry(&call, quota), None);
}

#[test]
fn workflow_ask_waits_for_native_turn_final_answer() {
    let mut thread = json!({"turns":[{"id":"turn-1","status":"inProgress","items":[
        {"type":"userMessage","id":"prompt"},
        {"type":"agentMessage","id":"comment","phase":"commentary","text":"Working"},
        {"type":"commandExecution","id":"tool"}
    ]}]});
    let read = |thread: &Value| codex_ask_observation(thread, Some("turn-1"), None);
    let first = read(&thread);
    assert_eq!(first.outcome, Ok(None));
    thread["turns"][0]["items"][2]["status"] = json!("completed");
    let second = read(&thread);
    assert_ne!(second.activity, first.activity);
    thread["turns"][0]["status"] = json!("completed");
    assert_eq!(read(&thread).outcome, Ok(None));
    thread["turns"][0]["items"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"agentMessage","id":"final","phase":"final_answer","text":"Done"}));
    assert_eq!(read(&thread).outcome.unwrap().unwrap().text, "Done");
    thread["turns"][0]["items"][3]["text"] = json!("Approve?");
    assert_eq!(read(&thread).outcome, Ok(None));
    thread["turns"][0]["items"][3]["text"] = json!("Need your decision");
    thread["turns"][0]["items"][3]["questions"] = json!([{"title":"Approve?"}]);
    assert_eq!(read(&thread).outcome, Ok(None));
}
