use super::*;
use crate::application::coordination::{
    channel_store::ChannelStore, goals, hand_out, mailbox, worker_models::Place,
};

const SESSION: &str = "session:late-worker";
const PROOF: &str = "proof from the original OpenCode worker";

struct LateWorker {
    store: ChannelStore,
    folder: String,
    sent: Mutex<Vec<(String, u64)>>,
    receipts: AtomicUsize,
    reads_after_send: AtomicUsize,
    wakes: AtomicUsize,
}

impl LateWorker {
    fn goal(&self, name: &str, args: Value) -> Value {
        let context = mailbox::Context::now("test".into()).unwrap();
        goals::call(&self.store, name, args, &context, None).unwrap()
    }
}

impl ApplicationPort for LateWorker {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let value = match request {
                catalog::Request::Coordination {
                    name: "goal_list",
                    arguments,
                } if arguments["start"].is_number() => {
                    let me = format!("herder-hands-{}", arguments["runId"].as_str().unwrap());
                    let start = hand_out::Start {
                        planner: false,
                        topic: "p".into(),
                        id: "one".into(),
                        me,
                        folder: self.folder.clone(),
                        prompt: "one: you do this one item of the shared list \"p\".\n\nFix it."
                            .into(),
                        brief_revision: hand_out::brief_revision("Fix it.", None),
                        route: vec![Place {
                            instance: "test-instance".into(),
                            model: Some("test-model".into()),
                            members: vec![],
                        }],
                        steps: vec![],
                        away: vec![],
                        router: None,
                        awaited: false,
                    };
                    json!({"start":[start],"held":[]})
                }
                catalog::Request::Coordination {
                    name: "mailbox_post",
                    ..
                } => {
                    self.wakes.fetch_add(1, Ordering::SeqCst);
                    json!({})
                }
                catalog::Request::Coordination { name, arguments } => self.goal(name, arguments),
                catalog::Request::Create(catalog::Create::Named { .. }) => {
                    json!({"session_ref":SESSION,"native_session_id":"worker","outcome":"confirmed"})
                }
                catalog::Request::Deliver(catalog::Deliver::Session { message, .. }) => {
                    self.sent.lock().unwrap().push((message, unix_ms()));
                    json!({"code":"outcome_unknown","effect":"unknown"})
                }
                catalog::Request::Deliver(catalog::Deliver::Receipt { .. }) => {
                    self.receipts.fetch_add(1, Ordering::SeqCst);
                    json!({"found":false})
                }
                catalog::Request::Session(catalog::Session::Messages { .. }) => {
                    let mut rows = vec![];
                    let sent = self.sent.lock().unwrap();
                    if let Some((prompt, created)) = sent.first() {
                        assert!(self.receipts.load(Ordering::SeqCst) > 0);
                        let look = self.reads_after_send.fetch_add(1, Ordering::SeqCst);
                        if look == 0 {
                            return Some(CallToolResult::structured_error(
                                json!({"code":"provider_unreachable"}),
                            ));
                        }
                        // A stable user row, then the original worker answers on a later read.
                        if look > 1 {
                            rows.push(json!({"role":"assistant","id":"reply",
                                "text":json!({"outcome":"done","result":PROOF,"checked":"no_code"}).to_string(),
                                "created":unix_ms(),"completed":unix_ms(),"phase":"stop","partial":false}));
                        }
                        rows.push(
                            json!({"role":"user","id":"prompt","text":prompt,"created":created}),
                        );
                    }
                    json!({"session_ref":SESSION,"page":{"messages":rows,"complete":true,
                        "next_cursor":null}})
                }
                catalog::Request::Session(catalog::Session::Status { .. }) => {
                    json!({"status":"idle","turn":"ended","status_authoritative":true})
                }
                _ => return None,
            };
            Some(CallToolResult::structured(value))
        })
    }
}

impl WorkflowCompletionReader for LateWorker {
    fn harness(&self) -> &str {
        "opencode"
    }

    fn completion(&self, _: &str, _: Option<&str>) -> Result<Option<WorkflowCompletion>, String> {
        panic!("without a native receipt the answer must be bound to the observed prompt");
    }
}

#[tokio::test]
async fn hand_out_keeps_the_worker_after_its_receipt_deadline() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(LateWorker {
        store: ChannelStore::new(directory.path().join("channels")),
        folder: directory.path().to_string_lossy().into_owned(),
        sent: Mutex::new(Vec::new()),
        receipts: AtomicUsize::new(0),
        reads_after_send: AtomicUsize::new(0),
        wakes: AtomicUsize::new(0),
    });
    child.goal(
        "goal_set",
        json!({"topic":"p","id":"one","me":"filer","state":"open","size":"S","text":"Fix it."}),
    );
    let reads: Arc<dyn ApplicationPort> = child.clone();
    let app = WorkflowApplication::open(&directory.path().join("owner.db"))
        .unwrap()
        .with_host(WorkflowHost {
            identity: principal(),
            create: child.clone(),
            create_resolver: None,
            deliver: child.clone(),
            mcp: RelayLink::off(RelayOffReason::NoPin),
            callback: None,
            reader: child.clone(),
            instance_ref: "test-instance".into(),
            cwd: child.folder.clone(),
            reads: OnceLock::from(reads),
        });
    let job = app
        .start_run(
            "hand-out".into(),
            include_str!("../../../workflows/hand-out.ts").into(),
            json!({}),
        )
        .unwrap();
    // Drive to the first send, then advance only the receipt clock. This makes
    // the first read happen after the deadline without sleeping for 30 seconds.
    tokio::time::timeout(Duration::from_secs(5), async {
        while child.sent.lock().unwrap().is_empty() {
            app.tick();
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("hand-out should deliver");
    app.jobs
        .update(&job.id, |job| {
            let dispatch = job.result.as_mut().unwrap()["dispatch"]
                .as_object_mut()
                .unwrap();
            let ask = dispatch
                .values_mut()
                .find(|ask| ask["awaiting_receipt"] == true)
                .unwrap();
            ask["dispatched_at"] = json!(unix_ms() - 3_600_000);
        })
        .unwrap();

    let done = terminal_with_ticks(&app, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(child.sent.lock().unwrap().len(), 1);
    assert_eq!(child.wakes.load(Ordering::SeqCst), 0);
    assert_eq!(
        child.receipts.load(Ordering::SeqCst),
        2,
        "receipt polling ended when the prompt was found"
    );
    let context = mailbox::Context::now("test".into()).unwrap();
    let inbox = mailbox::call(
        &child.store,
        "mailbox_read",
        json!({"topic":"p","me":"filer"}),
        &context,
    )
    .unwrap();
    assert_eq!(inbox["posts"], json!([]), "{inbox}");
    let list = child.goal("goal_list", json!({"topic":"p","id":"one"}));
    assert_eq!(list["item"]["state"], "done", "{list}");
    assert_eq!(list["item"]["note"], PROOF, "{list}");
}
