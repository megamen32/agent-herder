// Auto-continue rides the stall watchdog tick: a finished turn that did not
// report completion is continued at once, without an interrupt.
use super::*;
use herder::{
    application::scoped_stop::{InterruptAttempt, mcp_stop::BrowserInputInterrupt},
    mcp::transport::ApplicationFuture,
};

/// What the mounted page shows after the latest input.
struct Page {
    status: Mutex<&'static str>,
    answer: Mutex<String>,
}
struct Browser {
    page: Arc<Page>,
    native: Arc<Native>,
    interrupts: AtomicUsize,
}
impl BrowserInputInterrupt for Browser {
    fn watchdog_supported(&self) -> bool {
        true
    }
    fn watchdog_observe(&self, _: &SessionAddress) -> Option<Value> {
        let key = self.native.last_key.lock().unwrap().clone()?;
        Some(serde_json::json!({"status":*self.page.status.lock().unwrap(),
            "assistant":*self.page.answer.lock().unwrap(),"input":format!("fixture-{key}")}))
    }
    fn input_message_id(&self, id: &str) -> Option<String> {
        Some(id.into())
    }
    fn interrupt_input(&self, _: &SessionAddress, _: &str) -> InterruptAttempt {
        self.interrupts.fetch_add(1, Ordering::SeqCst);
        InterruptAttempt::Interrupted
    }
}

/// Continuations that reached the delivery port: (request key, message).
/// While `refuse` is positive a continuation fails before any intent exists.
struct Recording {
    inner: Arc<dyn ApplicationPort>,
    sent: Mutex<Vec<(String, String)>>,
    refused: Mutex<Vec<String>>,
    refuse: AtomicUsize,
}
impl ApplicationPort for Recording {
    fn call<'a>(
        &'a self,
        id: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        if let catalog::Request::Deliver(catalog::Deliver::Session {
            message,
            request_key,
            ..
        }) = &request
        {
            if self
                .refuse
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |n| n.checked_sub(1))
                .is_ok()
            {
                self.refused.lock().unwrap().push(request_key.clone());
                return Box::pin(async { None });
            }
            self.sent
                .lock()
                .unwrap()
                .push((request_key.clone(), message.clone()));
        }
        self.inner.call(id, request)
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case {
    Continue,
    Stalled,
    Limit,
    Question,
    Unattributed,
    Off,
    Held,
    /// A finished session nobody watched, as after a rollout, until a new input arrives.
    Resting,
    /// The first delivery fails before any intent exists.
    Retry,
    /// The mode is switched off between that failure and the next check.
    OffAfterRefusal,
    /// The adapter takes the message and loses the acknowledgement.
    LostAck,
    /// A claude.ai chat is the parent: it is continued like any other and its
    /// callback enrollment moves to the continuation.
    CloudParent,
    /// Without a parent a person is asked about a question.
    QuestionWithoutParent,
    /// A claude.ai chat enrolled for the input hears the question instead of a person.
    CloudQuestion,
    /// A chat enrolled for another input does not: a person is asked.
    StaleCloudQuestion,
    /// Four different answers in a row keep going: a new answer is progress.
    Progress,
    /// Every delivery fails before any intent exists.
    GivesUp,
}

