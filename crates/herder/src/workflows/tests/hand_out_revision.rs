use super::*;
use crate::application::coordination::{
    channel_store::ChannelStore, goals, hand_out, mailbox, worker_models::Place,
};

struct EditedItem {
    store: ChannelStore,
    folder: String,
    creates: AtomicUsize,
    turns: Mutex<Vec<(String, String)>>,
}

impl EditedItem {
    fn goals(&self, name: &str, args: Value) -> Value {
        let context = mailbox::Context::now("test".into()).unwrap();
        goals::call(&self.store, name, args, &context, None).unwrap()
    }

    fn item(&self) -> Value {
        self.goals("goal_list", json!({"topic":"p","id":"one"}))["item"].clone()
    }
}

impl ApplicationPort for EditedItem {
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
                    let task = self.item();
                    let text = task["text"].as_str().unwrap();
                    let check = task["check"].as_str().unwrap();
                    let run = arguments["runId"].as_str().unwrap();
                    let start = hand_out::Start {
                        planner: false,
                        native_only: false,
                        topic: "p".into(),
                        id: "one".into(),
                        me: format!("herder-hands-{run}"),
                        folder: self.folder.clone(),
                        prompt: format!("one: you do this one item of the shared list \"p\".\n\n{text}\n\nDone when: {check}"),
                        brief_revision: hand_out::brief_revision(text, Some(check)),
                        route: vec![Place { instance: "test-instance".into(), model: Some("test-model".into()), members: vec![] }],
                        steps: vec![],
                        away: vec![],
                        router: None,
                        awaited: false,
                    };
                    json!({"start":[start],"held":[]})
                }
                catalog::Request::Coordination { name, arguments } => self.goals(name, arguments),
                catalog::Request::Create(catalog::Create::Named { .. }) => {
                    self.creates.fetch_add(1, Ordering::SeqCst);
                    json!({"session_ref":"holder-session","native_session_id":"holder-native","outcome":"confirmed"})
                }
                catalog::Request::Deliver(catalog::Deliver::Session {
                    session_ref,
                    message,
                    mode,
                    request_key,
                    ..
                }) => {
                    assert_eq!(session_ref, "holder-session");
                    assert!(matches!(mode, catalog::DeliveryMode::Start));
                    assert_eq!(
                        self.item()["state"],
                        "active",
                        "no stale answer closed the item"
                    );
                    let mut turns = self.turns.lock().unwrap();
                    assert!(
                        turns.iter().all(|(key, _)| key != &request_key),
                        "a turn was sent twice"
                    );
                    turns.push((request_key, message));
                    let number = turns.len();
                    // The edit lands after this prompt has reached the worker,
                    // but before its completion becomes visible to herder.
                    match number {
                        1 => {
                            self.goals(
                                "goal_set",
                                json!({"topic":"p","id":"one","me":"lead","text":"corrected text"}),
                            );
                        }
                        2 => {
                            self.goals("goal_set", json!({"topic":"p","id":"one","me":"lead","check":"corrected check"}));
                        }
                        3 => {}
                        _ => panic!("unexpected fourth turn"),
                    }
                    json!({"outcome":"confirmed","native_receipt_id":format!("turn-{number}")})
                }
                catalog::Request::Session(catalog::Session::Messages { .. }) => {
                    json!({"page":{"messages":[]}})
                }
                _ => return None,
            };
            Some(CallToolResult::structured(value))
        })
    }
}

impl WorkflowCompletionReader for EditedItem {
    fn harness(&self) -> &'static str {
        "fast-agent"
    }

    fn completion(
        &self,
        native: &str,
        last_message: Option<&str>,
    ) -> Result<Option<WorkflowCompletion>, String> {
        assert_eq!(native, "holder-native");
        let turns = self.turns.lock().unwrap();
        let number = turns.len();
        if number == 0 {
            return Ok(None);
        }
        let message_id = format!("answer-{number}");
        if last_message == Some(message_id.as_str()) {
            return Ok(None);
        }
        if number > 1 {
            assert_eq!(
                last_message,
                Some(format!("answer-{}", number - 1).as_str())
            );
        }
        let result = if number == 3 {
            "proof from the corrected text and check"
        } else {
            "stale proof"
        };
        Ok(Some(WorkflowCompletion {
            message_id,
            text: json!({"outcome":"done","result":result,"checked":"no_code"}).to_string(),
        }))
    }
}

#[tokio::test]
async fn changed_item_reaches_the_same_worker_before_its_answer_closes_it() {
    let directory = tempfile::tempdir().unwrap();
    let child = Arc::new(EditedItem {
        store: ChannelStore::new(directory.path().join("channels")),
        folder: directory.path().to_string_lossy().into_owned(),
        creates: AtomicUsize::new(0),
        turns: Mutex::new(Vec::new()),
    });
    child.goals("goal_set", json!({"topic":"p","id":"one","me":"lead","state":"open","size":"S","text":"old text","check":"old check"}));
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
    let done = terminal_with_ticks(&app, &job.id).await;
    assert_eq!(done.state, JobState::Completed, "{done:?}");
    assert_eq!(child.creates.load(Ordering::SeqCst), 1);
    let turns = child.turns.lock().unwrap();
    assert_eq!(turns.len(), 3);
    for ((_, prompt), brief) in turns.iter().zip([
        "old text\n\nDone when: old check",
        "corrected text\n\nDone when: old check",
        "corrected text\n\nDone when: corrected check",
    ]) {
        assert!(prompt.contains(brief), "{prompt}");
    }
    let item = child.item();
    assert_eq!(item["state"], "done", "{item}");
    assert_eq!(
        item["note"], "proof from the corrected text and check",
        "{item}"
    );
}
