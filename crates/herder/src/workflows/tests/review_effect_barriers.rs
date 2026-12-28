use super::*;

#[test]
fn review_native_resume_preserves_caught_errors_that_selected_an_execution_key() {
    let journal = Journal::from([
        ("0:mcp".into(), JournalValue::Err { ok: false, error: "fallback selected".into(), rev: 1, issued_rev: 0 }),
        ("step:publish@fallback:0:exec".into(), JournalValue::Exec {
            rev: 2, issued_rev: 1,
            native_exec: serde_json::from_value(json!({"optionsHash":"a".repeat(64),"resolutionOrder":0})).unwrap(),
        }),
        ("2:mcp".into(), JournalValue::Err { ok: false, error: "later failure".into(), rev: 3, issued_rev: 2 }),
    ]);
    let replay = native_resume_journal(&journal, true, false, &[]).unwrap();
    assert_eq!(replay.get("0:mcp"), journal.get("0:mcp"),
        "retrying a caught dependency can select a fresh native key and repeat an external effect");
    assert_eq!(replay, journal, "native replay conservatively freezes recorded causal decisions");
}

#[tokio::test]
async fn review_cancel_registry_read_error_is_not_a_not_found_or_an_unchecked_retry() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("review.db");
    let app = WorkflowApplication::open(&database).unwrap();
    std::fs::write(WorkflowApplication::workflow_jobs_path(&database), b"corrupt").unwrap();
    let response = app.call(&principal(), catalog::Request::Workflow(catalog::Workflow::Cancel {
        instance_ref: None, run_id: "missing".into(),
    })).await.unwrap();
    assert_eq!(response.structured_content.unwrap()["code"], "workflow_store_unavailable");
}

struct ReviewPostCallCheckpoint {
    jobs: Arc<JobRegistry>,
    calls: Arc<AtomicUsize>,
}

impl WorkflowCallback for ReviewPostCallCheckpoint {
    fn send(&self, _: &str, _: &str, _: &str) -> Result<Value, String> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.jobs.fail_next_directory_sync();
        Ok(json!({"ok":true}))
    }
}

#[test]
fn unconfirmed_effect_is_a_barrier_for_both_journal_formats() {
    for sequenced in [false, true] {
        for error in [UNCONFIRMED_EXTERNAL_EFFECT, "ordinary retryable error"] {
            let mut journal = Journal::from([("0:mcp".into(), JournalValue::Err {
                ok: false, error: error.into(), rev: 1, issued_rev: 0,
            })]);
            if sequenced {
                sequence_journal(&mut journal);
            }
            let unconfirmed = error == UNCONFIRMED_EXTERNAL_EFFECT;
            assert_eq!(journal_has_unconfirmed_effect(&journal), unconfirmed);
            for native in [false, true] {
                assert_eq!(
                    native_resume_journal(&journal, native, false, &[]).err(),
                    unconfirmed.then_some("workflow_resume_requires_reconciliation"),
                );
            }
        }
    }
}

