use super::*;

#[tokio::test]
async fn cancellation_finishes_when_the_exact_turn_already_completed() {
    let job = cancellation_after_stop_response(
        json!({"hold":"active","native_interrupt":"not_sent"}),
    )
    .await;
    assert_eq!(job.state, JobState::Cancelled);
}

#[tokio::test]
async fn cancellation_finishes_when_hold_preceded_every_handoff() {
    let job = cancellation_after_stop_response(
        json!({"hold":"active","native_interrupt":"not_attempted_no_known_handoff"}),
    )
    .await;
    assert_eq!(job.state, JobState::Cancelled);
}

#[tokio::test]
async fn cancellation_waits_when_active_turn_stop_is_unconfirmed() {
    let job = cancellation_after_stop_response(
        json!({"hold":"active","native_interrupt":"required_or_reconcile"}),
    )
    .await;
    assert_eq!(job.state, JobState::Cancelling);
}

/// Live 26.12: a chat that was gone never confirmed its stop, and the stop was
/// asked for every second for a day, with two writes of the job store each time.
#[tokio::test]
async fn an_unconfirmed_stop_is_not_asked_for_on_every_tick() {
    struct NeverStops(AtomicUsize);
    impl ApplicationPort for NeverStops {
        fn call<'a>(&'a self, _: &'a ConnectionIdentity, _: catalog::Request) -> ApplicationFuture<'a> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Box::pin(async { Some(CallToolResult::structured(json!({"outcome":"accepted"}))) })
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let port = Arc::new(NeverStops(AtomicUsize::new(0)));
    let application = hosted(directory.path(), port.clone());
    application.attach_reads(port.clone());
    let job = application.jobs.start("workflow", "never-stops", None).unwrap();
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Cancelling;
        job.result = Some(json!({"pending":[{"key":"0:agent.ask"}], "dispatch":{"0:agent.ask":{"session_ref":"session:child"}}, "journal":{}}));
    }).unwrap();
    for _ in 0..30 {
        application.tick();
        while application.inflight.lock().unwrap().contains_key(&format!("cancel:{}", job.id)) {
            tokio::task::yield_now().await;
        }
    }
    let asked = port.0.load(Ordering::SeqCst);
    assert!((5..10).contains(&asked), "asked {asked} times in 30 ticks");
    // Another child whose session is known only now does not wait for that pause.
    application.jobs.update(&job.id, |job| {
        let metadata = job.metadata.as_mut().unwrap();
        metadata["events"][0]["tries"] = json!(100);
        let result = job.result.as_mut().unwrap();
        result["pending"].as_array_mut().unwrap().push(json!({"key":"1:agent.ask"}));
        result["dispatch"]["1:agent.ask"] = json!({"session_ref":"session:late"});
    }).unwrap();
    application.tick();
    wait_for_cancel_attempt(&application, &job.id).await;
    let run = application.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!(run.metadata.unwrap()["events"][1]["session_ref"], "session:late");
    assert_eq!((port.0.load(Ordering::SeqCst), run.state), (asked + 1, JobState::Cancelling));
    // Live 28.12: a run cancelled on 25.12 still waited after 660 tries for a chat that was gone.
    application.jobs.update(&job.id, |job| {
        for event in job.metadata.as_mut().unwrap()["events"].as_array_mut().unwrap() {
            event["tries"] = json!(300);
            event["tried_at_ms"] = json!(0);
        }
    }).unwrap();
    application.tick();
    wait_for_cancel_attempt(&application, &job.id).await;
    let run = application.jobs.get(&job.id).unwrap().unwrap();
    assert_eq!((port.0.load(Ordering::SeqCst), run.state), (asked + 1, JobState::Cancelled));
    let events = run.metadata.unwrap()["events"].clone();
    assert_eq!((&events[0]["outcome"], &events[1]["outcome"]), (&json!("unconfirmed"), &json!("unconfirmed")), "the run says what nobody confirmed");
}

