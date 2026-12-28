use super::*;

#[tokio::test]
async fn uncertain_or_read_only_observed_ask_never_sends_or_stops_again() {
    for case in [EvidenceCase::Duplicate, EvidenceCase::MissingAnchor, EvidenceCase::ReadError,
        EvidenceCase::WrongSchema, EvidenceCase::PendingAnswer] {
        let directory = tempfile::tempdir().unwrap();
        let child = Arc::new(MissingReceiptChat {
            case,
            state: Mutex::new(TranscriptState {
                rows: vec![
                    json!({"role":"user","id":"old-prompt","text":wire_prompt(),"timestamp":"2020-01-01T00:00:00Z"}),
                    json!({"role":"assistant","id":"old-answer","text":"{\"ok\":false}","timestamp":"2020-01-01T00:00:01Z",
                        "endTurn":true,"completionStatus":"finished_successfully"}),
                ],
                ..Default::default()
            }),
        });
        let mut application = hosted(directory.path(), child.clone());
        Arc::get_mut(Arc::get_mut(&mut application).unwrap().host.as_mut().unwrap())
            .unwrap().reader = child.clone();
        application.attach_reads(child.clone());
        let run = application.start_run(
            "ask-uncertain-negative".into(),
            format!("export default async function main() {{ return await ask('continue', {{session:'{SESSION}', route:[{{harness:'chatgpt'}}], schema:{}, maxMs:1500, retries:2}}); }}", schema()),
            Value::Null,
        ).unwrap();
        let done = terminal_with_ticks(&application, &run.id).await;
        assert_eq!(done.state, JobState::Failed, "{case:?}: {done:?}");
        let state = child.state.lock().unwrap();
        assert_eq!(state.sent.len(), 1, "{case:?}: no retries/schema corrections");
        assert_eq!(state.stops, 0, "{case:?}: no unauthorized interruption");
        assert_eq!(state.sent[0].1, wire_prompt());
        assert_eq!(state.baseline_reads, 1);
        assert!(state.later_reads > 0);
        let dispatch = &done.metadata.as_ref().unwrap()["dispatch"]["0:agent.ask"];
        assert!(dispatch["turn_id"].is_null(), "{case:?}: never a fabricated native receipt");
        if matches!(case, EvidenceCase::WrongSchema | EvidenceCase::PendingAnswer) {
            assert_eq!(dispatch["observed_delivery"]["prompt_id"], "new-prompt", "{case:?}");
        } else {
            assert!(dispatch["observed_delivery"].is_null(), "{case:?}: evidence remains unknown");
        }
    }
}


fn synthetic_chat(case: EvidenceCase) -> Arc<MissingReceiptChat> {
    Arc::new(MissingReceiptChat {
        case,
        state: Mutex::new(TranscriptState {
            rows: vec![
                json!({"role":"user","id":"old-prompt","text":wire_prompt(),"timestamp":"2020-01-01T00:00:00Z"}),
                json!({"role":"assistant","id":"old-answer","text":"{\"ok\":false}","timestamp":"2020-01-01T00:00:01Z",
                    "endTurn":true,"completionStatus":"finished_successfully"}),
            ],
            ..Default::default()
        }),
    })
}

fn reopen_ask_host(directory: &Path, port: Arc<dyn ApplicationPort>, child: Arc<MissingReceiptChat>) -> Arc<WorkflowApplication> {
    let mut app = hosted(directory, port.clone());
    Arc::get_mut(Arc::get_mut(&mut app).unwrap().host.as_mut().unwrap())
        .unwrap().reader = child;
    app.attach_reads(port);
    app
}

fn ask_source(max_ms: u64) -> String {
    format!("export default async function main() {{ return await ask('continue', {{session:'{SESSION}', route:[{{harness:'chatgpt'}}], schema:{}, maxMs:{max_ms}, retries:2}}); }}", schema())
}

/// A provider outside the workflow host accepts the first effect and never
/// returns its result to that host. Reopening the persisted host must not
/// execute that delivery again even if the provider has no receipt.
struct CrashBeforeAck {
    child: Arc<MissingReceiptChat>,
    first: std::sync::atomic::AtomicBool,
    entered: tokio::sync::Notify,
}

impl ApplicationPort for CrashBeforeAck {
    fn call<'a>(&'a self, identity: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let send = matches!(&request, catalog::Request::Deliver(catalog::Deliver::Session { .. }));
            let response = self.child.call(identity, request).await;
            if send && !self.first.swap(true, Ordering::SeqCst) {
                self.entered.notify_one();
                // The actual provider operation happened. The original host
                // never sees this response or saves post-call dispatch state.
                return std::future::pending().await;
            }
            response
        })
    }
}

