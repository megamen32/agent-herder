use super::*;

#[tokio::test]
async fn resource_wait_persists_and_only_reads_on_notification() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Fake {
        reads: AtomicUsize,
        receiver: Mutex<Option<tokio::sync::mpsc::UnboundedReceiver<()>>>,
    }
    impl WorkflowResourceTransport for Fake {
        fn subscribe<'a>(
            &'a self,
            _: &'a str,
            uri: &'a str,
        ) -> ResourceFuture<'a, ResourceSubscription<'a>> {
            Box::pin(async move {
                Ok(ResourceSubscription {
                    accepted_uris: vec![uri.into()],
                    id: "fixture".into(),
                    notifications: self.receiver.lock().unwrap().take().unwrap(),
                    read: Box::new(|| {
                        Box::pin(async {
                            let n = self.reads.fetch_add(1, Ordering::SeqCst);
                            Ok((n > 0).then(|| json!("ready")))
                        })
                    }),
                })
            })
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("owner.db");
    let (sender, receiver) = tokio::sync::mpsc::unbounded_channel();
    let fake = Arc::new(Fake {
        reads: AtomicUsize::new(0),
        receiver: Mutex::new(Some(receiver)),
    });
    let app = WorkflowApplication::open(&database)
        .unwrap()
        .with_resource_transport(fake.clone());
    let job = app.jobs.start("workflow", "resource-test", None).unwrap();
    app.advance(job.id.clone(), "async function main() { return await wait({kind:'mcpResource',target:'fixture',uri:'fixture://inbox'}); }".into(), Journal::new()).await;
    assert_eq!(
        app.jobs.get(&job.id).unwrap().unwrap().state,
        JobState::Waiting
    );
    app.tick();
    for _ in 0..100 {
        if fake.reads.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(fake.reads.load(Ordering::SeqCst), 1);
    for _ in 0..3 {
        app.tick();
    }
    tokio::time::sleep(Duration::from_millis(30)).await;
    assert_eq!(fake.reads.load(Ordering::SeqCst), 1);
    let reopened = WorkflowApplication::open(&database).unwrap();
    assert_eq!(
        reopened.jobs.get(&job.id).unwrap().unwrap().state,
        JobState::Waiting
    );
    sender.send(()).unwrap();
    for _ in 0..100 {
        if app.jobs.get(&job.id).unwrap().unwrap().state == JobState::Completed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let saved = app.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(saved.state, JobState::Completed);
    assert_eq!(saved.result, Some(json!("ready")));
    assert_eq!(
        saved.metadata.unwrap()["journal"]["0:wait"]["value"],
        "ready"
    );
    let recovered = WorkflowApplication::open(&database).unwrap();
    let saved = recovered.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(saved.state, JobState::Completed);
    assert_eq!(saved.result, Some(json!("ready")));
}

#[tokio::test]
async fn resource_disconnect_reconciles_and_cancel_closes_stream() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    struct Fake {
        reads: AtomicUsize,
        streams: Mutex<std::collections::VecDeque<tokio::sync::mpsc::UnboundedReceiver<()>>>,
    }
    impl WorkflowResourceTransport for Fake {
        fn subscribe<'a>(
            &'a self,
            _: &'a str,
            uri: &'a str,
        ) -> ResourceFuture<'a, ResourceSubscription<'a>> {
            Box::pin(async move {
                Ok(ResourceSubscription {
                    id: "private-id".into(),
                    accepted_uris: vec![uri.into()],
                    notifications: self.streams.lock().unwrap().pop_front().ok_or("offline")?,
                    read: Box::new(|| {
                        Box::pin(async {
                            self.reads.fetch_add(1, Ordering::SeqCst);
                            Ok(None)
                        })
                    }),
                })
            })
        }
    }
    let dir = tempfile::tempdir().unwrap();
    let (first_tx, first_rx) = tokio::sync::mpsc::unbounded_channel();
    let (second_tx, second_rx) = tokio::sync::mpsc::unbounded_channel();
    let fake = Arc::new(Fake {
        reads: AtomicUsize::new(0),
        streams: Mutex::new([first_rx, second_rx].into()),
    });
    let app = WorkflowApplication::open(&dir.path().join("owner.db"))
        .unwrap()
        .with_resource_transport(fake.clone());
    let job = app.jobs.start("workflow", "reconnect", None).unwrap();
    app.advance(job.id.clone(), "async function main() { return await wait({kind:'mcpResource',target:'fixture',uri:'fixture://inbox'}); }".into(), Journal::new()).await;
    app.tick();
    for _ in 0..100 {
        if fake.reads.load(Ordering::SeqCst) == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(fake.reads.load(Ordering::SeqCst), 1);
    assert_eq!(
        app.jobs.get(&job.id).unwrap().unwrap().metadata.unwrap()["armed_waits"][0]["status"],
        "active"
    );
    drop(first_tx);
    for _ in 0..100 {
        if app.jobs.get(&job.id).unwrap().unwrap().metadata.unwrap()["armed_waits"][0]["status"]
            == "reconnecting"
        {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    app.tick();
    for _ in 0..100 {
        if fake.reads.load(Ordering::SeqCst) == 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(fake.reads.load(Ordering::SeqCst), 2);
    let status =
        app.jobs.get(&job.id).unwrap().unwrap().metadata.unwrap()["armed_waits"].to_string();
    assert!(!status.contains("private-id") && !status.contains("fixture"));
    app.jobs.cancel(&job.id).unwrap();
    app.tick();
    for _ in 0..100 {
        if second_tx.is_closed() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(second_tx.is_closed());
}

#[tokio::test]
async fn disabled_resource_wait_returns_an_error_without_a_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&dir.path().join("owner.db")).unwrap();
    let job = app
        .jobs
        .start("workflow", "disabled-resource", None)
        .unwrap();
    app.advance(job.id.clone(), "async function main() { return await wait({kind:'mcpResource',target:'fixture',uri:'fixture://inbox'}); }".into(), Journal::new()).await;
    app.tick();
    for _ in 0..100 {
        let saved = app.jobs.get(&job.id).unwrap().unwrap();
        if saved.state == JobState::Failed {
            assert_eq!(
                saved.metadata.unwrap()["journal"]["0:wait"]["error"],
                "resource waits are disabled"
            );
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("disabled resource wait remained suspended");
}

#[tokio::test]
async fn answered_resource_position_stops_while_job_remains_waiting() {
    let dir = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&dir.path().join("owner.db")).unwrap();
    let job = app
        .jobs
        .start("workflow", "resource-position", None)
        .unwrap();
    app.advance(job.id.clone(), "async function main() { return await wait({kind:'mcpResource',target:'fixture',uri:'fixture://inbox'}); }".into(), Journal::new()).await;
    app.jobs
        .update(&job.id, |job| {
            assert_eq!(job.state, JobState::Waiting);
            job.result.as_mut().unwrap()["journal"]["0:wait"] =
                json!({"ok":false,"error":"resource wait deadline exceeded"});
        })
        .unwrap();
    tokio::time::timeout(
        Duration::from_millis(100),
        app.wait_resource_stopped(&job.id, "0:wait"),
    )
    .await
    .unwrap();
    app.jobs
        .update(&job.id, |job| {
            job.result.as_mut().unwrap()["pending"][0]["key"] = json!("1:wait");
        })
        .unwrap();
    assert!(
        tokio::time::timeout(
            Duration::from_millis(25),
            app.wait_resource_stopped(&job.id, "1:wait")
        )
        .await
        .is_err()
    );
}

#[tokio::test]
async fn resource_deadline_and_status_survive_registry_restart() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("owner.db");
    let app = WorkflowApplication::open(&db).unwrap();
    let job = app.jobs.start("workflow", "deadline", None).unwrap();
    let deadline = unix_ms() + 100;
    let source = format!(
        "async function main() {{ try {{ await wait({{kind:'mcpResource',target:'fixture',uri:'fixture://inbox',deadlineMs:{deadline}}}); }} catch (e) {{ return 'expired'; }} }}"
    );
    app.advance(job.id.clone(), source, Journal::new()).await;
    let saved = app.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(
        saved.metadata.as_ref().unwrap()["armed_waits"][0]["deadline_ms"],
        deadline
    );
    assert!(
        !saved.metadata.as_ref().unwrap()["armed_waits"]
            .to_string()
            .contains("fixture")
    );
    drop(app);
    tokio::time::sleep(Duration::from_millis(150)).await;
    let reopened = WorkflowApplication::open(&db).unwrap();
    reopened.tick();
    for _ in 0..100 {
        if reopened.jobs.get(&job.id).unwrap().unwrap().state == JobState::Completed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let saved = reopened.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(saved.state, JobState::Completed);
    assert_eq!(saved.result, Some(json!("expired")));
    assert_eq!(
        saved.metadata.unwrap()["journal"]["0:wait"]["error"],
        "resource wait deadline exceeded"
    );
}

#[tokio::test]
async fn resource_journal_answer_survives_restart_before_continuation() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("owner.db");
    let app = WorkflowApplication::open(&database).unwrap();
    let job = app.jobs.start("workflow", "resource-replay", None).unwrap();
    app.advance(job.id.clone(), "async function main() { return await wait({kind:'mcpResource',target:'fixture',uri:'fixture://inbox'}); }".into(), Journal::new()).await;
    app.jobs
        .update(&job.id, |job| {
            job.result.as_mut().unwrap()["journal"]["0:wait"] =
                json!({"ok":true,"value":"saved"});
        })
        .unwrap();
    drop(app);
    let reopened = WorkflowApplication::open(&database).unwrap();
    reopened.tick();
    for _ in 0..100 {
        if reopened.jobs.get(&job.id).unwrap().unwrap().state == JobState::Completed {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let saved = reopened.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(saved.state, JobState::Completed);
    assert_eq!(saved.result, Some(json!("saved")));
}

#[tokio::test]
async fn workflow_run_persists_waiting_sleep_state() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .jobs
        .start("workflow", "sleep-test", None)
        .unwrap();
    application
        .advance(
            job.id.clone(),
            "async function main() { await sleep(60000); return 'done'; }".into(),
            Journal::new(),
        )
        .await;
    let saved = application.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(saved.state, JobState::Waiting);
    assert_eq!(
        saved.result.as_ref().unwrap()["pending"][0]["kind"],
        "sleep"
    );
    assert!(saved.result.as_ref().unwrap()["due_at"].as_u64().is_some());
    assert_eq!(
        saved.metadata.as_ref().unwrap()["pending"][0]["kind"],
        "sleep"
    );
}

#[tokio::test]
async fn workflow_tick_does_not_replay_an_agent_before_its_result_exists() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .jobs
        .start("workflow", "agent-wait-test", None)
        .unwrap();
    application
        .advance(
            job.id.clone(),
            "async function main() { return await agent('codex', 'model').ask('hello'); }"
                .into(),
            Journal::new(),
        )
        .await;
    let before = application.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(before.state, JobState::Waiting);
    assert_eq!(
        before.result.as_ref().unwrap()["pending"][0]["kind"],
        "agent.ask"
    );
    application.tick();
    let after = application.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(after.updated_at_ms, before.updated_at_ms);
    assert_eq!(after.result, before.result);
}

#[tokio::test]
async fn waiting_sleep_resumes_after_reopening_the_workflow_registry() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("owner.db");
    let first = WorkflowApplication::open(&database).unwrap();
    let job = first
        .jobs
        .start("workflow", "restart-sleep-test", None)
        .unwrap();
    first
        .advance(
            job.id.clone(),
            "async function main() { await sleep(0); return 'done'; }".into(),
            Journal::new(),
        )
        .await;
    assert_eq!(
        first.jobs.get(&job.id).unwrap().unwrap().state,
        JobState::Waiting
    );
    drop(first);

    let second = WorkflowApplication::open(&database).unwrap();
    second.tick();
    for _ in 0..20 {
        if second.jobs.get(&job.id).unwrap().unwrap().state == JobState::Completed {
            assert_eq!(
                second.jobs.get(&job.id).unwrap().unwrap().result,
                Some(json!("done"))
            );
            return;
        }
        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
    }
    panic!(
        "reopened workflow did not resume its due sleep: {:?}",
        second.jobs.get(&job.id).unwrap()
    );
}

#[test]
fn dispatch_attempts_are_persisted_before_send_and_stop_after_five() {
    let directory = tempfile::tempdir().unwrap();
    let application = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let job = application
        .jobs
        .start("workflow", "dispatch-attempt-test", None)
        .unwrap();
    let call = PendingCall {
        key: "0:agent.ask".into(),
        kind: "agent.ask".into(),
        args: json!({}),
        issued_rev: 0,
    };
    let slot = json!(["instance", "model"]);
    assert!(!application.record_dispatch_attempt(&job.id, &call, slot.clone()));
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.result = Some(json!({"dispatch": {"0:agent.ask": {}}}));
        })
        .unwrap();
    for _ in 0..5 {
        assert!(application.record_dispatch_attempt(&job.id, &call, slot.clone()));
    }
    assert!(!application.record_dispatch_attempt(&job.id, &call, slot));
    assert_eq!(first_dispatch(&application, &job.id)["attempts"], 5);
}

