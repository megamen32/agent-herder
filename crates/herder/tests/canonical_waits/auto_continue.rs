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
    /// The page probe reports an input the watchdog cannot correlate.
    flap: AtomicBool,
    /// The page gives no snapshot at all.
    blind: AtomicBool,
}
impl BrowserInputInterrupt for Browser {
    fn watchdog_supported(&self) -> bool {
        true
    }
    fn watchdog_observe(&self, _: &SessionAddress) -> Option<Value> {
        if self.blind.load(Ordering::SeqCst) {
            return None;
        }
        let key = self.native.last_key.lock().unwrap().clone()?;
        let input = if self.flap.load(Ordering::SeqCst) {
            "flap".to_owned()
        } else {
            format!("fixture-{key}")
        };
        Some(
            serde_json::json!({"status":*self.page.status.lock().unwrap(),
            "assistant":*self.page.answer.lock().unwrap(),"input":input}),
        )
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
    /// The page probe never correlates its input; the history read settles the turn.
    Flaps,
    /// The first delivery fails before any intent exists.
    Retry,
    /// The mode is switched off between that failure and the next check.
    OffAfterRefusal,
    /// The adapter takes the message and loses the acknowledgement.
    LostAck,
    /// A person chatting from claude.ai is the parent.
    CloudParent,
    /// Four different answers in a row keep going: a new answer is progress.
    Progress,
    /// Every delivery fails before any intent exists.
    GivesUp,
    /// Another holder keeps the write gate busy for the first checks: the watchdog queues
    /// behind it with a growing wait instead of giving up each tick, and still continues.
    Starved,
    /// The turn starts and finishes between two checks: the watchdog never sees it run, but
    /// the input is newer than anything it knew at its start.
    Missed,
    /// The acknowledgement of the continuation is lost for good, then the page moves on.
    Unproven,
    /// No snapshot at all: the watchdog waits for a long enough run, then continues once with
    /// a warning instead of asking a person.
    Blind,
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
        Case::CloudParent => {
            r#"{"hostId":"claude-web","harness":"claude","nativeSessionId":"session_parent"}"#
        }
        _ => r#"{"hostId":"node","harness":"codex","nativeSessionId":"parent"}"#,
    };
    if case != Case::Unattributed {
        // The session was created with on_complete=notify_parent for a parent.
        o.store.change(&format!(
            "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES('{}','created_by','{{\"callback_disabled\":false,\"created_by_session\":{parent},\"parent_session\":null,\"first_delivered_by_session\":null,\"created_by_label\":null}}',1,'now') ON CONFLICT(scope,setting_key) DO UPDATE SET value_json=excluded.value_json",
            serde_json::json!(["attribution", o.session.clone()]),
            parent = parent,
        ));
    }
    let o = Arc::new(o);
    let page = Arc::new(Page {
        status: Mutex::new(if matches!(case, Case::Resting | Case::Missed | Case::Blind) {
            "idle"
        } else {
            "running"
        }),
        answer: Mutex::new(
            match case {
                Case::Question => "Какой вариант: A или B?",
                _ => "шаг один",
            }
            .into(),
        ),
    });
    let browser = Arc::new(Browser {
        page: page.clone(),
        native: o.native.clone(),
        interrupts: AtomicUsize::new(0),
        flap: AtomicBool::new(case == Case::Flaps),
        blind: AtomicBool::new(case == Case::Blind),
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
    if matches!(case, Case::LostAck | Case::Unproven) {
        o.native.lost_ack.store(true, Ordering::SeqCst);
    }
    // The operator may switch the mode between two checks.
    let mode = Mutex::new(match case {
        Case::Off => Some("off"),
        Case::Limit | Case::Question | Case::CloudParent => Some("all"),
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
    if matches!(case, Case::Missed | Case::Blind) {
        let watchdog = tick();
        initial
            .call(
                &identity(),
                catalog::Request::Deliver(catalog::Deliver::Session {
                    settings: None,
                    attachments: None,
                    session_ref: o.session.clone(),
                    message: "second".into(),
                    mode: catalog::DeliveryMode::Start,
                    request_key: "second".into(),
                    sender: None,
                    expected_turn: None,
                }),
            )
            .await;
        if case == Case::Blind {
            // Six checks in a row without a snapshot, but only seconds into the run: wait.
            for _ in 0..6 {
                due();
                watchdog.tick(&identity()).await;
            }
            assert!(sent().is_empty(), "too soon after the run began");
            // The run has now lasted long enough: one continuation, not a question.
            o.store.change("UPDATE settings SET value_json=json_set(value_json,'$.auto.blind_since',1) WHERE setting_key='session-auto' AND scope LIKE '%\"stall\"%'");
            due();
            watchdog.tick(&identity()).await;
            assert_eq!(sent().len(), 1, "{case:?}");
            assert_eq!(sent()[0].1, "продолжай");
            assert!(requests().is_empty(), "no question to a person");
            due();
            watchdog.tick(&identity()).await;
            assert_eq!(sent().len(), 1, "one blind continuation per run");
            return;
        }
        watchdog.tick(&identity()).await;
        assert_eq!(sent().len(), 1, "{case:?}");
        assert_eq!(sent()[0].1, "продолжай");
        return;
    }
    // The watchdog sees the turn run before it finishes.
    tick().tick(&identity()).await;
    *page.status.lock().unwrap() = "idle";
    due();
    if case == Case::Starved {
        // One watchdog, three checks while another holder keeps the gate for 900 ms: the
        // waits (150, 300, 600 ms) add up to more than the hold only when they grow.
        let (gate, writer) = o.store.authority().lock_bounded(Duration::ZERO).unwrap();
        let holder = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(900));
            drop((gate, writer));
        });
        let watchdog = tick();
        for _ in 0..3 {
            watchdog.tick(&identity()).await;
        }
        holder.join().unwrap();
    } else {
        tick().tick(&identity()).await;
    }
    let continuations = match case {
        Case::Continue | Case::Stalled | Case::Limit | Case::LostAck | Case::Progress | Case::Starved | Case::Unproven => 1,
        Case::CloudParent => 1,
        _ => 0,
    };
    assert_eq!(sent().len(), continuations, "{case:?}");
    if continuations == 1 {
        assert_eq!(sent()[0].1, "продолжай");
        assert!(sent()[0].0.starts_with("auto-continue:"), "{}", sent()[0].0);
    }
    let readiness = || -> Vec<(String, String)> {
        let c = Connection::open(&o.store.db).unwrap();
        c.prepare("SELECT setting_key, json_extract(value_json,'$.plan') FROM settings WHERE scope LIKE '%stall-readiness%'")
            .unwrap()
            .query_map([], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
    };
    if continuations == 1 && !matches!(case, Case::LostAck | Case::Unproven | Case::GivesUp) {
        // An interim turn records no readiness: the run is going on.
        assert!(readiness().is_empty(), "{case:?}");
    }
    assert!(requests().is_empty(), "{case:?}");
    if case == Case::Question {
        let rows = readiness();
        assert_eq!(rows.len(), 1, "{rows:?}");
        assert_eq!(rows[0].1, "ask");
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
            let rows = readiness();
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0].1, "stop");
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
            assert_eq!(
                sent().len(),
                3,
                "the fourth continuation would repeat a stall"
            );
            assert!(requests().is_empty());
            due();
            tick().tick(&identity()).await;
            assert!(requests().is_empty());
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
            let rows = readiness();
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0].1, "ask");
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
            let c = Connection::open(&o.store.db).unwrap();
            let state: String = c
                .query_row(
                    "SELECT value_json FROM settings WHERE scope LIKE '%stall%' AND setting_key='session-auto'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let auto = &serde_json::from_str::<Value>(&state).unwrap()["auto"];
            // The stored digest is the digest of the known answer, computed once for "шаг один".
            assert_eq!(
                auto,
                &serde_json::json!({"continued": 2, "stalled": 1, "answer": "265c8a947c3ed925b187d0e20663d495a57f7c5121d95f32e2a4f38459d81e71", "asked": false, "fresh": true, "attempts": 1, "waits": 0, "order": auto["order"], "blind_since": 0})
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
        // Eight attempts, then a warning without a ninth attempt.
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
            assert!(requests().is_empty());
            due();
            tick().tick(&identity()).await;
            assert!(requests().is_empty());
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
        // Taken by the adapter without a receipt: neither ask nor resend.
        Case::LostAck => {
            due();
            tick().tick(&identity()).await;
            assert_eq!(sent().len(), 1);
            assert!(requests().is_empty());
            due();
            tick().tick(&identity()).await;
            assert!(requests().is_empty());
            assert_eq!(sent().len(), 1);
        }
        // The acknowledgement is lost for good: the continuation stays unproven.
        Case::Unproven => {
            due();
            tick().tick(&identity()).await;
            // The lost acknowledgement never gets a receipt. Once the settling window is over the
            // watchdog goes on, binds the page to the message it shows, and the next answer is
            // continued by the ordinary path: no question to a person, one more «продолжай».
            for _ in 0..13 {
                due();
                tick().tick(&identity()).await;
            }
            answer("шаг два");
            due();
            tick().tick(&identity()).await;
            let c = Connection::open(&o.store.db).unwrap();
            let state: String = c
                .query_row(
                    "SELECT value_json FROM settings WHERE scope LIKE '%stall%' AND setting_key='session-auto'",
                    [],
                    |r| r.get(0),
                )
                .unwrap();
            let auto = &serde_json::from_str::<Value>(&state).unwrap()["auto"];
            // A new answer after the unproven continuation was continued: the page moved on.
            assert_eq!((auto["continued"].as_u64(), auto["asked"].as_bool()), (Some(2), Some(false)), "{state}");
            assert!(requests().is_empty());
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
        // A claude.ai parent gets its run continued and one readiness record.
        Case::CloudParent => {
            answer("ГОТОВО: ✅ всё сделано");
            due();
            tick().tick(&identity()).await;
            assert_eq!(sent().len(), 1, "a completion report continues nothing");
            let rows = readiness();
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0].1, "stop");
        }
        // The page probe never correlates: three misses settle the turn from
        // history, and the completion report becomes one readiness record.
        Case::Flaps => {
            *o.native.turn.lock().unwrap() = Some(NativeTurn {
                turn_id: "fixture-first".into(),
                status: herder::application::scoped_stop::wait_automation::NativeTurnStatus::Completed,
                failure: None,
                last_assistant: Some("ГОТОВО: ✅ всё сделано".into()),
            });
            due();
            tick().tick(&identity()).await;
            assert_eq!(sent().len(), 0, "nothing continues a completion report");
            let rows = readiness();
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0].1, "stop");
        }
        _ => {}
    }
    // A lost acknowledgement is resubmitted under the same key, which the adapter does not count.
    if case != Case::Unproven {
        assert_eq!(
            o.native.submits.load(Ordering::SeqCst),
            usize::from(case == Case::Resting) + 1 + sent().len(),
            "{case:?}"
        );
    }
    // A finished turn is never interrupted.
    assert_eq!(browser.interrupts.load(Ordering::SeqCst), 0, "{case:?}");
}