#[tokio::test]
async fn cancellation_waits_for_admitted_child_create() {
    let directory = tempfile::tempdir().unwrap();
    let stops = Arc::new(AtomicUsize::new(0));
    let port: Arc<dyn ApplicationPort> = Arc::new(CountingDeliver(stops.clone(), None));
    let application = hosted(directory.path(), port.clone());
    application.attach_reads(port);
    let job = application
        .jobs
        .start("workflow", "cancel-create", None)
        .unwrap();
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Waiting;
        job.result = Some(json!({"pending":[{"key":"0:agent.ask", "kind":"agent.ask", "args":{}}], "dispatch":{"0:agent.ask":{}}, "journal":{}}));
    }).unwrap();
    let key = format!("{}:0:agent.ask", job.id);
    application
        .inflight
        .lock()
        .unwrap()
        .insert(key.clone(), job.id.clone());
    application.jobs.cancel(&job.id).unwrap();
    application.tick();
    assert_eq!(
        application.jobs.get(&job.id).unwrap().unwrap().state,
        JobState::Cancelling
    );
    application
        .jobs
        .update(&job.id, |job| {
            job.result.as_mut().unwrap()["dispatch"]["0:agent.ask"]["session_ref"] =
                json!("session:child");
        })
        .unwrap();
    application.inflight.lock().unwrap().remove(&key);
    application.tick();
    assert_eq!(
        terminal(&application, &job.id).await.state,
        JobState::Cancelled
    );
    assert_eq!(stops.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cancellation_reconciles_unknown_admitted_create_after_owner_restart() {
    struct CreateThenStop {
        creates: AtomicUsize,
        stops: Arc<Mutex<Vec<String>>>,
    }
    impl ApplicationPort for CreateThenStop {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                match request {
                    catalog::Request::Create(catalog::Create::Named { .. }) => {
                        let attempt = self.creates.fetch_add(1, Ordering::SeqCst);
                        Some(if attempt == 0 {
                            CallToolResult::structured_error(
                                json!({"code":"create_unknown","effect":"unknown"}),
                            )
                        } else {
                            CallToolResult::structured(
                                json!({"state":"created","session_ref":"session:recovered"}),
                            )
                        })
                    }
                    catalog::Request::Stop(catalog::Stop::Stop { request_key, .. }) => {
                        self.stops.lock().unwrap().push(request_key);
                        Some(CallToolResult::structured(json!({"outcome":"confirmed"})))
                    }
                    _ => None,
                }
            })
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let stops = Arc::new(Mutex::new(Vec::new()));
    let port: Arc<dyn ApplicationPort> = Arc::new(CreateThenStop {
        creates: AtomicUsize::new(0),
        stops: stops.clone(),
    });
    let application = hosted(directory.path(), port.clone());
    let job = application
        .jobs
        .start("workflow", "restart-unknown-create", None)
        .unwrap();
    let request = catalog::Request::Create(catalog::Create::Named {
        instance_ref: "test-instance".into(),
        name: format!("wf_{}_0_agent_ask", job.id),
        title: Some("child".into()),
        recover_only: false,
        cwd: directory.path().to_string_lossy().into_owned(),
        model: None,
        reasoning_effort: None,
        service_tier: None,
    });
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Cancelling;
        job.result = Some(json!({
            "pending":[{"key":"0:agent.ask", "kind":"agent.ask", "args":{}}],
            "dispatch":{"0:agent.ask":{
                "create_request": match request {
                    catalog::Request::Create(request) => serde_json::to_value(request).unwrap(),
                    _ => unreachable!(),
                },
                "remote": false
            }},
            "journal":{}
        }));
    }).unwrap();
    drop(application);

    let application = hosted(directory.path(), port.clone());
    application.attach_reads(port);
    application.tick();
    tokio::time::timeout(Duration::from_secs(2), async {
        loop {
            if !application
                .inflight
                .lock()
                .unwrap()
                .contains_key(&format!("cancel:{}", job.id))
            {
                break;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        application.jobs.get(&job.id).unwrap().unwrap().state,
        JobState::Cancelling
    );

    application.tick();
    assert_eq!(
        terminal(&application, &job.id).await.state,
        JobState::Cancelled
    );
    assert_eq!(
        *stops.lock().unwrap(),
        vec![format!("wf-cancel:{}:0:agent.ask", job.id)]
    );
}

#[tokio::test]
async fn cancellation_recovers_without_recreating_and_preserves_the_recorded_intent() {
    struct RecoverThenStop {
        creates: AtomicUsize,
        stops: AtomicUsize,
    }
    impl ApplicationPort for RecoverThenStop {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                match request {
                    catalog::Request::Create(catalog::Create::Named {
                        title,
                        recover_only,
                        ..
                    }) => {
                        assert!(recover_only);
                        assert_eq!(title.as_deref(), Some("stored child title"));
                        assert_eq!(self.creates.fetch_add(1, Ordering::SeqCst), 0);
                        Some(CallToolResult::structured(
                            json!({"session_ref":"session:recovered"}),
                        ))
                    }
                    catalog::Request::Stop(_) => {
                        Some(if self.stops.fetch_add(1, Ordering::SeqCst) == 0 {
                            CallToolResult::structured_error(
                                json!({"code":"stop_unavailable","effect":"unknown"}),
                            )
                        } else {
                            CallToolResult::structured(json!({"outcome":"confirmed"}))
                        })
                    }
                    _ => None,
                }
            })
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let port = Arc::new(RecoverThenStop {
        creates: AtomicUsize::new(0),
        stops: AtomicUsize::new(0),
    });
    let application = hosted(directory.path(), port.clone());
    application.attach_reads(port.clone());
    let job = application
        .jobs
        .start("workflow", "reuse-recovered", None)
        .unwrap();
    let create = catalog::Create::Named {
        instance_ref: "test-instance".into(),
        name: "child".into(),
        title: Some("stored child title".into()),
        recover_only: false,
        cwd: "/tmp".into(),
        model: Some("removed-model".into()),
        reasoning_effort: None,
        service_tier: None,
    };
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Cancelling;
        job.result = Some(json!({"pending":[{"key":"0:agent.ask"}], "dispatch":{"0:agent.ask":{"create_request":create}}, "journal":{}}));
    }).unwrap();

    application.tick();
    wait_for_cancel_attempt(&application, &job.id).await;
    application.tick();
    assert_eq!(
        terminal(&application, &job.id).await.state,
        JobState::Cancelled
    );
    assert_eq!(port.creates.load(Ordering::SeqCst), 1);
    assert_eq!(port.stops.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn cancellation_accepts_create_not_sent_as_proven_absence() {
    struct NotSent(AtomicUsize);
    impl ApplicationPort for NotSent {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                assert!(matches!(
                    request,
                    catalog::Request::Create(catalog::Create::Named {
                        recover_only: true,
                        ..
                    })
                ));
                self.0.fetch_add(1, Ordering::SeqCst);
                Some(CallToolResult::structured_error(
                    json!({"code":"create_not_sent","effect":"none"}),
                ))
            })
        }
    }
    let directory = tempfile::tempdir().unwrap();
    let port = Arc::new(NotSent(AtomicUsize::new(0)));
    let application = hosted(directory.path(), port.clone());
    let job = application
        .jobs
        .start("workflow", "create-not-sent", None)
        .unwrap();
    let create = catalog::Create::Named {
        instance_ref: "test-instance".into(),
        name: "child".into(),
        title: None,
        recover_only: false,
        cwd: "/tmp".into(),
        model: None,
        reasoning_effort: None,
        service_tier: None,
    };
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Cancelling;
        job.result = Some(json!({"pending":[{"key":"0:agent.ask"}], "dispatch":{"0:agent.ask":{"create_request":create}}, "journal":{}}));
    }).unwrap();

    application.tick();
    assert_eq!(
        terminal(&application, &job.id).await.state,
        JobState::Cancelled
    );
    assert_eq!(port.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn cancellation_does_not_treat_retry_effect_none_as_create_absence() {
    struct CreateThenStop {
        creates: AtomicUsize,
        stops: Arc<Mutex<Vec<String>>>,
    }
    impl ApplicationPort for CreateThenStop {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            request: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async move {
                match request {
                    catalog::Request::Create(catalog::Create::Named { .. }) => {
                        Some(if self.creates.fetch_add(1, Ordering::SeqCst) == 0 {
                            CallToolResult::structured_error(
                                json!({"code":"unsupported_model","effect":"none"}),
                            )
                        } else {
                            CallToolResult::structured(
                                json!({"state":"created","session_ref":"session:recovered"}),
                            )
                        })
                    }
                    catalog::Request::Stop(catalog::Stop::Stop { request_key, .. }) => {
                        self.stops.lock().unwrap().push(request_key);
                        Some(CallToolResult::structured(json!({"outcome":"confirmed"})))
                    }
                    _ => None,
                }
            })
        }
    }

    let directory = tempfile::tempdir().unwrap();
    let stops = Arc::new(Mutex::new(Vec::new()));
    let port: Arc<dyn ApplicationPort> = Arc::new(CreateThenStop {
        creates: AtomicUsize::new(0),
        stops: stops.clone(),
    });
    let application = hosted(directory.path(), port.clone());
    let job = application
        .jobs
        .start("workflow", "retry-none", None)
        .unwrap();
    let create = catalog::Create::Named {
        instance_ref: "test-instance".into(),
        name: format!("wf_{}_0_agent_ask", job.id),
        title: Some("child".into()),
        recover_only: false,
        cwd: directory.path().to_string_lossy().into_owned(),
        model: Some("stale-model".into()),
        reasoning_effort: None,
        service_tier: None,
    };
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Cancelling;
            job.result = Some(json!({
                "pending":[{"key":"0:agent.ask"}],
                "dispatch":{"0:agent.ask":{"create_request":create,"remote":false}},
                "journal":{}
            }));
        })
        .unwrap();
    application.attach_reads(port);

    application.tick();
    wait_for_cancel_attempt(&application, &job.id).await;
    assert_eq!(
        application.jobs.get(&job.id).unwrap().unwrap().state,
        JobState::Cancelling
    );
    assert!(stops.lock().unwrap().is_empty());
    application.tick();
    assert_eq!(
        terminal(&application, &job.id).await.state,
        JobState::Cancelled
    );
    assert_eq!(
        *stops.lock().unwrap(),
        vec![format!("wf-cancel:{}:0:agent.ask", job.id)]
    );
}