#[tokio::test]
async fn review_external_effect_is_not_repeated_when_result_checkpoint_fails() {
    for stable_exec_order in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let base = WorkflowApplication::open(&temp.path().join("review.db")).unwrap();
        let calls = Arc::new(AtomicUsize::new(0));
        let callback = Arc::new(ReviewPostCallCheckpoint {
            jobs: base.jobs.clone(),
            calls: calls.clone(),
        });
        let deliver = Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None));
        let app = Arc::new(base.with_host(WorkflowHost {
            identity: principal(),
            create: deliver.clone(),
            create_resolver: None,
            deliver,
            mcp: RelayLink::off(RelayOffReason::NoPin),
            callback: Some(callback),
            reader: Arc::new(NoCompletion),
            instance_ref: "test-instance".into(),
            cwd: temp.path().to_string_lossy().into_owned(),
            reads: OnceLock::new(),
        }));
        let source = "async function main() { await callback('session','once'); return 'done'; }";
        let (job, _) = app.jobs.admit("workflow", "checkpoint-after-external", None,
            Some(json!({"source":source,"args":{},"stable_exec_order":stable_exec_order})),
            |_| false).unwrap();
        app.spawn_advance(job.id.clone(), source.into(), Journal::new());
        let result = terminal_with_ticks(&app, &job.id).await;
        assert_eq!(result.state, JobState::Completed, "{result:?}");
        assert_eq!(calls.load(Ordering::SeqCst), 1,
            "a publication fault after an external effect must not resend it");
        let failed_publication = app.jobs.last_failed_publication(&job.id)
            .expect("directory sync failure must actually have fired");
        assert_eq!(failed_publication.state, JobState::Running,
            "the fault must hit the external reply checkpoint before guest continuation");
        let failed_journal: Journal = serde_json::from_value(
            failed_publication.result.unwrap()["journal"].clone()).unwrap();
        assert_eq!(failed_journal.len(), 1);
        assert!(failed_journal.values().all(JournalValue::is_ok),
            "the fault must hit the successful reply, not the pre-call intent or CPU checkpoint");
        let journal: Journal = serde_json::from_value(result.metadata.unwrap()["journal"].clone()).unwrap();
        assert_eq!(failed_journal, journal, "the identical settlement must be retained");
        assert!(journal.values().all(JournalValue::is_ok));
        assert_eq!(journal.values().any(|v| matches!(v, JournalValue::Sequenced { .. })),
            stable_exec_order);
    }
}

#[tokio::test]
async fn review_abandoned_external_intent_blocks_retry_and_resume() {
    for stable_exec_order in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let database = temp.path().join("review.db");
        let owner = WorkflowApplication::open(&database).unwrap();
        let source = "async function main() { try { await retry(2, () => callback('session','once')); } catch (_) { await callback('session','fallback'); } return 'done'; }";
        let (job, _) = owner.jobs.admit("workflow", "abandoned-external-intent", None,
            Some(json!({"source":source,"args":{},"stable_exec_order":stable_exec_order})),
            |_| false).unwrap();
        let mut journal = Journal::from([("0:callback".into(), JournalValue::Err {
            ok: false, error: UNCONFIRMED_EXTERNAL_EFFECT.into(), rev: 1, issued_rev: 0,
        })]);
        if stable_exec_order { sequence_journal(&mut journal); }
        let StepResult::Suspended(pending) = run_step(source, &Journal::new(), &json!({})) else {
            panic!("expected original external call");
        };
        assert_eq!(pending[0].key, "0:callback");
        assert!(owner.jobs.claim_workflow(&job.id, |job| {
            job.result = Some(json!({"source":source,"journal":journal,"pending":pending,
                "dispatch":{},"stable_exec_order":stable_exec_order}));
            job.metadata.as_mut().unwrap()["journal"] = json!(journal);
            true
        }).unwrap());
        // Simulate owner loss after an effect but before recording its reply.
        drop(owner);
        let base = WorkflowApplication::open(&database).unwrap();
        let calls = Arc::new(AtomicUsize::new(1));
        let callback = Arc::new(ReviewPostCallCheckpoint {
            jobs: base.jobs.clone(), calls: calls.clone(),
        });
        let deliver = Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None));
        let app = Arc::new(base.with_host(WorkflowHost {
            identity: principal(), create: deliver.clone(), create_resolver: None,
            deliver, mcp: RelayLink::off(RelayOffReason::NoPin), callback: Some(callback), reader: Arc::new(NoCompletion),
            instance_ref: "test-instance".into(),
            cwd: temp.path().to_string_lossy().into_owned(), reads: OnceLock::new(),
        }));
        let finished = terminal_with_ticks(&app, &job.id).await;
        assert_eq!(finished.state, JobState::Failed, "{finished:?}");
        assert_eq!(finished.error.as_deref(), Some(UNCONFIRMED_EXTERNAL_EFFECT));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        assert_eq!(app.resume_run(&job.id, catalog::WorkflowResumeSource::Same, &[]).await.err(),
            Some("workflow_resume_requires_reconciliation"));
        let binding = finished.metadata.as_ref().unwrap()["external_reconciliation"][0].clone();
        let mut resolution = catalog::WorkflowExternalResolution {
            key: binding["key"].as_str().unwrap().into(),
            revision: binding["revision"].as_u64().unwrap(),
            call_hash: "wrong-original-call".into(),
            value: Value::Null,
            evidence: "fixture independently verified the original callback".into(),
        };
        assert_eq!(app.resume_run_with_resolution(&job.id, catalog::WorkflowResumeSource::Same,
            &[], Some(&resolution), Some("test")).await.err(), Some("workflow_reconciliation_mismatch"));
        resolution.call_hash = binding["call_hash"].as_str().unwrap().into();
        assert_eq!(app.resume_run_with_resolution(&job.id, catalog::WorkflowResumeSource::Latest,
            &[], Some(&resolution), Some("test")).await.err(), Some("workflow_reconciliation_mismatch"));
        assert_eq!(app.resume_run_with_resolution(&job.id, catalog::WorkflowResumeSource::Same,
            &[], Some(&resolution), None).await.err(), Some("workflow_reconciliation_mismatch"));
        app.resume_run_with_resolution(&job.id, catalog::WorkflowResumeSource::Same,
            &[], Some(&resolution), Some("test")).await.unwrap();
        let resumed = terminal_with_ticks(&app, &job.id).await;
        assert_eq!(resumed.state, JobState::Completed, "{resumed:?}");
        assert_eq!(resumed.result, Some(json!("done")));
        assert_eq!(calls.load(Ordering::SeqCst), 1, "verified callback must never be resent");
        assert_eq!(resumed.metadata.as_ref().unwrap()["external_reconciled"], true);
        assert!(resumed.metadata.as_ref().unwrap()["events"].as_array().unwrap().iter().any(|event| {
            event["kind"] == "external_reconciliation" && event["call_hash"] == resolution.call_hash
        }));
    }
}