#[tokio::test]
async fn persisted_host_reopen_after_accepted_ask_without_result_never_redelivers() {
    let directory = tempfile::tempdir().unwrap();
    let child = synthetic_chat(EvidenceCase::Unique);
    let provider = Arc::new(CrashBeforeAck {
        child: child.clone(), first: std::sync::atomic::AtomicBool::new(false),
        entered: tokio::sync::Notify::new(),
    });
    // A dedicated runtime owns the original host and its spawned dispatch.
    // Dropping just the application handle would leave that dispatch alive,
    // retaining the legitimate registry owner lease (not a process crash).
    let path = directory.path().to_path_buf();
    let first_provider = provider.clone();
    let first_child = child.clone();
    let (id, before) = tokio::task::spawn_blocking(move || {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
        let (id, before, old_registry) = runtime.block_on(async {
            let original = reopen_ask_host(&path, first_provider.clone(), first_child.clone());
            let run = original.start_run("ask-crash-before-ack".into(), ask_source(5000), Value::Null).unwrap();
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    original.tick();
                    tokio::select! {
                        _ = first_provider.entered.notified() => break,
                        _ = tokio::time::sleep(Duration::from_millis(10)) => {}
                    }
                }
            }).await.expect("provider accepted the effect");
            assert_eq!(first_child.state.lock().unwrap().sent.len(), 1);
            let record = original.jobs.get(&run.id).unwrap().unwrap();
            let before = record.result.unwrap()["dispatch"]["0:agent.ask"].clone();
            assert!(before["ask_delivery_baseline"].is_object(), "baseline is saved before provider call");
            (run.id, before, Arc::downgrade(&original.jobs))
        });
        // Cancel only the synthetic host runtime. The external provider and
        // persisted registry survive. There is no post-call save, Stop, or
        // forced lease release; dropping all original tasks releases ownership.
        drop(runtime);
        assert!(old_registry.upgrade().is_none(), "the old registry and owner lease must be gone");
        (id, before)
    }).await.unwrap();
    let reopened = reopen_ask_host(directory.path(), provider, child.clone());
    assert!(reopened.inflight.lock().unwrap().is_empty(), "fresh host has no original task");
    let persisted = reopened.jobs.get(&id).unwrap().unwrap().result.unwrap();
    assert_eq!(persisted["dispatch"]["0:agent.ask"], before, "reopened exactly the stored pre-ack record");
    let done = tokio::time::timeout(Duration::from_secs(8), async {
        loop {
            reopened.tick();
            assert_eq!(child.state.lock().unwrap().sent.len(), 1, "duplicate delivery before terminal result");
            if let Some(job) = reopened.jobs.get(&id).unwrap() && job.state.terminal() { break job; }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    }).await.unwrap_or_else(|_| panic!("reopened run stalled; sends={}, state={:?}",
        child.state.lock().unwrap().sent.len(), reopened.jobs.get(&id).unwrap()));
    assert_eq!(before["dispatched"], true, "potential admission persisted before effect");
    assert_eq!(before["awaiting_receipt"], true);
    assert!(before["ask_delivery_armed"].is_object());
    let state = child.state.lock().unwrap();
    assert_eq!(state.sent.len(), 1, "reopened ask re-delivered; pre-crash dispatched={}, awaiting={}",
        before["dispatched"], before["awaiting_receipt"]);
    assert_eq!(state.stops, 0);
    assert_eq!(done.result, Some(json!({"ok":true})), "{done:?}");
    assert_eq!(state.sent[0].1, wire_prompt());
    assert_eq!(state.baseline_reads, 1);
    assert!(state.later_reads > 0);
    let dispatch = &done.metadata.as_ref().unwrap()["dispatch"]["0:agent.ask"];
    assert!(dispatch["turn_id"].is_null());
    assert_eq!(dispatch["observed_delivery"]["prompt_id"], "new-prompt");
}

struct ContradictoryReceipt {
    child: Arc<MissingReceiptChat>,
    receipt: Value,
}

impl ApplicationPort for ContradictoryReceipt {
    fn call<'a>(&'a self, identity: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if matches!(&request, catalog::Request::Deliver(catalog::Deliver::Receipt { .. })) {
                return Some(CallToolResult::structured(self.receipt.clone()));
            }
            self.child.call(identity, request).await
        })
    }
}

#[tokio::test]
async fn contradictory_receipt_never_authorizes_a_new_delivery_generation() {
    for (receipt, case) in [
        (json!({"found":false,"state":"rejected","effect":"none"}), EvidenceCase::Unique),
        (json!({"found":false,"state":"definitely_not_sent"}), EvidenceCase::Unique),
        (json!({"found":true,"state":"rejected","effect":"none","admitted":true}), EvidenceCase::Unique),
        (json!({"found":false,"state":"rejected","effect":"none"}), EvidenceCase::MissingAnchor),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let child = synthetic_chat(case);
        let port = Arc::new(ContradictoryReceipt { child: child.clone(), receipt:receipt.clone() });
        let app = reopen_ask_host(directory.path(), port, child.clone());
        let run = app.start_run("ask-contradictory-receipt".into(), ask_source(1800), Value::Null).unwrap();
        let done = terminal_with_ticks(&app, &run.id).await;
        let state = child.state.lock().unwrap();
        assert_eq!(state.sent.len(), 1, "{receipt}: contradiction is not non-submission");
        assert!(state.sent[0].0.ends_with(":g0"), "{receipt}: no new generation");
        assert_eq!(state.stops, 0);
        let dispatch = &done.metadata.as_ref().unwrap()["dispatch"]["0:agent.ask"];
        assert!(dispatch["turn_id"].is_null());
        if matches!(case, EvidenceCase::Unique) {
            assert_eq!(done.result, Some(json!({"ok":true})), "{receipt}: reconcile the page instead");
            assert_eq!(dispatch["observed_delivery"]["prompt_id"], "new-prompt");
        } else {
            assert_eq!(done.state, JobState::Failed, "{receipt}: no anchor, outcome remains unknown");
            assert!(done.error.as_deref().is_some_and(|error| error.contains("delivery outcome unknown")),
                "{receipt}: {done:?}");
            assert!(dispatch["observed_delivery"].is_null());
        }
    }
}