#[tokio::test]
async fn workflow_model_slots_queue_and_recover_with_aimd() {
    struct ControlledTurns(std::sync::atomic::AtomicBool);
    impl WorkflowCompletionReader for ControlledTurns {
        fn completion(
            &self,
            native: &str,
            _: Option<&str>,
        ) -> Result<Option<WorkflowCompletion>, String> {
            if native == "native-0" {
                return Err("429".into());
            }
            Ok(
                (native == "native-1" && self.0.load(Ordering::SeqCst)).then(|| {
                    WorkflowCompletion {
                        message_id: "final".into(),
                        text: "done".into(),
                    }
                }),
            )
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(RetryingChild::default());
    let turns = Arc::new(ControlledTurns(false.into()));
    let application = retry_host(directory.path(), &child, turns.clone());
    let key = ("test-instance".to_owned(), "sol".to_owned());
    application
        .slots
        .lock()
        .unwrap()
        .limits
        .insert(key.clone(), 2);
    let start = |name: &str, model| {
        application.start_run(
            name.into(),
            format!("async function main() {{ return await ask('work', {{ model: '{model}', retries: 0 }}); }}"),
            Value::Null,
        ).unwrap()
    };
    let throttled = start("throttled", "sol");
    assert_eq!(
        terminal_with_ticks(&application, &throttled.id).await.state,
        JobState::Failed
    );
    assert_eq!(application.slots.lock().unwrap().limits[&key], 1);

    let first = start("first", "sol");
    wait_for_dispatch(&application, &first.id, "dispatched").await;
    let second = start("second", "sol");
    let other = start("other", "terra");
    wait_for_dispatch(&application, &second.id, "queued_for_slot").await;
    wait_for_dispatch(&application, &other.id, "dispatched").await;
    let queued_at = application
        .jobs
        .get(&second.id)
        .unwrap()
        .unwrap()
        .updated_at_ms;
    tokio::time::sleep(Duration::from_millis(10)).await;
    application.tick();
    assert_eq!(
        application
            .jobs
            .get(&second.id)
            .unwrap()
            .unwrap()
            .updated_at_ms,
        queued_at
    );
    assert_eq!(
        first_dispatch(&application, &second.id)["queued_for_slot"],
        true
    );
    assert_ne!(first_dispatch(&application, &second.id)["dispatched"], true);

    turns.0.store(true, Ordering::SeqCst);
    assert_eq!(
        terminal_with_ticks(&application, &first.id).await.state,
        JobState::Completed
    );
    assert_eq!(
        application.slots.lock().unwrap().limits[&key],
        2.min(ModelSlots::maximum())
    );
    wait_for_dispatch(&application, &second.id, "dispatched").await;
}