#[tokio::test]
async fn review_admission_replay_waits_for_poll_checkpoint_then_progresses() {
    let directory = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let source = "async function main() { return 'resumed'; }";
    let job = app.jobs.start("workflow", "poll-before-admission", None).unwrap();
    app.jobs.update(&job.id, |job| {
        job.state = JobState::Waiting;
        job.metadata = Some(json!({"source":source,"args":null}));
        job.result = Some(json!({
            "source":source,"journal":{},
            "pending":[{"key":"0:agent.ask","kind":"agent.ask","args":{}},
                {"key":"1:exec","kind":"exec","args":{"optionsHash":"synthetic"}}],
            "dispatch":{"0:agent.ask":{"dispatched":true},
                "1:exec":{"kind":"exec","state":"queued"}}
        }));
    }).unwrap();
    let poll = format!("poll:{}:0:agent.ask",job.id);
    let receipt = format!("receipt:{}:0:agent.ask",job.id);
    let other = "poll:another-workflow:0:agent.ask".to_owned();
    {
        let mut inflight=app.inflight.lock().unwrap();
        inflight.insert(poll.clone(),job.id.clone());
        inflight.insert(receipt.clone(),job.id.clone());
        inflight.insert(other.clone(),"another-workflow".into());
    }
    app.retry_exec_admission(&job.id);
    assert_eq!(app.jobs.get(&job.id).unwrap().unwrap().state,JobState::Waiting);
    app.finish_host_operation(&poll);
    assert_eq!(app.jobs.get(&job.id).unwrap().unwrap().state,JobState::Waiting);
    // Model-side settlement finishes before native admission can replay.
    app.jobs.update(&job.id, |job| {
        job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["turn_id"]=json!("corrected-turn");
    }).unwrap();
    app.finish_host_operation(&receipt);
    let done=terminal(&app,&job.id).await;
    assert_eq!(done.state,JobState::Completed);
    assert_eq!(done.result,Some(json!("resumed")));
    assert_eq!(done.metadata.unwrap()["dispatch"]["0:agent.ask"]["turn_id"],"corrected-turn");
    assert!(app.inflight.lock().unwrap().contains_key(&other));
}