#[tokio::test]
async fn failed_poll_claim_does_not_spawn_completion() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("owner.db");
    let application = WorkflowApplication::open(&database).unwrap();
    let job = application
        .jobs
        .start("workflow", "failed-claim", None)
        .unwrap();
    let dispatch = json!({"native_session_id":"child", "session_ref":"session:child"});
    application.jobs.update(&job.id, |job| {
        job.state = JobState::Waiting;
        job.result = Some(json!({"journal":{}, "pending":[{"key":"0:agent.ask"}], "dispatch":{"0:agent.ask":dispatch}}));
    }).unwrap();
    let tmp = WorkflowApplication::workflow_jobs_path(&database).with_extension("tmp");
    std::fs::create_dir(&tmp).unwrap();
    let mut answer = Journal::new();
    answer.insert(
        "0:agent.ask".into(),
        JournalValue::Ok {
            ok: true,
            value: json!("answer"),
            rev: 0,
            issued_rev: 0,
        },
    );
    application.spawn_advance_from_poll(
        job.id.clone(),
        "export default async function main() { return 'done'; }".into(),
        answer,
        "0:agent.ask".into(),
        dispatch,
        None,
    );
    std::fs::remove_dir(&tmp).unwrap();
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(
        application.jobs.get(&job.id).unwrap().unwrap().state,
        JobState::Waiting
    );
}

