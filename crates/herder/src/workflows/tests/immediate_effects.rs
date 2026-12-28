use super::*;

#[tokio::test]
async fn stop_before_immediate_admission_never_calls_the_effect() {
    for kind in ["http", "browser"] {
        let directory = tempfile::tempdir().unwrap();
        let mut app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let source = if kind == "http" {
            "async function main() { await http({url:'https://example.invalid'}); }"
        } else {
            "async function main() { await browser('fixture','effect',{}); }"
        };
        let (run, compiled) = immediate_fixture(&app, kind, source);
        let stop = app.clone_for_task();
        app.immediate_test_before_dispatch = Some(Arc::new(move |id| {
            stop.jobs.cancel(id).unwrap();
            stop.cancel(id);
        }));
        let effects = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&effects);
        app.immediate_test_effect = Some(Arc::new(move || { counted.fetch_add(1, Ordering::SeqCst); }));
        app.advance(run.id.clone(), compiled, Journal::new()).await;
        assert_eq!(effects.load(Ordering::SeqCst), 0, "{kind}");
        assert_eq!(app.jobs.get(&run.id).unwrap().unwrap().state, JobState::Cancelled, "{kind}");
    }
}

#[tokio::test]
async fn stop_waits_for_the_accepted_immediate_receipt() {
    for stable_exec_order in [false, true] {
    for kind in ["http", "browser"] {
        let directory = tempfile::tempdir().unwrap();
        let mut app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let source = if kind == "http" {
            "async function main() { await http({url:'https://example.invalid'}); }"
        } else {
            "async function main() { await browser('fixture','effect',{}); }"
        };
        let (run, compiled) = immediate_fixture(&app, kind, source);
        let StepResult::Suspended(pending) = run_step(&compiled, &Journal::new(), &Value::Null) else { panic!("expected effect") };
        let key = pending[0].key.clone();
        app.jobs.update(&run.id, |job| {
            job.metadata.as_mut().unwrap()["stable_exec_order"] = json!(stable_exec_order);
        }).unwrap();
        let stop = app.clone_for_task();
        let id = run.id.clone();
        let observed = Arc::new(Mutex::new(Vec::new()));
        let saved = Arc::clone(&observed);
        app.immediate_test_effect = Some(Arc::new(move || {
            stop.jobs.cancel(&id).unwrap();
            stop.cancel(&id);
            saved.lock().unwrap().push(stop.jobs.get(&id).unwrap().unwrap().state);
        }));
        app.advance(run.id.clone(), compiled, Journal::new()).await;
        assert_eq!(*observed.lock().unwrap(), vec![JobState::Cancelling], "{kind}");
        let finished = app.jobs.get(&run.id).unwrap().unwrap();
        assert_eq!(finished.state, JobState::Cancelled, "{kind}");
        let journal: Journal = serde_json::from_value(finished.result.unwrap()["journal"].clone()).unwrap();
        assert!(journal[&key].is_ok(), "{kind}");
        assert!(journal[&key].revision() > 0);
        assert_eq!(journal[&key].issued_revision(), pending[0].issued_rev);
        assert_eq!(matches!(journal[&key], JournalValue::Sequenced { .. }), stable_exec_order);
        assert!(!app.inflight.lock().unwrap().keys().any(|key| key.starts_with(&format!("{}:immediate:", run.id))));
    }
    }
}