#[test]
fn cancelling_workflow_holds_model_slots_until_terminal() {
    for (state, expected) in [
        (JobState::Queued, true), (JobState::Running, true),
        (JobState::Waiting, true), (JobState::Interrupted, true),
        (JobState::Cancelling, true), (JobState::Completed, false),
        (JobState::Failed, false), (JobState::Cancelled, false),
    ] {
        assert_eq!(holds_model_slots(&state), expected, "{state:?}");
    }
}

#[tokio::test]
async fn review_unconfirmed_effect_drains_active_ask_before_failure() {
    struct ControlledStop {
        confirmed: AtomicBool,
        requests: Mutex<Vec<String>>,
        unexpected: AtomicUsize,
    }
    impl ApplicationPort for ControlledStop {
        fn call<'a>(
            &'a self, _: &'a ConnectionIdentity, request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                let catalog::Request::Stop(catalog::Stop::Stop { request_key, session_ref, expected_delivery_key }) = request
                else {
                    self.unexpected.fetch_add(1, Ordering::SeqCst);
                    return None;
                };
                assert_eq!(session_ref, "session:active-child");
                assert_eq!(expected_delivery_key.as_deref(), Some("exact-workflow-delivery"));
                self.requests.lock().unwrap().push(request_key);
                Some(CallToolResult::structured(if self.confirmed.load(Ordering::SeqCst) {
                    json!({"hold":"active","native_interrupt":"acknowledged"})
                } else {
                    json!({"outcome":"accepted"})
                }))
            })
        }
    }

    for stable_exec_order in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let owner = WorkflowApplication::open(&database).unwrap();
        let source = "async function main() { return await Promise.all([retry(2, () => callback('session','once')), ask('work',{model:'sol'})]); }";
        let (job, _) = owner.jobs.admit("workflow", "unconfirmed-parallel-ask", None,
            Some(json!({"source":source,"args":{},"stable_exec_order":stable_exec_order})),
            |_| false).unwrap();
        let mut journal = Journal::from([
            ("0:callback".into(), JournalValue::Err {
                ok:false,error:UNCONFIRMED_EXTERNAL_EFFECT.into(),rev:1,issued_rev:0,
            }),
            ("2:agent.ask".into(), JournalValue::Ok {
                ok:true,value:json!("already finished"),rev:2,issued_rev:0,
            }),
        ]);
        if stable_exec_order { sequence_journal(&mut journal); }
        assert!(owner.jobs.claim_workflow(&job.id, |job| {
            job.result = Some(json!({
                "source":source,"journal":journal,"stable_exec_order":stable_exec_order,
                "pending":[
                    {"key":"0:callback","kind":"callback","args":{}},
                    {"key":"1:agent.ask","kind":"agent.ask","args":{}},
                    {"key":"2:agent.ask","kind":"agent.ask","args":{}}
                ],
                "dispatch":{
                     "1:agent.ask":{"session_ref":"session:active-child","dispatched":true,
                        "delivery_key":"exact-workflow-delivery","slot":["test-instance","sol"]},
                    "2:agent.ask":{"session_ref":"session:completed-child","dispatched":true}
                }
            }));
            job.metadata.as_mut().unwrap()["journal"] = json!(journal);
            true
        }).unwrap());
        // The durable intent may have been published by a lost owner.
        drop(owner);
        let port = Arc::new(ControlledStop {
            confirmed:false.into(),requests:Mutex::new(Vec::new()),unexpected:0.into(),
        });
        let app = hosted(directory.path(),port.clone());
        app.attach_reads(port.clone());
        app.slots.lock().unwrap().limits.insert(("test-instance".into(),"sol".into()),1);
        app.tick();
        tokio::time::timeout(Duration::from_secs(8), async {
            loop {
                let saved = app.jobs.get(&job.id).unwrap().unwrap();
                assert_ne!(saved.state, JobState::Failed,
                    "failure cannot be published before the active child confirms STOP");
                if saved.state == JobState::Cancelling
                    && saved.metadata.as_ref().and_then(|meta| meta["events"].as_array())
                        .is_some_and(|events| events.iter().any(|event| event["outcome"] == "accepted"))
                {
                    assert!(finalization_drains_ai(&saved));
                    assert!(!saved.result.unwrap()["pending"].as_array().unwrap().is_empty());
                    break;
                }
                app.tick();
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.expect("unconfirmed external effect must initiate child cancellation");
        let next = app.start_run("other-model-work".into(),
            "async function main() { return await ask('next',{model:'sol',retries:0}); }".into(),
            Value::Null).unwrap();
        wait_for_dispatch(&app, &next.id, "queued_for_slot").await;
        assert_eq!(port.unexpected.load(Ordering::SeqCst),0,
            "the old model slot must not be reallocated before confirmed STOP");
        app.jobs.cancel(&next.id).unwrap();
        app.cancel(&next.id);
        assert_eq!(terminal_with_ticks(&app,&next.id).await.state,JobState::Cancelled);
        // Inject a load failure before the STOP checkpoint callback runs.
        // This must not be interpreted as a previously confirmed STOP.
        let claim = format!("cancel:{}", job.id);
        tokio::time::timeout(Duration::from_secs(5), async {
            while app.inflight.lock().unwrap().contains_key(&claim) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        let before = port.requests.lock().unwrap().len();
        app.jobs.fail_next_update_load();
        port.confirmed.store(true,Ordering::SeqCst);
        app.cancel(&job.id);
        tokio::time::timeout(Duration::from_secs(5), async {
            while app.inflight.lock().unwrap().contains_key(&claim) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        }).await.unwrap();
        assert_eq!(app.jobs.get(&job.id).unwrap().unwrap().state, JobState::Cancelling);
        assert_eq!(port.requests.lock().unwrap().len(), before,
            "failed intent load must not send STOP or release the child");
        let failed=terminal_with_ticks(&app,&job.id).await;
        assert_eq!(failed.state,JobState::Failed);
        assert_eq!(failed.error.as_deref(),Some(UNCONFIRMED_EXTERNAL_EFFECT));
        assert_eq!(failed.result.unwrap()["pending"],json!([]));
        {
            let requests = port.requests.lock().unwrap();
            assert!(!requests.is_empty());
            assert!(
                requests
                    .iter()
                    .all(|key| key == &format!("wf-cancel:{}:1:agent.ask", job.id)),
                "only the active child is stopped, always with the same request key"
            );
        }
        assert_eq!(app.resume_run(&job.id,catalog::WorkflowResumeSource::Same,&[]).await.err(),
            Some("workflow_resume_requires_reconciliation"));
    }
}

#[tokio::test]
async fn review_unconfirmed_guest_error_does_not_authorize_child_stop() {
    let temp = tempfile::tempdir().unwrap();
    let deliver = Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None));
    let app = hosted(temp.path(), deliver);
    let source = format!("async function main() {{ throw new Error({}); }}",
        json!(UNCONFIRMED_EXTERNAL_EFFECT));
    let job = app.jobs.start("workflow", "guest-sentinel", None).unwrap();
    app.jobs.update(&job.id, |job| {
        job.state = JobState::Running;
        job.result = Some(json!({"source":source,"journal":{},"pending":[
            {"key":"1:agent.ask","kind":"agent.ask","args":{}}
        ],"dispatch":{"1:agent.ask":{"session_ref":"session:child"}}}));
    }).unwrap();
    assert!(app.record(&job.id, JobState::Failed, Some(UNCONFIRMED_EXTERNAL_EFFECT.into()),
        None, json!({"source":source,"journal":{},"events":[]})));
    let failed = app.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(failed.state, JobState::Failed);
    assert!(!finalization_drains_ai(&failed));
    assert!(failed.metadata.unwrap()["native_finalization"].is_null());
}

#[tokio::test]
async fn review_admitted_queued_workflow_recovers_before_first_claim() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("review.db");
    let jobs = WorkflowApplication::open_jobs(&database).unwrap();
    let (job, _) = jobs.admit("workflow", "review-queued", None,
        Some(json!({"source":"async function main() { return 'recovered'; }", "args":{}, "native_exec_protocol":1})), |_| false).unwrap();
    drop(jobs);
    let app = WorkflowApplication::open(&database).unwrap();
    let finished = terminal_with_ticks(&app, &job.id).await;
    assert_eq!(finished.state, JobState::Completed, "{finished:?}");
    assert_eq!(finished.result, Some(json!("recovered")));
}