#[tokio::test]
async fn auto_continue_sends_continue_until_the_turn_reports_completion() {
    run(Case::Continue).await;
    run(Case::Stalled).await;
}

#[tokio::test]
async fn auto_continue_queues_behind_a_busy_gate_instead_of_missing_every_check() {
    run(Case::Starved).await;
}

#[tokio::test]
async fn auto_continue_continues_a_turn_that_finished_between_two_checks() {
    run(Case::Missed).await;
}

#[tokio::test]
async fn auto_continue_continues_once_after_a_long_run_without_a_snapshot() {
    run(Case::Blind).await;
}

#[tokio::test]
async fn auto_continue_goes_on_after_an_unproven_continuation_when_the_page_moves() {
    run(Case::Unproven).await;
}

#[tokio::test]
async fn auto_continue_continues_a_claude_ai_parents_run() {
    run(Case::CloudParent).await;
}

#[tokio::test]
async fn auto_continue_settles_a_flapping_page_probe_from_history() {
    run(Case::Flaps).await;
}

#[tokio::test]
async fn auto_continue_reports_to_parent_without_owner_gate() {
    run(Case::Limit).await;
    run(Case::Question).await;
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
}

#[tokio::test]
async fn auto_continue_keeps_going_on_new_answers_and_gives_up_after_eight_attempts() {
    run(Case::Progress).await;
    run(Case::GivesUp).await;
}
