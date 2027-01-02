use super::*;

/// The autopilot holds are process-wide and name the same session in every case of this file, so the
/// cases run one at a time.
static SERIAL: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// An answer that offers to go on: a plain answer ends a ChatGPT turn.
fn step(n: &str) -> String {
    format!("Шаг {n} сделан. Продолжить?")
}

pub(super) async fn run(case: Case) {
    let _serial = SERIAL.lock().await;
    let mut o = Owner::new("auto");
    o.source = Arc::new(DependencySource::new(
        o.store.authority(),
        o.instance.clone(),
        if case == Case::LoopFinished {
            "opencode"
        } else {
            "chatgpt"
        }
        .into(),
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
        status: Mutex::new(
            if matches!(case, Case::Resting | Case::Missed | Case::Blind) {
                "idle"
            } else {
                "running"
            },
        ),
        answer: Mutex::new(
            match case {
                Case::Question => "Какой вариант: A или B?".into(),
                Case::Stalled | Case::Unclear => "E2E-OK 42. Продолжить?".into(),
                Case::LoopFinished => "E2E-OK 42".into(),
                Case::RepeatedFailure => "_Ошибка_: HTTP 503".into(),
                Case::ChatGptAnswered => "IDLE-gpt-oc-r1".into(),
                _ => step("один"),
            },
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
    // A second input of the session, newer than anything the watchdog knew at its start.
    macro_rules! deliver {
        ($message:expr) => {
            initial
                .call(
                    &identity(),
                    catalog::Request::Deliver(catalog::Deliver::Session {
                        settings: None,
                        attachments: None,
                        session_ref: o.session.clone(),
                        message: $message.into(),
                        mode: catalog::DeliveryMode::Start,
                        request_key: "second".into(),
                        sender: None,
                        expected_turn: None,
                    }),
                )
                .await
        };
    }
    let auto_state = || -> Value {
        let state: String = Connection::open(&o.store.db).unwrap().query_row("SELECT value_json FROM settings WHERE scope LIKE '%stall%' AND setting_key='session-auto'", [], |r| r.get(0)).unwrap();
        serde_json::from_str::<Value>(&state).unwrap()["auto"].clone()
    };
    if case == Case::AutopilotHeld {
        herder::application::autopilot_hold::publish(vec![("held-profile".into(), vec![o.session.clone()])]);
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
    if matches!(case, Case::Missed | Case::Blind) {
        let watchdog = tick();
        deliver!("second");
        if case == Case::Blind {
            // Six checks in a row without a snapshot, but only seconds into the run: wait.
            for _ in 0..6 {
                due();
                watchdog.tick_on_wake(&identity()).await;
            }
            assert!(sent().is_empty(), "too soon after the run began");
            // The run has now lasted long enough: one continuation, not a question.
            o.store.change("UPDATE settings SET value_json=json_set(value_json,'$.auto.blind_since',1) WHERE setting_key='session-auto' AND scope LIKE '%\"stall\"%'");
            due();
            watchdog.tick_on_wake(&identity()).await;
            assert_eq!(sent().len(), 1, "{case:?}");
            assert_eq!(sent()[0].1, "продолжай");
            assert!(requests().is_empty(), "no question to a person");
            due();
            watchdog.tick_on_wake(&identity()).await;
            assert_eq!(sent().len(), 1, "one blind continuation per run");
            return;
        }
        watchdog.tick_on_wake(&identity()).await;
        assert_eq!(sent().len(), 1, "{case:?}");
        assert_eq!(sent()[0].1, "продолжай");
        return;
    }
    // The watchdog sees the turn run before it finishes.
    tick().tick_on_wake(&identity()).await;
    *page.status.lock().unwrap() = "idle";
    due();
    if case == Case::Old {
        o.store.change("UPDATE intents SET updated_at='2026-12-01T00:00:00Z'");
    }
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
            watchdog.tick_on_wake(&identity()).await;
        }
        holder.join().unwrap();
    } else {
        tick().tick_on_wake(&identity()).await;
    }
    let continuations = match case {
        Case::Continue
        | Case::Stalled
        | Case::RepeatedFailure
        | Case::Unclear
        | Case::Limit
        | Case::LostAck
        | Case::Progress
        | Case::Starved
        | Case::Unproven => 1,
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
        // Nothing is sent into it; its parent hears the answer it ended with.
        Case::Old => assert_eq!(readiness().iter().map(|row| row.1.as_str()).collect::<Vec<_>>(), ["stop"]),
        // The next turn runs, then finishes with a completion report.
        Case::Continue => {
            assert_eq!(o.native.submits.load(Ordering::SeqCst), 2);
            *page.status.lock().unwrap() = "running";
            due();
            tick().tick_on_wake(&identity()).await;
            *page.status.lock().unwrap() = "idle";
            answer("ГОТОВО: ✅ всё сделано");
            due();
            tick().tick_on_wake(&identity()).await;
            assert_eq!(sent().len(), 1, "nothing follows a completion report");
            let rows = readiness();
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0].1, "stop");
        }
        // The same answer after «продолжай» is no progress: on ChatGPT the parent is asked at once, even
        // across another tick, and nothing more is sent.
        Case::Stalled => {
            for _ in 0..2 {
                due();
                tick().tick_on_wake(&identity()).await;
                assert_eq!(sent().len(), 1);
                let rows = readiness();
                assert_eq!(rows.len(), 1);
                assert_eq!(rows[0].1, "ask");
            }
            assert!(requests().is_empty());
        }
        // A normal answer ends the turn: one readiness record with that answer, and no «продолжай».
        Case::ChatGptAnswered => {
            for _ in 0..2 {
                let rows: Vec<(String, String)> = Connection::open(&o.store.db)
                    .unwrap()
                    .prepare("SELECT json_extract(value_json,'$.plan'), json_extract(value_json,'$.detail') FROM settings WHERE scope LIKE '%stall-readiness%'")
                    .unwrap()
                    .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                    .unwrap()
                    .collect::<Result<_, _>>()
                    .unwrap();
                assert_eq!(rows, vec![("stop".to_owned(), "IDLE-gpt-oc-r1".to_owned())]);
                assert!(sent().is_empty(), "a normal answer is not continued");
                due();
                tick().tick_on_wake(&identity()).await;
            }
            assert!(requests().is_empty());
        }
        // No «продолжай»: the parent hears the answer as soon as the turn is idle.
        Case::LoopFinished => {
            let rows: Vec<(String, String)> = Connection::open(&o.store.db)
                .unwrap()
                .prepare("SELECT json_extract(value_json,'$.plan'), json_extract(value_json,'$.detail') FROM settings WHERE scope LIKE '%stall-readiness%'")
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(rows, vec![("stop".to_owned(), "E2E-OK 42".to_owned())]);
            // A later look at the same input never replaces the settled result.
            answer("Что именно продолжить?");
            due();
            tick().tick_on_wake(&identity()).await;
            assert!(sent().is_empty(), "nothing follows a finished answer");
            let detail: String = Connection::open(&o.store.db)
                .unwrap()
                .query_row("SELECT json_extract(value_json,'$.detail') FROM settings WHERE scope LIKE '%stall-readiness%'", [], |row| row.get(0))
                .unwrap();
            assert_eq!(detail, "E2E-OK 42");
        }
        // «Что именно продолжить?» after a finished answer: the run is complete, and the parent
        // reads the answer that finished it, not a question about the continuation.
        Case::Unclear => {
            answer("Что именно продолжить?");
            due();
            tick().tick_on_wake(&identity()).await;
            assert_eq!(sent().len(), 1, "nothing follows");
            let rows: Vec<(String, String)> = Connection::open(&o.store.db)
                .unwrap()
                .prepare("SELECT json_extract(value_json,'$.plan'), json_extract(value_json,'$.detail') FROM settings WHERE scope LIKE '%stall-readiness%'")
                .unwrap()
                .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
                .unwrap()
                .collect::<Result<_, _>>()
                .unwrap();
            assert_eq!(rows, vec![("stop".to_owned(), "E2E-OK 42. Продолжить?".to_owned())]);
            assert!(requests().is_empty(), "no question to a person");
        }
        // The autopilot holds the session: nothing is sent, and no question reaches a person.
        Case::AutopilotHeld | Case::AutopilotRestarted => {
            assert!(sent().is_empty(), "held session was continued");
            assert!(requests().is_empty());
        }
        // The same failure again is no progress: on ChatGPT one «продолжай», then the parent is asked.
        Case::RepeatedFailure => {
            due();
            tick().tick_on_wake(&identity()).await;
            assert_eq!(sent().len(), 1);
            assert_eq!(readiness()[0].1, "ask");
        }
        // Every answer is new, so only the configured limit stops it.
        Case::Limit => {
            answer(&step("два"));
            due();
            tick().tick_on_wake(&identity()).await;
            assert_eq!(sent().len(), 2);
            assert!(requests().is_empty());
            answer(&step("три"));
            due();
            tick().tick_on_wake(&identity()).await;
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
            tick().tick_on_wake(&identity()).await;
            assert_eq!(sent().len(), 1);
            assert_eq!(sent()[0].0, refused[0]);
            answer(&step("два"));
            due();
            tick().tick_on_wake(&identity()).await;
            assert_eq!(sent().len(), 2);
            assert_ne!(sent()[1].0, refused[0]);
            assert!(requests().is_empty());
            // `sent_at` (the time of the last continuation, for the spacing of blind ones) varies with the clock.
            let auto = &{
                let mut state = auto_state();
                if let Some(fields) = state.as_object_mut() {
                    fields.remove("sent_at");
                }
                state
            };
            // The retry must not consume a continuation or count as a repeated answer.
            assert_eq!(
                auto,
                &serde_json::json!({"continued": 2, "stalled": 0, "answer": "ad300d07552253431d9229cf11034ab0e7ad0cf332db0b5bf76453354ab4b12f", "asked": false, "fresh": true, "attempts": 1, "waits": 0, "order": auto["order"], "blind_since": 0, "finished": step("два")})
            );
        }
        // A new answer each time is progress: the fourth still continues and nobody is asked.
        Case::Progress => {
            for n in ["два", "три", "четыре"] {
                let step = step(n);
                answer(&step);
                due();
                tick().tick_on_wake(&identity()).await;
                assert!(requests().is_empty(), "{step}");
            }
            assert_eq!(sent().len(), 4);
            assert!(requests().is_empty());
        }
        // Eight attempts, then a warning without a ninth attempt.
        Case::GivesUp => {
            for attempt in 2..=8 {
                due();
                tick().tick_on_wake(&identity()).await;
                assert_eq!(recording.refused.lock().unwrap().len(), attempt);
                assert!(requests().is_empty(), "attempt {attempt}");
            }
            due();
            tick().tick_on_wake(&identity()).await;
            assert_eq!(recording.refused.lock().unwrap().len(), 8);
            assert!(requests().is_empty());
            due();
            tick().tick_on_wake(&identity()).await;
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
            tick().tick_on_wake(&identity()).await;
            assert!(sent().is_empty());
            *mode.lock().unwrap() = None;
            due();
            tick().tick_on_wake(&identity()).await;
            assert_eq!(sent().len(), 1);
            assert_eq!(sent()[0].0, refused[0]);
        }
        // Taken by the adapter without a receipt: neither ask nor resend.
        Case::LostAck => {
            due();
            tick().tick_on_wake(&identity()).await;
            assert_eq!(sent().len(), 1);
            assert!(requests().is_empty());
            due();
            tick().tick_on_wake(&identity()).await;
            assert!(requests().is_empty());
            assert_eq!(sent().len(), 1);
        }
        // The acknowledgement is lost for good: the continuation stays unproven.
        Case::Unproven => {
            due();
            tick().tick_on_wake(&identity()).await;
            // The lost acknowledgement never gets a receipt. Once the settling window is over the
            // watchdog goes on, binds the page to the message it shows, and the next answer is
            // continued by the ordinary path: no question to a person, one more «продолжай».
            // Until delivery is proven, the unchanged page is not a second answer.
            for _ in 0..4 {
                // An unknown send older than the settling window no longer blocks the session.
                o.store.change(
                    "UPDATE intents SET updated_at='2000-01-01T00:00:00Z' WHERE state='unknown'",
                );
                due();
                tick().tick_on_wake(&identity()).await;
            }
            assert!(readiness().is_empty());
            answer(&step("два"));
            due();
            tick().tick_on_wake(&identity()).await;
            let auto = &auto_state();
            // The unproven continuation is let go and nobody is asked, however the page moves on.
            assert!(
                auto["continued"].as_u64() >= Some(1) && auto["asked"] == false,
                "{auto}"
            );
            assert!(requests().is_empty());
            assert!(Connection::open(&o.store.db).unwrap().query_row("SELECT COUNT(*) FROM intents WHERE state='rejected' AND request_key LIKE 'auto-continue:%'", [], |r| r.get::<_, i64>(0)).unwrap() >= 1);
        }
        // A new input that finishes between two checks is still watched.
        Case::Resting => {
            assert!(requests().is_empty());
            deliver!("next");
            due();
            tick().tick_on_wake(&identity()).await;
            assert_eq!(sent().len(), 1);
        }
        // A claude.ai parent gets its run continued and one readiness record.
        Case::CloudParent => {
            answer("ГОТОВО: ✅ всё сделано");
            due();
            tick().tick_on_wake(&identity()).await;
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
                status:
                    herder::application::scoped_stop::wait_automation::NativeTurnStatus::Completed,
                failure: None,
                last_assistant: Some("ГОТОВО: ✅ всё сделано".into()),
            });
            due();
            tick().tick_on_wake(&identity()).await;
            assert_eq!(sent().len(), 0, "nothing continues a completion report");
            let rows = readiness();
            assert_eq!(rows.len(), 1, "{rows:?}");
            assert_eq!(rows[0].1, "stop");
        }
        _ => {}
    }
    let submits = o.native.submits.load(Ordering::SeqCst);
    assert!(
        case == Case::Unproven || submits == usize::from(case == Case::Resting) + 1 + sent().len(),
        "{case:?}"
    );
    // A finished turn is never interrupted.
    if case == Case::AutopilotHeld {
        herder::application::autopilot_hold::publish(vec![]);
    }
    assert_eq!(browser.interrupts.load(Ordering::SeqCst), 0, "{case:?}");
}