#[tokio::test]
async fn review_unconfirmed_initial_claim_recovers_without_restarting_owner() {
    for stable_exec_order in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let database = temp.path().join("review.db");
        let app = WorkflowApplication::open(&database).unwrap();
        let source = "async function main() { await report({effect:'once'}); return 'recovered'; }";
        let (job, _) = app.jobs.admit("workflow", "unconfirmed-first-claim", None,
            Some(json!({"source":source,"args":{},"stable_exec_order":stable_exec_order})), |_| false).unwrap();
        app.jobs.fail_next_directory_sync();
        app.spawn_advance(job.id.clone(), source.into(), Journal::new());
        tokio::task::yield_now().await;
        let unconfirmed = app.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(unconfirmed.state, JobState::Running);
        assert!(unconfirmed.metadata.as_ref().unwrap()["events"].is_null(),
            "the guest must not run after an unconfirmed claim");
        let finished = terminal_with_ticks(&app, &job.id).await;
        assert_eq!(finished.state, JobState::Completed, "{finished:?}");
        assert_eq!(finished.result, Some(json!("recovered")));
        let events = finished.metadata.unwrap()["events"].as_array().unwrap().clone();
        assert_eq!(events.iter().filter(|event| event["kind"] == "report").count(), 1);
        for _ in 0..3 { app.tick(); }
        assert_eq!(app.jobs.get(&job.id).unwrap().unwrap().state, JobState::Completed);
    }
}

