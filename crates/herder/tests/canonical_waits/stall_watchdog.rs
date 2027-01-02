use super::*;
use sha2::{Digest, Sha256};
#[path = "../support/read_census_fixture.rs"]
mod read_census_fixture;
use herder::application::scoped_stop::{InterruptAttempt, mcp_stop::BrowserInputInterrupt};

#[derive(Clone, Copy, Debug, PartialEq)]
enum Case {
    Auto,
    Superseded,
    PriorManual,
    Wait,
    LostAck,
    LostAckDisplaced,
    Normal,
    Stop,
    UnconfirmedStop,
    NotSent,
    Reject,
    Stale,
    NoObservation,
}
struct Browser(AtomicUsize, Arc<Native>, Case);
impl BrowserInputInterrupt for Browser {
    fn watchdog_supported(&self) -> bool {
        true
    }
    fn watchdog_observe(&self, _: &SessionAddress) -> Option<Value> {
        let input = format!(
            "fixture-{}",
            self.1.last_key.lock().unwrap().as_ref().unwrap()
        );
        if self.2 == Case::NoObservation {
            return None;
        }
        let input = if self.2 == Case::Stale {
            "earlier".to_string()
        } else {
            input
        };
        Some(serde_json::json!({"status":"running","assistant":"unchanged","input":input}))
    }
    fn input_message_id(&self, id: &str) -> Option<String> {
        Some(id.into())
    }
    fn interrupt_input(&self, _: &SessionAddress, _: &str) -> InterruptAttempt {
        self.0.fetch_add(1, Ordering::SeqCst);
        match self.2 {
            Case::NotSent => InterruptAttempt::DefinitelyNotSent,
            Case::UnconfirmedStop => InterruptAttempt::OutcomeUnknown,
            _ => InterruptAttempt::Interrupted,
        }
    }
}

struct StopBeforeDelivery {
    wait: bool,
    owner: Arc<Owner>,
    inner: Arc<dyn ApplicationPort>,
    stopped: AtomicBool,
}
impl ApplicationPort for StopBeforeDelivery {
    fn call<'a>(
        &'a self,
        id: &'a ConnectionIdentity,
        req: catalog::Request,
    ) -> herder::mcp::transport::ApplicationFuture<'a> {
        Box::pin(async move {
            if self.wait {
                let app = self.owner.app(registry(&[&self.owner]));
                let timer = self.owner.timer(
                    "new-wait",
                    catalog::TimerTrigger::Delay { delay_ms: 60_000 },
                );
                reference(&call(&app, timer).await);
            } else {
                self.owner.stop_and_release();
            }
            self.stopped.store(true, Ordering::SeqCst);
            self.inner.call(id, req).await
        })
    }
}