async fn run(case: Case) {
    let mut o = Owner::new("auto");
    o.source = Arc::new(DependencySource::new(
        o.store.authority(),
        o.instance.clone(),
        "chatgpt".into(),
        PrincipalId("alice".into()),
        Owner::grants_for(&o.instance),
        o.policy.clone(),
        o.native.clone(),
    ));
    let initial = Arc::new(
        ScopedDeliverApplication::new(
            o.store.authority(),
            o.instance.clone(),
            Owner::grants_for(&o.instance),
            o.native.clone(),
            o.native.clone(),
            "9999-12-31T23:59:59Z".into(),
        )
        .unwrap()
        .with_delivery_mode(SendMode::Start)
        .unwrap()
        .with_policy(o.policy.clone()),
    );
    initial
        .call(
            &identity(),
            catalog::Request::Deliver(catalog::Deliver::Session {
                settings: None,
                attachments: None,
                session_ref: o.session.clone(),
                message: "start".into(),
                mode: catalog::DeliveryMode::Start,
                request_key: "first".into(),
                sender: None,
                expected_turn: None,
            }),
        )
        .await;
    assert_eq!(o.native.submits.load(Ordering::SeqCst), 1);
    let parent = match case {
        Case::CloudParent => r#"{"hostId":"claude-web","harness":"claude","nativeSessionId":"session_parent"}"#,
        _ => r#"{"hostId":"node","harness":"codex","nativeSessionId":"parent"}"#,
    };
    if !matches!(
        case,
        Case::Unattributed | Case::QuestionWithoutParent | Case::CloudQuestion | Case::StaleCloudQuestion
    ) {
        // The session was created with on_complete=notify_parent for a parent.
        o.store.change(&format!(
            "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES('{}','created_by','{{\"callback_disabled\":false,\"created_by_session\":{parent},\"parent_session\":null,\"first_delivered_by_session\":null,\"created_by_label\":null}}',1,'now') ON CONFLICT(scope,setting_key) DO UPDATE SET value_json=excluded.value_json",
            serde_json::json!(["attribution", o.session.clone()]),
            parent = parent,
        ));
    }
    let o = Arc::new(o);
    let page = Arc::new(Page {
        status: Mutex::new(if case == Case::Resting { "idle" } else { "running" }),
        answer: Mutex::new(
            match case {
                Case::Question
                | Case::QuestionWithoutParent
                | Case::CloudQuestion
                | Case::StaleCloudQuestion => "Какой вариант: A или B?",
                _ => "шаг один",
            }
            .into(),
        ),
    });
    let browser = Arc::new(Browser {
        page: page.clone(),
        native: o.native.clone(),
        interrupts: AtomicUsize::new(0),
    });
    let recording = Arc::new(Recording {
        inner: initial.clone(),
        sent: Mutex::new(Vec::new()),
        refused: Mutex::new(Vec::new()),
        refuse: AtomicUsize::new(match case {
            Case::Retry | Case::OffAfterRefusal => 1,
            Case::GivesUp => 8,
            _ => 0,
        }),
    });
    if case == Case::LostAck {
        o.native.lost_ack.store(true, Ordering::SeqCst);
    }
    // The operator may switch the mode between two checks.
    let mode = Mutex::new(match case {
        Case::Off => Some("off"),
        Case::Limit | Case::Question | Case::QuestionWithoutParent | Case::StaleCloudQuestion => {
            Some("all")
        }
        _ => None,
    });
    let tick = || {
        WaitAutomationApplication::new(
            o.source.clone(),
            registry(&[&o]),
            recording.clone(),
            catalog::DeliveryMode::Start,
            Arc::new(ScopedReceiptReconciler::new(
                o.store.authority(),
                o.native.clone(),
            )),
            o.policy.clone(),
        )
        .with_stall_watchdog(browser.clone(), Some("auto"))
        .with_auto_continue(*mode.lock().unwrap(), (case == Case::Limit).then_some("2"))
    };
    let sent = || recording.sent.lock().unwrap().clone();
    let requests = || -> Vec<String> {
        let path = o.store.db.with_extension("human-requests.sqlite");
        herder::application::human_request::Store::open(&path).unwrap();
        Connection::open(path)
            .unwrap()
            .prepare("SELECT question FROM requests ORDER BY rowid")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    let due = || {
        o.store.change("UPDATE settings SET value_json=json_set(value_json,'$.due',0) WHERE setting_key='session-auto' AND scope LIKE '%\"stall\"%'")
    };
    let answer = |text: &str| *page.answer.lock().unwrap() = text.to_owned();
    let auto = || -> Value {
        let state: String = Connection::open(&o.store.db)
            .unwrap()
            .query_row(
                "SELECT value_json FROM settings WHERE scope LIKE '%stall%' AND setting_key='session-auto'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        serde_json::from_str::<Value>(&state).unwrap()["auto"].clone()
    };
    let latest = || -> String {
        Connection::open(&o.store.db)
            .unwrap()
            .query_row(
                "SELECT intent_id FROM intents WHERE target='session-auto' ORDER BY rowid DESC LIMIT 1",
                [],
                |r| r.get(0),
            )
            .unwrap()
    };
    let enrolled = || -> Vec<String> {
        let c = Connection::open(&o.store.db).unwrap();
        let mut stmt = c
            .prepare("SELECT setting_key FROM settings WHERE scope=?1 ORDER BY rowid")
            .unwrap();
        stmt.query_map([serde_json::json!(["cloud-completion", o.session.clone()]).to_string()], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    // The chat enrolls for the native receipt of the input it sent, as delivery does.
    let first: String = Connection::open(&o.store.db)
        .unwrap()
        .query_row(
            "SELECT json_extract(native_receipt,'$.native_id') FROM intents WHERE request_key='first'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    if matches!(case, Case::CloudParent | Case::CloudQuestion | Case::StaleCloudQuestion) {
        let key = if case == Case::StaleCloudQuestion { "older" } else { first.as_str() };
        o.store.change(&format!(
            "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES('{}','{key}','{{\"sender\":{web},\"turn_id\":\"{key}\",\"name\":null}}',1,'now')",
            serde_json::json!(["cloud-completion", o.session.clone()]),
            web = r#"{"hostId":"claude-web","harness":"claude","nativeSessionId":"session_parent"}"#,
        ));
    }
    if case == Case::Held {
        o.store
            .authority()
            .stop(
                &identity(),
                &Owner::grants_for(&o.instance),
                "global",
                "fixture stop",
                "now",
            )
            .unwrap();
    }
    // The watchdog sees the turn run before it finishes.
    tick().tick(&identity()).await;
    *page.status.lock().unwrap() = "idle";
    due();
    tick().tick(&identity()).await;
    let continuations = match case {
        Case::Continue | Case::Stalled | Case::Limit | Case::LostAck | Case::Progress | Case::CloudParent => 1,
        _ => 0,
    };
    assert_eq!(sent().len(), continuations, "{case:?}");
    if continuations == 1 {
        assert_eq!(sent()[0].1, "продолжай");
        assert!(sent()[0].0.starts_with("auto-continue:"), "{}", sent()[0].0);
    }
    let questions = match case {
        Case::QuestionWithoutParent | Case::StaleCloudQuestion => 1,
        _ => 0,
    };
    assert_eq!(requests().len(), questions, "{case:?}");
    if case == Case::QuestionWithoutParent {
        assert!(requests()[0].contains("Какой вариант: A или B?"), "{}", requests()[0]);
        assert_eq!(auto()["settled"], latest(), "a question settles the answer");
        assert!(auto()["note"].is_null());
    }
    // A parent is told why its child stopped instead of a person being asked.
    if matches!(case, Case::Question | Case::CloudQuestion) {
        assert_eq!(auto()["settled"], latest());
        assert!(auto()["note"].as_str().unwrap().contains("вопрос"), "{}", auto());
        // The parent's callback never appears: after the wait a person is asked once.
        due();
        tick().tick(&identity()).await;
        assert!(requests().is_empty(), "the parent still has time");
        o.store.change("UPDATE settings SET value_json=json_set(value_json,'$.auto.settled_at',0,'$.due',0) WHERE setting_key='session-auto' AND scope LIKE '%\"stall\"%'");
        tick().tick(&identity()).await;
        assert_eq!(requests().len(), 1, "{case:?}");
        assert!(requests()[0].contains("Родителю сообщить не удалось"), "{}", requests()[0]);
        due();
        tick().tick(&identity()).await;
        assert_eq!(requests().len(), 1);
    }
    if continuations == 1 {
        assert_ne!(auto()["settled"], latest(), "a continued answer is not final");
    }
    match case {
        // The next turn runs, then finishes with a completion report.
        Case::Continue => {
            assert_eq!(o.native.submits.load(Ordering::SeqCst), 2);
            *page.status.lock().unwrap() = "running";
            due();
            tick().tick(&identity()).await;
            *page.status.lock().unwrap() = "idle";
            answer("ГОТОВО: ✅ всё сделано");
            due();
            tick().tick(&identity()).await;
            assert_eq!(sent().len(), 1, "nothing follows a completion report");
            assert_eq!(auto()["settled"], latest(), "the completion report is final");
        }
        // The enrollment follows the continuation, and its final answer settles.
        Case::CloudParent => {
            assert_eq!(enrolled(), [first.clone()]);
            *page.status.lock().unwrap() = "running";
            due();
            tick().tick(&identity()).await;
            let moved = enrolled();
            assert_eq!(moved.len(), 1);
            assert_ne!(moved[0], first, "the enrollment moved to the continuation");
            *page.status.lock().unwrap() = "idle";
            answer("ГОТОВО: ✅ всё сделано");
            due();
            tick().tick(&identity()).await;
            assert_eq!(sent().len(), 1);
            assert_eq!(auto()["settled"], latest());
            assert_eq!(enrolled(), moved);
        }
        // The same answer after every «продолжай» is no progress: three, then a person decides.
        Case::Stalled => {
            for expected in [2, 3] {
                due();
                tick().tick(&identity()).await;
                assert_eq!(sent().len(), expected);
            }
            assert!(requests().is_empty());
            due();
            tick().tick(&identity()).await;
            assert_eq!(sent().len(), 3, "the parent hears it in place of a fourth continuation");
            assert_eq!(auto()["settled"], latest());
            assert!(auto()["note"].as_str().unwrap().contains("без продвижения"), "{}", auto());
            due();
            tick().tick(&identity()).await;
            assert!(requests().is_empty(), "the parent answers, not a person");
            assert_eq!(sent().len(), 3);
        }
        // Every answer is new, so only the configured limit stops it.
        Case::Limit => {
            answer("шаг два");
            due();
            tick().tick(&identity()).await;
            assert_eq!(sent().len(), 2);
            assert!(requests().is_empty());
            answer("шаг три");
            due();
            tick().tick(&identity()).await;
            assert_eq!(sent().len(), 2);
            assert!(requests().is_empty());
            assert!(auto()["note"].as_str().unwrap().contains("предел"), "{}", auto());
        }
        // The same key is sent again, and the history resumes once it is delivered.
        Case::Retry => {
            let refused = recording.refused.lock().unwrap().clone();
            assert_eq!(refused.len(), 1);
            assert!(sent().is_empty());
            due();
            tick().tick(&identity()).await;
            assert_eq!(sent().len(), 1);
            assert_eq!(sent()[0].0, refused[0]);
            due();
            tick().tick(&identity()).await;
            assert_eq!(sent().len(), 2);
            assert_ne!(sent()[1].0, refused[0]);
            assert!(requests().is_empty());
            let auto = auto();
            // The stored digest is the digest of the known answer, computed once for "шаг один".
            assert_eq!(
                auto,
                serde_json::json!({"continued": 2, "stalled": 1, "answer": "265c8a947c3ed925b187d0e20663d495a57f7c5121d95f32e2a4f38459d81e71", "asked": false, "fresh": true, "attempts": 1, "waits": 0, "order": auto["order"], "settled": null, "note": null, "settled_at": 0})
            );
        }
        // A new answer each time is progress: the fourth still continues and nobody is asked.
        Case::Progress => {
            for step in ["шаг два", "шаг три", "шаг четыре"] {
                answer(step);
                due();
                tick().tick(&identity()).await;
                assert!(requests().is_empty(), "{step}");
            }
            assert_eq!(sent().len(), 4);
            assert!(requests().is_empty());
        }
        // Eight attempts, each with a longer pause, then one question and no ninth attempt.
        Case::GivesUp => {
            for attempt in 2..=8 {
                due();
                tick().tick(&identity()).await;
                assert_eq!(recording.refused.lock().unwrap().len(), attempt);
                assert!(requests().is_empty(), "attempt {attempt}");
            }
            due();
            tick().tick(&identity()).await;
            assert_eq!(recording.refused.lock().unwrap().len(), 8);
            assert_eq!(requests().len(), 1, "{:?}", requests());
            due();
            tick().tick(&identity()).await;
            assert_eq!(requests().len(), 1);
            assert_eq!(recording.refused.lock().unwrap().len(), 8);
            assert!(sent().is_empty());
        }
        // A mode switched off in between holds the retry until it is on again.
        Case::OffAfterRefusal => {
            let refused = recording.refused.lock().unwrap().clone();
            assert_eq!(refused.len(), 1);
            *mode.lock().unwrap() = Some("off");
            due();
            tick().tick(&identity()).await;
            assert!(sent().is_empty());
            *mode.lock().unwrap() = None;
            due();
            tick().tick(&identity()).await;
            assert_eq!(sent().len(), 1);
            assert_eq!(sent()[0].0, refused[0]);
        }
        // Taken by the adapter without a receipt: a person is asked once and it is not resent.
        Case::LostAck => {
            due();
            tick().tick(&identity()).await;
            assert_eq!(sent().len(), 1);
            assert_eq!(requests().len(), 1, "{:?}", requests());
            due();
            tick().tick(&identity()).await;
            assert_eq!(requests().len(), 1);
            assert_eq!(sent().len(), 1);
        }
        // A new input that finishes between two checks is still watched.
        Case::Resting => {
            assert!(requests().is_empty());
            initial
                .call(
                    &identity(),
                    catalog::Request::Deliver(catalog::Deliver::Session {
                        settings: None,
                        attachments: None,
                        session_ref: o.session.clone(),
                        message: "next".into(),
                        mode: catalog::DeliveryMode::Start,
                        request_key: "second".into(),
                        sender: None,
                        expected_turn: None,
                    }),
                )
                .await;
            due();
            tick().tick(&identity()).await;
            assert_eq!(sent().len(), 1);
        }
        _ => {}
    }
    assert_eq!(
        o.native.submits.load(Ordering::SeqCst),
        usize::from(case == Case::Resting) + 1 + sent().len(),
        "{case:?}"
    );
    // A finished turn is never interrupted.
    assert_eq!(browser.interrupts.load(Ordering::SeqCst), 0, "{case:?}");
}

#[tokio::test]
async fn auto_continue_sends_continue_until_the_turn_reports_completion() {
    run(Case::Continue).await;
    run(Case::Stalled).await;
}

#[tokio::test]
async fn auto_continue_asks_a_person_at_the_limit_or_on_a_question() {
    run(Case::Limit).await;
    run(Case::Question).await;
    run(Case::QuestionWithoutParent).await;
    run(Case::CloudQuestion).await;
    run(Case::StaleCloudQuestion).await;
}

#[tokio::test]
async fn auto_continue_stays_out_without_notify_parent_or_when_stopped() {
    run(Case::Unattributed).await;
    run(Case::Off).await;
    run(Case::Held).await;
    run(Case::Resting).await;
    run(Case::Retry).await;
    run(Case::OffAfterRefusal).await;
    run(Case::LostAck).await;
    run(Case::CloudParent).await;
}

#[tokio::test]
async fn auto_continue_keeps_going_on_new_answers_and_gives_up_after_eight_attempts() {
    run(Case::Progress).await;
    run(Case::GivesUp).await;
}