#[tokio::test]
async fn review_unconfirmed_poll_claim_keeps_settlement_and_cursor_without_repeating_effect() {
    for stable_exec_order in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let app = WorkflowApplication::open(&temp.path().join("review.db")).unwrap();
        let source = "async function main() { await report({effect:'once'}); return 'recovered'; }";
        let job = app.jobs.start("workflow", "unconfirmed-poll-claim", None).unwrap();
        let dispatch = json!({"native_session_id":"child","session_ref":"session:child"});
        let pending = PendingCall {key:"0:report".into(),kind:"report".into(),args:json!({"value":{"effect":"once"}}),issued_rev:0};
        app.jobs.update(&job.id, |job| {
            job.state = JobState::Waiting;
            job.metadata = Some(json!({"source":source,"args":{},"stable_exec_order":stable_exec_order,
                "events":[{"kind":"report","value":{"effect":"once"}}]}));
            job.result = Some(json!({"source":source,"journal":{},"pending":[pending],"dispatch":{"0:report":dispatch}}));
        }).unwrap();
        let mut answer = Journal::new();
        answer.insert("0:report".into(), JournalValue::Ok {ok:true,value:Value::Null,rev:0,issued_rev:0});
        app.jobs.fail_next_directory_sync();
        app.spawn_advance_from_poll(job.id.clone(), source.into(), answer, "0:report".into(), dispatch, Some("message-1".into()));
        tokio::task::yield_now().await;
        let unconfirmed = app.jobs.get(&job.id).unwrap().unwrap();
        assert_eq!(unconfirmed.state, JobState::Running);
        let snapshot = unconfirmed.result.unwrap();
        let saved: Journal = serde_json::from_value(snapshot["journal"].clone()).unwrap();
        assert!(saved["0:report"].is_ok());
        assert_eq!(saved["0:report"].revision(), 1);
        assert_eq!(matches!(saved["0:report"], JournalValue::Sequenced { .. }), stable_exec_order);
        assert_eq!(snapshot["dispatch"]["0:report"]["last_message_id"], "message-1");
        let finished = terminal_with_ticks(&app, &job.id).await;
        assert_eq!(finished.state, JobState::Completed, "{finished:?}");
        assert_eq!(finished.result, Some(json!("recovered")));
        let metadata = finished.metadata.unwrap();
        assert_eq!(metadata["dispatch"]["0:report"]["last_message_id"], "message-1");
        assert_eq!(metadata["events"].as_array().unwrap().iter().filter(|event| event["kind"] == "report").count(), 1);
    }
}