#[tokio::test]
async fn native_exec_finalization_does_not_stop_a_completed_ask() {
    let directory = tempfile::tempdir().unwrap();
    let stops = Arc::new(AtomicUsize::new(0));
    let port: Arc<dyn ApplicationPort> = Arc::new(CountingDeliver(stops.clone(), None));
    let application = hosted(directory.path(), port.clone());
    application.attach_reads(port);
    let job = application
        .jobs
        .start("workflow", "native-then-ask", None)
        .unwrap();
    // Recovery at the boundary after native work is proven complete, with a
    // saved answer from the final ask still present in the old snapshot.
    application
        .jobs
        .update(&job.id, |job| {
            job.state = JobState::Cancelling;
            job.metadata = Some(json!({"native_exec_protocol":1,
            "native_finalization":{"state":"completed","error":null,"result":"answer"}}));
            job.result = Some(json!({
                "pending":[{"key":"1:agent.ask","kind":"agent.ask","args":{}}],
                "dispatch":{"1:agent.ask":{"session_ref":"session:child"}},
                "journal":{"1:agent.ask":{"ok":true,"value":"answer"}}
            }));
        })
        .unwrap();
    application.cancel(&job.id);
    let done = terminal(&application, &job.id).await;
    assert_eq!(done.state, JobState::Completed);
    assert_eq!(done.result, Some(json!("answer")));
    assert_eq!(
        stops.load(Ordering::SeqCst),
        0,
        "normal native finalization must not stop the last AI session"
    );
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn native_exec_cancel_retires_prepared_step_while_ai_dispatch_is_inflight() {
    cancel_native_with_ai_inflight(false).await;
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn review_native_accepted_mixed_stop_survives_policy_generation_change() {
    cancel_native_with_ai_inflight(true).await;
}

/// What happened to the process of a cancelled run before herder restarted.
#[cfg(target_os = "linux")]
#[derive(Clone, Copy)]
enum BeforeRestart {
    /// The exec was only prepared and never launched.
    Prepared,
    /// Its supervisor was lost; `alive` says whether its recorded process still runs.
    SupervisorLost { alive: bool },
    /// Recorded PIDs are gone, but the owned scope cannot be proven empty.
    UnprovenScope,
}

/// Live 29.12 (server-100): cancelled runs whose exec lost its supervisor in a
/// herder restart stayed `cancelling` for hours. Cancel, restart, tick.
#[cfg(target_os = "linux")]
async fn cancelled_run_after_restart(before: BeforeRestart) -> JobRecord {
    use crate::application::process_bindings::ProcessRuntimeConfig;
    use crate::process::{
        ExecutionState, ExecutionStore, LinuxCgroupScope, ProcessIdentity, ProcessTreeScope,
        capture_process,
    };
    use native_policy::{NativeExecConfig, NativeExecPolicy};

    let directory = tempfile::tempdir().unwrap();
    let workspace = directory.path().join("work");
    std::fs::create_dir(&workspace).unwrap();
    let runtime: ProcessRuntimeConfig = serde_json::from_value(json!({
        "version":1,"node_ref":"test-node","worker":std::env::current_exe().unwrap(),
        "execution_root":directory.path().join("processes"),"administrators":["owner"],
        "resources":{"storage_id":"test","authority_node":"test-node","root":directory.path().join("resources"),"schema":"v1","route":{"type":"local"}}
    })).unwrap();
    let config: NativeExecConfig = serde_json::from_value(json!({
        "enabled":true,"uid":unsafe{libc::geteuid()},"gid":unsafe{libc::getegid()},
        "allowed_cwds":[workspace],"default_cwd":workspace,
        "isolation":{"kind":"trusted_user"}
    })).unwrap();
    let make_executor = |store| {
        let policy = NativeExecPolicy::new(config.clone(), "owner", "test-node", "test-instance", "test-generation", &runtime,
            vec![directory.path().join("owner.db")]).unwrap();
        Arc::new(NativeExec::new(store, runtime.worker.clone(), policy, principal(), "test-instance".into()))
    };
    let executor = make_executor(ExecutionStore::open(&runtime.execution_root, &runtime.node_ref).unwrap());
    let port: Arc<dyn ApplicationPort> = Arc::new(CountingDeliver(Arc::new(AtomicUsize::new(0)), None));
    let app = hosted(directory.path(), port.clone());
    let Ok(app) = Arc::try_unwrap(app) else { panic!("fixture has a unique application"); };
    let app = Arc::new(app.with_native_exec(executor.clone()));
    let job = app.jobs.start("workflow", "prepared-restart", None).unwrap();
    let prepared = executor.prepare("owner", &job.id, "0:exec", &json!({"argv":["/bin/sleep","30"]})).unwrap();
    if !matches!(before, BeforeRestart::Prepared) {
        let alive = matches!(before, BeforeRestart::SupervisorLost { alive: true });
        // The same record a restart leaves behind: launched, no receipt,
        // and no working supervisor lock.
        let store = ExecutionStore::from_existing_root(&runtime.execution_root).unwrap();
        let mut record = store.load_record(&prepared.execution_id).unwrap();
        let own = capture_process(std::process::id(), "test-node").unwrap();
        let identity = if alive { own } else { ProcessIdentity { start_ticks: own.start_ticks + 1, ..own } };
        record.state = ExecutionState::Running;
        record.started_at_unix_ms = Some(record.created_at_unix_ms);
        record.worker = Some(identity.clone());
        record.process = Some(identity.clone());
        if matches!(before, BeforeRestart::UnprovenScope) {
            record.tree_scope = Some(ProcessTreeScope::LinuxCgroup(LinuxCgroupScope {
                cgroup_path: directory.path().join("unavailable-cgroup"),
                device: 1,
                inode: 2,
                boot_id: identity.boot_id.clone(),
            }));
        }
        record.observed_members = vec![identity];
        store.save_record(&record).unwrap();
    }
    app.jobs.update(&job.id, |job| {
        job.state = JobState::Cancelling;
        job.metadata = Some(json!({"owner_principal":"owner","owner_instance_id":"test-instance",
            "native_exec_policy":executor.policy_generation(),"native_exec_protocol":1}));
        job.result = Some(json!({"journal":{},"pending":[
            {"key":"0:exec","kind":"exec","args":{"optionsHash":prepared.options_hash}},
            {"key":"1:state.set","kind":"state.set","args":{"key":"cursor","value":1}}
        ],"dispatch":{"0:exec":{"nativeExec":prepared,"state":"prepared"},"1:state.set":{"state":"prepared"}}}));
    }).unwrap();
    drop(app);

    let app = hosted(directory.path(), port);
    let Ok(app) = Arc::try_unwrap(app) else { panic!("fixture has a unique application"); };
    let app = Arc::new(app.with_native_exec(make_executor(ExecutionStore::from_existing_root(&runtime.execution_root).unwrap())));
    if matches!(before, BeforeRestart::SupervisorLost { alive: true } | BeforeRestart::UnprovenScope) {
        for _ in 0..20 {
            app.tick();
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        return app.jobs.get(&job.id).unwrap().unwrap();
    }
    terminal_with_ticks(&app, &job.id).await
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cancelling_prepared_exec_survives_owner_restart() {
    assert_eq!(cancelled_run_after_restart(BeforeRestart::Prepared).await.state, JobState::Cancelled);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cancelled_run_ends_after_restart_when_its_lost_process_is_gone() {
    let job = cancelled_run_after_restart(BeforeRestart::SupervisorLost { alive: false }).await;
    assert_eq!(job.state, JobState::Cancelled);
    let answer = &job.result.as_ref().unwrap()["journal"]["0:exec"];
    assert!(answer.to_string().contains("exec_reconcile_required"), "the lost outcome stays an error: {answer}");
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cancelled_run_waits_while_its_lost_process_still_runs() {
    let job = cancelled_run_after_restart(BeforeRestart::SupervisorLost { alive: true }).await;
    assert_eq!(job.state, JobState::Cancelling);
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn cancelled_run_waits_when_its_lost_process_scope_is_unproven() {
    let job = cancelled_run_after_restart(BeforeRestart::UnprovenScope).await;
    assert_eq!(job.state, JobState::Cancelling);
}
