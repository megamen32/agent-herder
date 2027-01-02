use super::*;
use crate::application::coordination::{
    channel_store::ChannelStore, goals, hand_out, mailbox, worker_models::Place,
};

const ITEM: &str = "one";
const FILER: &str = "filer";
const SESSION: &str = "session:fake-opencode";
const PROOF: &str = "The original OpenCode worker checked the result.";

struct LateOpenCode {
    channels: ChannelStore,
    topic: String,
    folder: String,
    sends: Mutex<Vec<(String, Value)>>,
    receipts: AtomicUsize,
    reads_after_send: AtomicUsize,
    letters: AtomicUsize,
}

impl LateOpenCode {
    fn goal(&self, name: &str, args: Value) -> Value {
        goals::call(
            &self.channels,
            name,
            args,
            &mailbox::Context::now("test".into()).unwrap(),
            None,
        )
        .unwrap()
    }
}

impl ApplicationPort for LateOpenCode {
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
                    let item = self.goal("goal_list", json!({"topic":self.topic,"id":ITEM}));
                    let text = item["item"]["text"].as_str().unwrap();
                    let check = item["item"]["check"].as_str().unwrap();
                    let run = arguments["runId"].as_str().unwrap();
                    let start = hand_out::Start {
                        planner: false,
                        topic: self.topic.clone(),
                        id: ITEM.into(),
                        me: format!("herder-hands-{run}"),
                        folder: self.folder.clone(),
                        prompt: format!("{ITEM}: you do this one item of the shared list \"{}\".\n\n{text}\n\nDone when: {check}", self.topic),
                        brief_revision: hand_out::brief_revision(text, Some(check)),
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
                    self.letters.fetch_add(1, Ordering::SeqCst);
                    json!({})
                }
                catalog::Request::Coordination { name, arguments } => self.goal(name, arguments),
                catalog::Request::Create(catalog::Create::Named { .. }) => {
                    json!({"session_ref":SESSION,"native_session_id":"ses_fake","outcome":"confirmed"})
                }
                catalog::Request::Deliver(catalog::Deliver::Session {
                    session_ref,
                    message,
                    request_key,
                    ..
                }) => {
                    assert_eq!(session_ref, SESSION);
                    self.sends.lock().unwrap().push((request_key, json!({
                        "id":"msg_prompt","role":"user","text":message,"created":(unix_ms()+1) as f64
                    })));
                    return Some(CallToolResult::structured_error(
                        json!({"code":"outcome_unknown","effect":"unknown"}),
                    ));
                }
                catalog::Request::Deliver(catalog::Deliver::Receipt {
                    session_ref,
                    request_key,
                    reconcile,
                }) => {
                    assert_eq!(session_ref, SESSION);
                    assert!(reconcile);
                    assert_eq!(request_key, self.sends.lock().unwrap()[0].0);
                    self.receipts.fetch_add(1, Ordering::SeqCst);
                    json!({"found":false})
                }
                catalog::Request::Session(catalog::Session::Messages { session_ref, .. }) => {
                    assert_eq!(session_ref, SESSION);
                    let mut messages = vec![];
                    if let Some((_, prompt)) = self.sends.lock().unwrap().first() {
                        assert!(self.receipts.load(Ordering::SeqCst) > 0);
                        // The first read fails under load. Then the native page shows the prompt,
                        // and the answer becomes visible on the next read, newest first.
                        match self.reads_after_send.fetch_add(1, Ordering::SeqCst) {
                            0 => {
                                return Some(CallToolResult::structured_error(
                                    json!({"code":"source_unavailable"}),
                                ))
                            }
                            1 => {}
                            _ => {
                                let at = unix_ms() as f64;
                                messages.push(json!({"id":"msg_final","parent_id":"msg_prompt",
                                    "role":"assistant","phase":"stop","partial":false,
                                    "created":at,"completed":at,
                                    "text":json!({"outcome":"done","result":PROOF,"checked":"no_code"}).to_string()}));
                            }
                        }
                        messages.push(prompt.clone());
                    }
                    json!({"session_ref":SESSION,"page":{"messages":messages,"next_cursor":null,"complete":true}})
                }
                catalog::Request::Session(catalog::Session::Status { session_ref, .. }) => {
                    assert_eq!(session_ref, SESSION);
                    if self.reads_after_send.load(Ordering::SeqCst) > 2 {
                        json!({"status":"idle","complete":true,"finishedAt":unix_ms().to_string()})
                    } else {
                        json!({"status":"running"})
                    }
                }
                catalog::Request::Stop(_) => {
                    panic!("a lost receipt is not a reason to interrupt the worker")
                }
                _ => return None,
            };
            Some(CallToolResult::structured(value))
        })
    }
}