#[tokio::test]
async fn review_running_workflow_with_live_owner_is_never_reclaimed_by_ticks() {
    let temp = tempfile::tempdir().unwrap();
    let database = temp.path().join("review.db");
    let app = WorkflowApplication::open(&database).unwrap();
    let job = app.jobs.start("workflow", "live-owner", None).unwrap();
    app.jobs.update(&job.id, |job| {
        job.state = JobState::Running;
        job.metadata = Some(json!({"source":"async function main(){return 'duplicate';}"}));
    }).unwrap();
    let peer = WorkflowApplication::open(&database).unwrap();
    for _ in 0..3 { app.tick(); peer.tick(); }
    assert_eq!(app.jobs.get(&job.id).unwrap().unwrap().state, JobState::Running);
    assert!(app.jobs.get(&job.id).unwrap().unwrap().result.is_none());
}

#[tokio::test]
async fn review_pending_timer_keeps_original_deadline_across_native_admission_replays() {
    let temp = tempfile::tempdir().unwrap();
    let app = WorkflowApplication::open(&temp.path().join("review.db")).unwrap();
    let job = app.jobs.start("workflow", "review-timer", None).unwrap();
    let pending = vec![PendingCall {key:"1:sleep".into(),kind:"sleep".into(),args:json!({"value":100}),issued_rev:0}];
    let (first, meta) = app.snapshot(&job.id, "source", &Journal::new(), &[], &json!({}), Some((&pending, Some(100))), None);
    app.jobs.update(&job.id, |job| { job.result=Some(first);job.metadata=Some(meta); }).unwrap();
    let (next, _) = app.snapshot(&job.id, "source", &Journal::new(), &[], &json!({}), Some((&pending, Some(999))), None);
    assert_eq!(next["due_at"], 100, "slot contention cannot restart an existing sleep");
}

#[test]
fn review_timer_deadline_plan_retains_each_pending_timer_independently() {
    let calls = vec![
        PendingCall {key:"a".into(),kind:"sleep".into(),args:json!({"value":10}),issued_rev:0},
        PendingCall {key:"b".into(),kind:"wait".into(),args:json!({"kind":"timer","delayMs":30}),issued_rev:0},
    ];
    let first = timer_deadlines(&calls, None, None, 100);
    assert_eq!(first, BTreeMap::from([("a".into(),110),("b".into(),130)]));
    let prior = json!({"pending":calls,"timer_deadlines":first,"due_at":110});
    assert_eq!(timer_deadlines(&calls, Some(&prior), Some(999), 200), first);
    assert_eq!(timer_deadlines(&calls[1..], Some(&prior), None, 500), BTreeMap::from([("b".into(),130)]));
    assert!(timer_deadlines(&[], Some(&prior), Some(1), 200).is_empty());
}