#[tokio::test]
async fn accepted_browser_deadline_cannot_be_retried_or_hidden_by_catch() {
    use crate::application::fleet::relay::RelayCallFailure;
    for stable_exec_order in [false, true] {
    for stop_during_call in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let mut app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
        let source = "async function main() { try { await retry(2, () => browser('fixture','effect',{})); return 'ok'; } catch { return 'caught'; } }";
        let (run, compiled) = immediate_fixture(&app, "unknown-browser", source);
        app.jobs.update(&run.id, |job| {
            job.metadata.as_mut().unwrap()["stable_exec_order"] = json!(stable_exec_order);
        }).unwrap();
        let stop = app.clone_for_task();
        let id = run.id.clone();
        let calls = Arc::new(AtomicUsize::new(0));
        let counted = Arc::clone(&calls);
        app.browser_test_call = Some(Arc::new(move |_| {
            counted.fetch_add(1, Ordering::SeqCst);
            if stop_during_call {
                stop.jobs.cancel(&id).unwrap();
                stop.cancel(&id);
            }
            Err(RelayCallFailure::OutcomeUnknown("gptadmin_deadline"))
        }));
        app.advance(run.id.clone(), compiled, Journal::new()).await;
        let finished = app.jobs.get(&run.id).unwrap().unwrap();
        assert_eq!(finished.state, JobState::Failed, "{stop_during_call}: {finished:?}");
        assert_eq!(finished.error.as_deref(), Some(UNCONFIRMED_EXTERNAL_EFFECT));
        assert_eq!(calls.load(Ordering::SeqCst), 1);
        let journal: Journal = serde_json::from_value(finished.result.unwrap()["journal"].clone()).unwrap();
        assert!(journal_has_unconfirmed_effect(&journal));
        let answer = journal.values().find(|value| unconfirmed_external_effect(value)).unwrap();
        assert!(answer.revision() > 0);
        assert_eq!(matches!(answer, JournalValue::Sequenced { .. }), stable_exec_order);
    }
    }
}

#[tokio::test]
async fn browser_uncertainty_prevents_later_pending_effects() {
    use crate::application::fleet::relay::RelayCallFailure;
    let directory = tempfile::tempdir().unwrap();
    let mut app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let source = "async function main() { await Promise.all([browser('fixture','effect',{}), http({url:'https://example.invalid'})]); }";
    let (run, compiled) = immediate_fixture(&app, "unknown-sibling", source);
    let StepResult::Suspended(pending) = run_step(&compiled, &Journal::new(), &Value::Null) else { panic!("expected calls") };
    assert_eq!(pending.iter().map(|call| call.kind.as_str()).collect::<Vec<_>>(), vec!["browser", "http"]);
    let browsers = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&browsers);
    app.browser_test_call = Some(Arc::new(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        Err(RelayCallFailure::OutcomeUnknown("gptadmin_deadline"))
    }));
    let other_effects = Arc::new(AtomicUsize::new(0));
    let counted = Arc::clone(&other_effects);
    app.immediate_test_effect = Some(Arc::new(move || { counted.fetch_add(1, Ordering::SeqCst); }));
    app.advance(run.id.clone(), compiled, Journal::new()).await;
    assert_eq!(browsers.load(Ordering::SeqCst), 1);
    assert_eq!(other_effects.load(Ordering::SeqCst), 0);
    assert_eq!(app.jobs.get(&run.id).unwrap().unwrap().error.as_deref(), Some(UNCONFIRMED_EXTERNAL_EFFECT));
}

#[tokio::test]
async fn unconfirmed_immediate_journal_stops_before_guest_replay() {
    let directory = tempfile::tempdir().unwrap();
    let mut app = WorkflowApplication::open(&directory.path().join("owner.db")).unwrap();
    let source = "async function main() { try { await browser('fixture','effect',{}); } catch {} return 'caught'; }";
    let (run, compiled) = immediate_fixture(&app, "unknown-replay", source);
    let journal = Journal::from([("previous".into(), JournalValue::Err {
        ok: false, error: UNCONFIRMED_EXTERNAL_EFFECT.into(), rev: 1, issued_rev: 0,
    })]);
    app.jobs.update(&run.id, |job| {
        job.result = Some(json!({"source":compiled,"journal":journal,"pending":[],"dispatch":{}}));
    }).unwrap();
    app.browser_test_call = Some(Arc::new(|_| panic!("guest replay reached another browser call")));
    app.advance(run.id.clone(), compiled, journal).await;
    let finished = app.jobs.get(&run.id).unwrap().unwrap();
    assert_eq!(finished.state, JobState::Failed);
    assert_eq!(finished.error.as_deref(), Some(UNCONFIRMED_EXTERNAL_EFFECT));
}