impl WorkflowCompletionReader for LateOpenCode {
    fn harness(&self) -> &str {
        "opencode"
    }

    fn completion(&self, _: &str, _: Option<&str>) -> Result<Option<WorkflowCompletion>, String> {
        panic!("this fixture has a transcript, not a native receipt")
    }
}

#[tokio::test]
async fn hand_out_keeps_the_worker_after_its_receipt_deadline() {
    let dir = tempfile::tempdir().unwrap();
    let child = Arc::new(LateOpenCode {
        channels: ChannelStore::new(dir.path().join("channels")),
        topic: format!(
            "late-receipt-{}",
            dir.path()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .to_ascii_lowercase()
        ),
        folder: dir.path().to_string_lossy().into_owned(),
        sends: Mutex::default(),
        receipts: AtomicUsize::new(0),
        reads_after_send: AtomicUsize::new(0),
        letters: AtomicUsize::new(0),
    });
    child.goal("goal_set", json!({"topic":child.topic,"id":ITEM,"me":FILER,
        "state":"open","size":"S","text":"Check this work","check":"Its own result is on the item"}));
    // Herder reports a chain's completion once, not for individual prerequisites.
    // That normal success letter is not the premature wake-up this test checks.
    child.goal(
        "goal_set",
        json!({"topic":child.topic,"id":"next","me":"next-worker",
        "state":"open","text":"Use its result","after":[ITEM]}),
    );
    let reads: Arc<dyn ApplicationPort> = child.clone();
    let app = WorkflowApplication::open(&dir.path().join("owner.db"))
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
    tokio::time::timeout(Duration::from_secs(10), async {
        while child.sends.lock().unwrap().is_empty() {
            app.tick();
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the fake worker accepted the first send");

    // Age just the receipt deadline, not the worker's wall-clock budget. No sleep
    // separates sending from that deadline, and the answer is still not visible.
    assert_eq!(child.receipts.load(Ordering::SeqCst), 0);
    app.jobs
        .update(&job.id, |job| {
            let dispatch = job.result.as_mut().unwrap()["dispatch"]
                .as_object_mut()
                .unwrap();
            let original = dispatch
                .values_mut()
                .find(|row| row["awaiting_receipt"] == true)
                .unwrap();
            original["dispatched_at"] = json!(unix_ms().saturating_sub(31_000));
        })
        .unwrap();

    let done = terminal_with_ticks(&app, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    let dispatch = done.metadata.as_ref().unwrap()["dispatch"]
        .as_object()
        .unwrap();
    let worker = dispatch
        .values()
        .find(|row| row["hand_out_item"] == json!([child.topic, ITEM]))
        .unwrap();
    assert_eq!(worker["observed_delivery"]["prompt_id"], "msg_prompt");
    assert!(
        worker["turn_id"].is_null(),
        "no native receipt was fabricated"
    );
    let item = child.goal("goal_list", json!({"topic":child.topic,"id":ITEM}));
    assert_eq!(item["item"]["state"], "done", "{item}");
    assert_eq!(item["item"]["note"], PROOF, "{item}");
    assert_eq!(child.sends.lock().unwrap().len(), 1);
    assert!(child.reads_after_send.load(Ordering::SeqCst) >= 3);
    assert_eq!(child.letters.load(Ordering::SeqCst), 0);
    let channel = child
        .channels
        .read(&child.channels.topic_path(&child.topic).unwrap())
        .unwrap();
    assert!(channel
        .posts
        .iter()
        .all(|post| !post.to.iter().any(|to| to == FILER)));
    assert!(!channel.woken.contains_key(FILER));
}