async fn run_ticks(case: Case) {
    let stop_after_ack = matches!(case, Case::Stop | Case::Wait | Case::Superseded);
    let mut o = Owner::new("stall");
    o.source = Arc::new(DependencySource::new(
        o.store.authority(),
        o.instance.clone(),
        "chatgpt".into(),
        PrincipalId("alice".into()),
        Owner::grants_for(&o.instance),
        o.policy.clone(),
        o.native.clone(),
    ));
    let initial = ScopedDeliverApplication::new(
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
    .with_policy(o.policy.clone());
    let initial = if case == Case::LostAckDisplaced {
        // The first user input and lost automatic handoff happen in the past.
        // The next input sees the real current time, so the existing age
        // fence permits it without changing a finished dispatch in SQLite.
        let calls = AtomicUsize::new(0);
        initial.with_delivery_clock(Arc::new(move || {
            if calls.fetch_add(1, Ordering::SeqCst) < 2 {
                Ok("2000-01-01T00:00:00Z".into())
            } else {
                Ok(chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ").to_string())
            }
        }))
    } else {
        initial
    };
    let initial = Arc::new(initial);
    let result = initial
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
    assert_eq!(o.native.submits.load(Ordering::SeqCst), 1, "{result:?}");
    let o = Arc::new(o);
    let boundary = Arc::new(StopBeforeDelivery {
        wait: case == Case::Wait,
        owner: o.clone(),
        inner: initial.clone(),
        stopped: AtomicBool::new(false),
    });
    o.native
        .reject_submit
        .store(case == Case::Reject, Ordering::SeqCst);
    o.native.lost_ack.store(
        matches!(case, Case::LostAck | Case::LostAckDisplaced),
        Ordering::SeqCst,
    );
    let browser = Arc::new(Browser(AtomicUsize::new(0), o.native.clone(), case));
    let tick = || {
        let deliver: Arc<dyn ApplicationPort> = if stop_after_ack {
            boundary.clone()
        } else {
            initial.clone()
        };
        WaitAutomationApplication::new(
            o.source.clone(),
            registry(&[&o]),
            deliver,
            catalog::DeliveryMode::Start,
            Arc::new(ScopedReceiptReconciler::new(
                o.store.authority(),
                o.native.clone(),
            )),
            o.policy.clone(),
        )
        .with_stall_watchdog(
            browser.clone(),
            Some(if case == Case::Auto {
                "auto"
            } else {
                r#"[{"session_ref":"session-stall"}]"#
            }),
        )
    };
    let watcher = tick();
    if case == Case::Auto {
        let m = fs::metadata(&o.store.gate).unwrap();
        let held = acquire_pinned(&o.store.gate, m.dev(), m.ino()).unwrap();
        // Discovery reaches the session wake lock even while another owner writes.
        for _ in 0..3 {
            watcher.tick_on_wake(&identity()).await;
        }
        // The stall rule wakes even while another owner writes; the handoff
        // watcher wakes its own rule beside it, and nothing dispatches.
        let wakes: Vec<_> = fs::read_dir(o.store.root.join("automation-wakes"))
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        let digest = Sha256::digest(format!("[\"stall\",\"{}\"]", o.session));
        let stall = digest
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert!(
            wakes
                .iter()
                .any(|wake| wake.to_string_lossy().starts_with(&stall)),
            "{wakes:?}"
        );
        assert_eq!(o.native.submits.load(Ordering::SeqCst), 1);
        drop(held);
    }
    watcher.tick_on_wake(&identity()).await;
    watcher.tick_on_wake(&identity()).await;
    assert_eq!(browser.0.load(Ordering::SeqCst), 0);
    if case == Case::PriorManual {
        o.store.change("INSERT INTO humanstop_interrupts(intent_id,session_ref,native_turn_id,state,updated_at)
            SELECT intent_id,target,'earlier','not_sent','now' FROM intents WHERE request_key='first'");
    }
    for n in [1, 2, 3, 3, 3] {
        o.store.change("UPDATE settings SET value_json=json_set(value_json,'$.due',0,'$.at',1,'$.last_restart',1) WHERE setting_key='session-stall' AND scope LIKE '%\"stall\"%'");
        tick().tick_on_wake(&identity()).await;
        if case == Case::Stale {
            assert_eq!(browser.0.load(Ordering::SeqCst), 0);
            return;
        }
        if case == Case::PriorManual {
            assert_eq!(browser.0.load(Ordering::SeqCst), 0);
            if n == 2 {
                break;
            }
            continue;
        }
        if n >= 2
            && matches!(case, Case::LostAck | Case::LostAckDisplaced | Case::UnconfirmedStop)
        {
            assert_eq!(browser.0.load(Ordering::SeqCst), 1);
            let submits = match case {
                Case::LostAckDisplaced => 3,
                Case::LostAck => 2,
                _ => 1,
            };
            assert_eq!(o.native.submits.load(Ordering::SeqCst), submits, "{case:?}");
            continue; // more ticks must not retry the ambiguous effect or create a second question
        }
        assert_eq!(browser.0.load(Ordering::SeqCst), n);
        if stop_after_ack {
            assert!(boundary.stopped.load(Ordering::SeqCst));
            assert_eq!(o.native.submits.load(Ordering::SeqCst), 1);
            if case == Case::Wait {
                let c =
                    Connection::open(o.store.db.with_extension("human-requests.sqlite")).unwrap();
                assert_eq!(
                    c.query_row("SELECT count(*) FROM requests", [], |r| r
                        .get::<_, usize>(0))
                        .unwrap(),
                    0
                );
                return;
            }
            if case == Case::Superseded {
                o.native.lost_ack.store(true, Ordering::SeqCst);
                initial
                    .call(
                        &identity(),
                        catalog::Request::Deliver(catalog::Deliver::Session {
                            settings: None,
                            attachments: None,
                            session_ref: o.session.clone(),
                            message: "new".into(),
                            mode: catalog::DeliveryMode::Start,
                            request_key: "new-input".into(),
                            sender: None,
                            expected_turn: None,
                        }),
                    )
                    .await;
            }
            o.store.change("UPDATE settings SET value_json=json_set(value_json,'$.due',0) WHERE setting_key='session-stall' AND scope LIKE '%\"stall\"%'");
            tick().tick_on_wake(&identity()).await;
            assert_eq!(
                o.native.submits.load(Ordering::SeqCst),
                if case == Case::Superseded { 2 } else { 1 }
            );
            break;
        }
        if case == Case::Reject {
            break;
        }
        assert_eq!(
            o.native.submits.load(Ordering::SeqCst),
            if matches!(case, Case::NotSent | Case::UnconfirmedStop) { 1 } else { n + 1 }
        );
        if case == Case::LostAckDisplaced {
            // The delivery was recorded with the deterministic old timestamp.
            // Verify that the unknown outcome remains pending before new input.
            let evidence = Connection::open(&o.store.db).unwrap();
            let (state, phase, recorded): (String, String, String) = evidence.query_row(
                "SELECT i.state,d.phase,d.updated_at FROM intents i JOIN humanstop_dispatches d USING(intent_id)
                 WHERE i.request_key LIKE 'stall-continue:%'",
                [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            ).unwrap();
            assert_eq!((state.as_str(), phase.as_str(), recorded.as_str()),
                ("unknown", "finished", "2000-01-01T00:00:00Z"));
            drop(evidence);
            o.native.lost_ack.store(false, Ordering::SeqCst);
            let new = initial
                .call(
                    &identity(),
                    catalog::Request::Deliver(catalog::Deliver::Session {
                        settings: None,
                        attachments: None,
                        session_ref: o.session.clone(),
                        message: "new input after lost continuation ACK".into(),
                        mode: catalog::DeliveryMode::Start,
                        request_key: "new-input".into(),
                        sender: None,
                        expected_turn: None,
                    }),
                )
                .await;
            assert!(
                new.as_ref().is_some_and(|r| r.is_error != Some(true)),
                "{new:?}"
            );
        }
    }
    let c = Connection::open(o.store.db.with_extension("human-requests.sqlite")).unwrap();
    if case == Case::Reject {
        // A later independent input can proceed without resolving a question.
        o.native.reject_submit.store(false, Ordering::SeqCst);
        initial
            .call(
                &identity(),
                catalog::Request::Deliver(catalog::Deliver::Session {
                    settings: None,
                    attachments: None,
                    session_ref: o.session.clone(),
                    message: "answer".into(),
                    mode: catalog::DeliveryMode::Start,
                    request_key: "next-input".into(),
                    sender: None,
                    expected_turn: None,
                }),
            )
            .await;
        for _ in 0..2 {
            o.store.change("UPDATE settings SET value_json=json_set(value_json,'$.due',0,'$.at',1,'$.last_restart',1) WHERE setting_key='session-stall' AND scope LIKE '%\"stall\"%'");
            tick().tick_on_wake(&identity()).await;
        }
        assert_eq!(browser.0.load(Ordering::SeqCst), 2);
    }
    let asked = matches!(
        case,
        Case::Auto
            | Case::Normal
            | Case::NotSent
            | Case::LostAck
            | Case::LostAckDisplaced
            | Case::UnconfirmedStop
    );
    assert_eq!(
        c.query_row("SELECT count(*) FROM requests WHERE receipt IS NULL", [], |r| r
            .get::<_, usize>(0))
            .unwrap(),
        usize::from(asked),
        "{case:?}"
    );
}

#[tokio::test]
async fn watchdog_tick_restarts_three_times_without_an_owner_gate() {
    run_ticks(Case::Auto).await;
    run_ticks(Case::Normal).await;
}

#[tokio::test]
async fn watchdog_stop_epoch_after_ack_prevents_native_submit() {
    run_ticks(Case::Stop).await;
    run_ticks(Case::Wait).await;
    run_ticks(Case::Superseded).await;
}

#[tokio::test]
async fn watchdog_proven_unsent_retries_and_rejected_delivery_escalates() {
    for case in [
        Case::PriorManual,
        Case::Stale,
        Case::NotSent,
        Case::Reject,
        Case::LostAck,
        Case::LostAckDisplaced,
        Case::UnconfirmedStop,
    ] {
        run_ticks(case).await;
    }
}
// A finished turn continues on the same tick; the stand is shared.
#[path = "auto_continue.rs"]
mod auto_continue;

/// A browser that cannot observe the session makes the watchdog fall back to the
/// native history. That read can take tens of seconds on a large history, so it must
/// never run while the write gate is held (the 24-hour authority log shows 23 s holds).
#[tokio::test]
async fn watchdog_reads_native_history_outside_the_write_gate() {
    if read_census_fixture::parent(module_path!(), "watchdog_reads_native_history_outside_the_write_gate") { return; }
    struct CountingBrowser(Browser, Arc<AtomicUsize>);
    impl BrowserInputInterrupt for CountingBrowser {
        fn watchdog_supported(&self) -> bool { self.0.watchdog_supported() }
        fn watchdog_observe(&self, address: &SessionAddress) -> Option<Value> {
            self.1.fetch_add(1, Ordering::SeqCst);
            self.0.watchdog_observe(address)
        }
        fn input_message_id(&self, id: &str) -> Option<String> { self.0.input_message_id(id) }
        fn interrupt_input(&self, address: &SessionAddress, input: &str) -> InterruptAttempt {
            self.0.interrupt_input(address, input)
        }
    }
    let mut o = Owner::new("stall");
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
    o.native
        .must_not_hold_gates
        .lock()
        .unwrap()
        .push(o.store.gate.clone());
    let o = Arc::new(o);
    let observed = Arc::new(AtomicUsize::new(0));
    let before = o.native.history_reads.load(Ordering::SeqCst);
    let browser = Arc::new(CountingBrowser(Browser(AtomicUsize::new(0), o.native.clone(), Case::NoObservation), observed.clone()));
    let watcher = WaitAutomationApplication::new(
        o.source.clone(),
        registry(&[&o]),
        initial.clone(),
        catalog::DeliveryMode::Start,
        Arc::new(ScopedReceiptReconciler::new(
            o.store.authority(),
            o.native.clone(),
        )),
        o.policy.clone(),
    )
    .with_stall_watchdog(browser, Some(r#"[{"session_ref":"session-stall"}]"#));
    watcher.tick_on_wake(&identity()).await;
    for _ in 0..6 {
        o.store.change("UPDATE settings SET value_json=json_set(value_json,'$.due',0,'$.at',1,'$.last_restart',1) WHERE setting_key='session-stall'");
        watcher.tick_on_wake(&identity()).await;
    }
    assert!(
        o.native.history_reads.load(Ordering::SeqCst) > 0,
        "the watchdog never fell back to the native history"
    );
    let history = o.native.history_reads.load(Ordering::SeqCst) - before;
    assert!(history > 0);
    assert!(observed.load(Ordering::SeqCst) > 0);
    read_census_fixture::finish(&[("watchdog:observe", observed.load(Ordering::SeqCst)), ("watchdog:history", history)]);
}