#[tokio::test]
async fn immediate_effect_intent_without_receipt_fails_closed_on_restart() {
    for kind in ["http", "browser"] {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let mut app = WorkflowApplication::open(&database).unwrap();
        let source = if kind == "http" { "async function main() { await http({url:'https://example.com'}); }" } else { "async function main() { await browser('test','effect',{}); }" };
        let compiled = source.to_owned(); // plain JS: no TypeScript toolchain, so no AGENT_HERDER_TYPESCRIPT_MODULE dependency
        let StepResult::Suspended(pending) = run_step(&compiled, &Journal::new(), &Value::Null) else { panic!("expected call") };
        let key = pending[0].key.clone();
        let effects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&effects);
        app.immediate_test_effect = Some(Arc::new(move || {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            panic!("simulated crash after external effect");
        }));
        let run = app.jobs.admit("workflow", kind, None, Some(json!({"workflow":"sample"})), |_| false).unwrap().0;
        app.jobs.update(&run.id, |job| {
            job.state = JobState::Running;
            job.result = Some(json!({"source":compiled,"journal":{},"pending":pending,"dispatch":{}}));
        }).unwrap();
        let task_app = app.clone_for_task();
        let task_id = run.id.clone();
        let task_source = compiled.clone();
        assert!(tokio::spawn(async move { task_app.advance(task_id, task_source, Journal::new()).await }).await.is_err());
        assert_eq!(effects.load(std::sync::atomic::Ordering::SeqCst), 1);
        assert_eq!(app.jobs.get(&run.id).unwrap().unwrap().result.unwrap()["dispatch"][&key]["immediate_intent"], true);
        drop(app);
        let mut reopened = WorkflowApplication::open(&database).unwrap();
        let counter = Arc::clone(&effects);
        reopened.immediate_test_effect = Some(Arc::new(move || { counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }));
        let writes = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let attempts = Arc::clone(&writes);
        reopened.immediate_test_write = Some(Arc::new(move || attempts.fetch_add(1, Ordering::SeqCst) != 0));
        reopened.tick();
        let done = terminal(&reopened, &run.id).await;
        assert_eq!(done.state, JobState::Failed);
        assert_eq!(done.error.as_deref(), Some(UNCONFIRMED_EXTERNAL_EFFECT), "{kind}");
        assert_eq!(effects.load(std::sync::atomic::Ordering::SeqCst), 1, "{kind} was re-dispatched");
        assert_eq!(writes.load(Ordering::SeqCst), 2);
    }
}

#[tokio::test]
async fn tick_recovers_saved_immediate_receipt_without_repeating_effect() {
    for kind in ["http", "browser"] {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let app = WorkflowApplication::open(&database).unwrap();
        let source = if kind == "http" { "async function main() { await http({url:'https://example.com'}); return 42; }" } else { "async function main() { await browser('test','effect',{}); return 42; }" };
        let compiled = compile_workflow(source).unwrap();
        let StepResult::Suspended(pending) = run_step(&compiled, &Journal::new(), &Value::Null) else { panic!("expected call") };
        let key = pending[0].key.clone();
        let run = app.jobs.admit("workflow", kind, None, Some(json!({"workflow":"sample"})), |_| false).unwrap().0;
        app.jobs.update(&run.id, |job| {
            job.state = JobState::Running;
            job.result = Some(json!({"source":compiled,"journal":{key.clone():{"ok":true,"value":null}},"pending":pending,"dispatch":{key.clone():{"immediate_intent":true}}}));
        }).unwrap();
        drop(app);
        let mut reopened = WorkflowApplication::open(&database).unwrap();
        let effects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&effects);
        reopened.immediate_test_effect = Some(Arc::new(move || { counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }));
        reopened.tick();
        let done = terminal(&reopened, &run.id).await;
        assert_eq!(done.state, JobState::Completed, "{kind}: {done:?}");
        assert_eq!(done.result, Some(json!(42)));
        assert_eq!(effects.load(std::sync::atomic::Ordering::SeqCst), 0, "{kind} was re-dispatched");
    }
}

#[test]
fn workflow_state_write_respects_cross_process_lock() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("workflows.json");
    let repository = WorkflowRepository::open(&path).unwrap();
    let lock = fs::File::create(path.with_extension("workflows.lock")).unwrap();
    lock.lock().unwrap();
    std::thread::scope(|scope| {
        let (send, receive) = std::sync::mpsc::channel();
        scope.spawn(move || {
            send.send(repository.set_state("sample", "cursor", json!(1), false, None, Some(0), None, "test")).unwrap();
        });
        let while_locked = receive.recv_timeout(Duration::from_millis(300));
        lock.unlock().unwrap();
        assert!(matches!(while_locked, Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
        receive.recv_timeout(Duration::from_secs(2)).unwrap().unwrap();
    });
}

#[test]
fn compiler_rejects_invalid_source_with_non_normalized_temp_path() {
    let directory = tempfile::tempdir().unwrap();
    fs::create_dir(directory.path().join("nested")).unwrap();
    let source = directory.path().join("nested/../workflow.ts");
    let facade = directory.path().join("facade.d.ts");
    fs::write(&source, "export default async function main() { const n: number = 'bad'; return n; }").unwrap();
    fs::write(&facade, FACADE_DTS).unwrap();
    let output = Command::new("node").arg("-e").arg(TYPESCRIPT_DRIVER)
        .arg(typescript_module().unwrap()).arg(source).arg(facade).output().unwrap();
    assert!(!output.status.success());
}

#[tokio::test]
async fn immediate_effect_receipt_is_durable_before_next_wait() {
    for kind in ["http", "browser"] {
        let directory = tempfile::tempdir().unwrap();
        let database = directory.path().join("owner.db");
        let mut app = WorkflowApplication::open(&database).unwrap();
        let source = if kind == "http" { "async function main() { await http({url:'https://example.com'}); await sleep(60000); }" } else { "async function main() { await browser('test','effect',{}); await sleep(60000); }" };
        let compiled = compile_workflow(source).unwrap();
        let effects = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let counter = Arc::clone(&effects);
        app.immediate_test_effect = Some(Arc::new(move || { counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }));
        let run = app.jobs.admit("workflow", kind, None, Some(json!({"workflow":"sample"})), |_| false).unwrap().0;
        app.jobs.update(&run.id, |job| { job.state = JobState::Running; }).unwrap();
        app.advance(run.id.clone(), compiled.clone(), Journal::new()).await;
        let stored = app.jobs.get(&run.id).unwrap().unwrap();
        assert_eq!(stored.state, JobState::Waiting);
        let journal: Journal = serde_json::from_value(stored.result.unwrap()["journal"].clone()).unwrap();
        assert_eq!(journal.len(), 1);
        drop(app);
        let mut reopened = WorkflowApplication::open(&database).unwrap();
        let counter = Arc::clone(&effects);
        reopened.immediate_test_effect = Some(Arc::new(move || { counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst); }));
        reopened.jobs.resume_interrupted(&run.id).unwrap();
        reopened.jobs.update(&run.id, |job| { job.state = JobState::Running; }).unwrap();
        reopened.advance(run.id.clone(), compiled, journal).await;
        assert_eq!(effects.load(std::sync::atomic::Ordering::SeqCst), 1, "{kind} was re-dispatched");
    }
}

#[tokio::test]
async fn runtime_state_replays_once_and_survives_owner_restart() {
    let directory = tempfile::tempdir().unwrap();
    let database = directory.path().join("owner.db");
    let application = WorkflowApplication::open(&database).unwrap();
    let source = r#"export default async function main(args: { value: number }) {
            await state.set("cursor", { value: args.value }, { metadata: { source: "test" } });
            return await state.get("cursor");
        }"#;
    application
        .workflows
        .save_source("stateful", source, None)
        .unwrap();
    let run = application
        .start_run("stateful".into(), source.into(), json!({"value":7}))
        .unwrap();
    let done = terminal(&application, &run.id).await;
    assert_eq!(done.result, Some(json!({"value":7})));
    let replay = application
        .start_run("stateful".into(), source.into(), json!({"value":7}))
        .unwrap();
    assert_eq!(replay.id, run.id);
    assert_eq!(
        application.workflows.list_state("stateful").unwrap()[0].revision,
        1
    );
    drop(application);

    let reopened = WorkflowApplication::open(&database).unwrap();
    let state = reopened.workflows.list_state("stateful").unwrap();
    assert_eq!(state[0].value, Some(json!({"value":7})));
    assert_eq!(state[0].last_writer_run.as_deref(), Some(run.id.as_str()));
}

#[test]
fn web_ui_default_workflow_compiles_against_facade() {
    let screen = include_str!("../../../../../src/web-ui/workflow-screen.tsx");
    let source = screen.split_once("const NEW_WORKFLOW_SOURCE = `").unwrap().1.split_once('`').unwrap().0;
    validate_source(source).unwrap();
}

#[test]
fn graph_is_honest_about_opaque_code_and_exposes_admitted_child_ref() {
    let source = r#"
            export default async function main() {
                const misleading = "ask('not a call')";
                const matcher = /http(fake)/;
                const response = await http({ url: "https://example.com" });
                return response.status + misleading.length + matcher.source.length;
            }
        "#;
    let graph = definition_graph("sample", 3, source);
    assert_eq!(graph["nodes"][0]["kind"], "code");
    assert_eq!(
        graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|node| node["operation"] == "http")
            .count(),
        1
    );
    assert!(
        graph["nodes"]
            .as_array()
            .unwrap()
            .iter()
            .all(|node| node["operation"] != "ask")
    );

    let run = JobRecord {
        id: "run-1".into(),
        kind: "workflow".into(),
        request_key: "sample:digest".into(),
        state: JobState::Waiting,
        created_at_ms: 1,
        updated_at_ms: 2,
        owner_session_id: None,
        progress: 0,
        status_message: None,
        result: Some(json!({
            "journal": {},
            "pending": [{"key":"0:agent.ask","kind":"agent.ask","args":{}}],
            "dispatch": {"0:agent.ask":{"session_ref":"codex://host/thread-7","native_session_id":"thread-7","harness":"codex","remote":false}}
        })),
        metadata: Some(json!({
            "workflow":"sample",
            "definition_revision":3,
            "events":[{"key":"1:log","kind":"log","value":{"token":"never-in-graph"}}]
        })),
        error: None,
    };
    let trace = execution_graph(&run);
    assert_eq!(trace["nodes"][0]["session_ref"], "codex://host/thread-7");
    assert_eq!(trace["nodes"][0]["native_session_id"], "thread-7");
    assert_eq!(trace["nodes"][0]["harness"], "codex");
    assert_eq!(trace["nodes"][0]["remote"], false);
    assert!(!trace.to_string().contains("never-in-graph"));
}

#[test]
fn http_and_browser_are_native_journalled_primitives() {
    let source = r#"async function main() {
            const page = await http({ method: "GET", url: "https://example.com", retries: 1 });
            return browser("shell:server-100", "browser_status", { action: "list", page });
        }"#;
    assert!(validate_source(source).is_ok());
    assert_eq!(
        run_step(source, &Journal::new(), &Value::Null),
        StepResult::Suspended(vec![PendingCall {
            key: "0:http".into(),
            kind: "http".into(),
            args: json!({"method":"GET","url":"https://example.com","retries":1}), issued_rev: 0 }])
    );
    assert!(validate_http_url("http://127.0.0.1/admin").is_err());
    assert!(validate_http_url("file:///etc/passwd").is_err());
    assert_eq!(
        browser_mcp_request("browser_status", json!({"action":"list"})),
        (
            "mcp_call",
            json!({"ref":"bezbrowser","name":"browser_status","arguments":{"action":"list"}})
        )
    );
}

#[tokio::test]
async fn http_304_is_returned_without_redirect() {
    use tokio::io::AsyncWriteExt;
    let listener = crate::test_ports::loopback_listener_async();
    let address = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut buf = [0; 4096];
        let _ = socket.read(&mut buf).await;
        socket.write_all(b"HTTP/1.1 304 Not Modified\r\nConnection: close\r\n\r\n").await.unwrap();
    });
    let request = serde_json::from_value(json!({"url":format!("http://{address}/")})).unwrap();
    assert_eq!(execute_http_request(request, |_| Err("unused".into()), true).await.unwrap().status, 304);
    server.await.unwrap();
}

#[tokio::test]
async fn redaction_never_expands_inserted_markers() {
    let secrets = vec!["E".to_owned(); 3];
    assert_eq!(response_redactor(&secrets)("E".into()), "[REDACTED]");
}

#[tokio::test]
async fn http_mutations_do_not_retry_ambiguous_responses() {
    use tokio::io::AsyncWriteExt;
    for method in ["POST", "PUT", "PATCH", "DELETE"] {
        let listener = crate::test_ports::loopback_listener_async();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let mut count = 0;
            while let Ok(Ok((mut socket, _))) = tokio::time::timeout(Duration::from_millis(300), listener.accept()).await {
                count += 1;
                let mut buf = [0; 4096];
                let _ = socket.read(&mut buf).await;
                let _ = socket.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
            }
            count
        });
        let request = serde_json::from_value(json!({"url":format!("http://{address}/"),"method":method,"retries":1})).unwrap();
        let _ = execute_http_request(request, |_| Err("unused".into()), true).await;
        assert_eq!(server.await.unwrap(), 1, "{method}");
    }
}

#[tokio::test]
async fn http_cross_origin_redirect_never_forwards_secrets() {
    use tokio::io::AsyncWriteExt;
    for credential in ["body", "custom", "authorization", "cookie"] {
        let source = crate::test_ports::loopback_listener_async();
        let destination = crate::test_ports::loopback_listener_async();
        let target = destination.local_addr().unwrap();
        let destination_task = tokio::spawn(async move {
            if let Ok(Ok((mut socket, _))) = tokio::time::timeout(Duration::from_secs(2), destination.accept()).await {
                let mut buf = [0; 8192];
                let _ = socket.read(&mut buf).await;
                let _ = socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
                true
            } else { false }
        });
        let address = source.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut socket, _) = source.accept().await.unwrap();
            let mut buf = [0; 8192];
            let _ = socket.read(&mut buf).await.unwrap();
            socket.write_all(format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: http://{target}/leak\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
        });
        let mut input = json!({"url":format!("http://{address}/"),"method":"POST"});
        match credential {
            "body" => input["body"] = json!({"secretRef":"test"}),
            "custom" => input["headers"] = json!({"x-custom":{"secretRef":"test"}}),
            "authorization" => input["headers"] = json!({"authorization":"secret"}),
            _ => input["cookies"] = json!({"session":"secret"}),
        }
        let request = materialize_http_request(serde_json::from_value(input).unwrap(), |_| Ok("secret".into()), true).unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(5), execute_http_attempt(&request, true, &AtomicBool::new(false))).await.unwrap();
        server.await.unwrap();
        assert!(outcome.is_err(), "{credential}");
        assert!(!destination_task.await.unwrap(), "{credential} was forwarded");
    }
}

#[tokio::test]
async fn an_mcp_step_names_the_reason_the_relay_link_is_off() {
    let directory = tempfile::tempdir().unwrap();
    let application = Arc::new(
        WorkflowApplication::open(&directory.path().join("owner.db"))
            .unwrap()
            .with_host(WorkflowHost {
                identity: principal(),
                create: Arc::new(FakeChild(Arc::default())),
                create_resolver: None,
                deliver: Arc::new(FakeChild(Arc::default())),
                mcp: RelayLink::off(RelayOffReason::FingerprintMismatch),
                callback: None,
                reader: Arc::new(NoCompletion),
                instance_ref: "test-instance".into(),
                cwd: directory.path().to_string_lossy().into_owned(),
                reads: OnceLock::new(),
            }),
    );
    let source = "async function main() { return await mcp('target','tool',{}); }";
    let (run, compiled) = immediate_fixture(&application, "relay-off", source);
    application
        .advance(run.id.clone(), compiled, Journal::new())
        .await;
    let finished = application.jobs.get(&run.id).unwrap().unwrap();
    assert_eq!(finished.state, JobState::Failed);
    assert_eq!(
        finished.error.as_deref(),
        Some("gptadmin relay is unavailable: the credential fingerprint does not match the pin")
    );
}
