use super::*;

#[test]
fn create_refused_before_write_is_durable_rejected() {
    let f = Fixture::new();
    let target = address();
    let control = RefusesBeforeWrite(target.instance, AtomicUsize::new(0));
    let outcome = f
        .authority()
        .create_fresh_root(
            &identity(),
            &grants(),
            &control,
            &Issuer,
            &Generation,
            CreateRequest {
                intent_id: "rejected-create",
                task_id: "rejected-task",
                request_key: "rejected-key",
                specification: "isolated",
                now: "now",
                retain_until: "later",
            },
        )
        .unwrap();
    let db = Connection::open(&f.db).unwrap();
    let state: String = db
        .query_row(
            "SELECT state FROM intents WHERE intent_id='rejected-create'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "rejected", "create result: {outcome:?}");
    assert_eq!(
        outcome,
        CreateResult::DefinitelyNotSent {
            reason: "fixture before write".into()
        }
    );
    let diagnostic: String = db
        .query_row(
            "SELECT result_json FROM tasks WHERE task_id='rejected-task'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert!(diagnostic.contains("fixture before write"));
    drop(db);
    let same = f
        .authority()
        .create_fresh_root(
            &identity(),
            &grants(),
            &control,
            &Issuer,
            &Generation,
            CreateRequest {
                intent_id: "rejected-create",
                task_id: "rejected-task",
                request_key: "rejected-key",
                specification: "isolated",
                now: "now",
                retain_until: "later",
            },
        )
        .unwrap();
    assert_eq!(same, CreateResult::Existing);
    assert_eq!(control.1.load(Ordering::SeqCst), 1);
    let next = f
        .authority()
        .create_fresh_root(
            &identity(),
            &grants(),
            &control,
            &Issuer,
            &Generation,
            CreateRequest {
                intent_id: "new-create",
                task_id: "new-task",
                request_key: "new-key",
                specification: "isolated",
                now: "now",
                retain_until: "later",
            },
        )
        .unwrap();
    assert_eq!(
        next,
        CreateResult::DefinitelyNotSent {
            reason: "fixture before write".into()
        }
    );
    assert_eq!(control.1.load(Ordering::SeqCst), 2);
}

#[test]
fn stop_before_claim_and_between_claim_handoff_never_submits() {
    for before in [true, false] {
        let f = Fixture::new();
        create(&f);
        let a = address();
        let p = plan();
        f.prepare("i", "k", &p);
        let b = binding(&a, "i", "k");
        let control = Control {
            calls: Arc::new(AtomicUsize::new(0)),
            db: f.db.clone(),
            ready: None,
            proceed: None,
        };
        if before {
            assert_eq!(
                f.authority()
                    .stop(&identity(), &grants(), "session:issued", "manual", "t")
                    .unwrap(),
                StopDisposition::HeldBeforeHandoff
            );
        }
        let claimed = f
            .authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "t")
            .unwrap();
        if before {
            assert!(!claimed);
        } else {
            assert!(claimed);
            assert_eq!(
                f.authority()
                    .stop(&identity(), &grants(), "session:issued", "manual", "t")
                    .unwrap(),
                StopDisposition::InterruptOrReconcileRequired
            );
            assert_eq!(
                f.authority()
                    .handoff(
                        &identity(),
                        &grants(),
                        &b,
                        "scope-1",
                        p,
                        "message",
                        "t",
                        &control
                    )
                    .unwrap(),
                DurableDispatch::StoppedBeforeHandoff
            );
            let db = Connection::open(&f.db).unwrap();
            let (state, result): (String, String) = db.query_row("SELECT i.state,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE i.intent_id='i'", [], |r| Ok((r.get(0)?,r.get(1)?))).unwrap();
            assert_eq!(state, "rejected");
            assert_eq!(
                serde_json::from_str::<serde_json::Value>(&result).unwrap()["native_submit"],
                "definitely_not_sent"
            );
        }
        assert_eq!(control.calls.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn handoff_gate_blocks_stop_then_receipt_requires_interrupt_and_no_replay() {
    let f = Fixture::new();
    create(&f);
    let p = plan();
    f.prepare("i", "k", &p);
    let a = address();
    let b = binding(&a, "i", "k");
    assert!(
        f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "t")
            .unwrap()
    );
    let (ready_tx, ready_rx) = mpsc::sync_channel(0);
    let (go_tx, go_rx) = mpsc::sync_channel(0);
    let calls = Arc::new(AtomicUsize::new(0));
    let db = f.db.clone();
    let gate = f.gate.clone();
    let calls2 = calls.clone();
    let child = std::thread::spawn(move || {
        let a = address();
        let b = binding(&a, "i", "k");
        let control = Control {
            calls: calls2,
            db: db.clone(),
            ready: Some(ready_tx),
            proceed: Some(std::sync::Mutex::new(go_rx)),
        };
        ScopedAuthority::new(db, gate, "authority-1".into())
            .unwrap()
            .handoff(
                &identity(),
                &grants(),
                &b,
                "scope-1",
                plan(),
                "message",
                "t",
                &control,
            )
            .unwrap()
    });
    ready_rx.recv().unwrap();
    let stop_authority = f.authority();
    let stopper = std::thread::spawn(move || {
        stop_authority.stop(&identity(), &grants(), "session:issued", "manual", "t")
    });
    go_tx.send(()).unwrap();
    assert!(matches!(
        child.join().unwrap(),
        DurableDispatch::Admitted(_)
    ));
    assert_eq!(
        stopper.join().unwrap().unwrap(),
        StopDisposition::InterruptOrReconcileRequired
    );
    let control = Control {
        calls: calls.clone(),
        db: f.db.clone(),
        ready: None,
        proceed: None,
    };
    assert_eq!(
        f.authority()
            .handoff(
                &identity(),
                &grants(),
                &b,
                "scope-1",
                plan(),
                "message",
                "t",
                &control
            )
            .unwrap(),
        DurableDispatch::NotClaimed
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn scoped_stop_child() {
    use std::io::Write;
    let Some(db) = std::env::var_os("HERDER_SCOPED_TEST_DB") else {
        return;
    };
    let gate = std::path::PathBuf::from(std::env::var_os("HERDER_SCOPED_TEST_GATE").unwrap());
    use std::os::unix::fs::MetadataExt;
    let meta = std::fs::metadata(&gate).unwrap();
    // The canonical gate is not held across the native handoff: an unrelated
    // session must not wait for a slow adapter. The durable dispatch state is
    // what tells the stop that a submission may already be in flight.
    let guard = acquire_pinned(&gate, meta.dev(), meta.ino())
        .expect("the in-flight handoff must not hold the canonical gate");
    drop(guard);
    let authority = ScopedAuthority::new(db.into(), gate, "authority-1".into()).unwrap();
    println!("CHILD_BUSY");
    std::io::stdout().flush().unwrap();
    assert_eq!(
        authority
            .stop(&identity(), &grants(), "session:issued", "manual", "t")
            .unwrap(),
        StopDisposition::InterruptOrReconcileRequired
    );
    println!("CHILD_STOPPED");
    std::io::stdout().flush().unwrap();
}

#[test]
fn separate_process_stop_sees_the_in_flight_handoff() {
    use std::{
        io::{BufRead, BufReader},
        process::{Command, Stdio},
    };
    let f = Fixture::new();
    create(&f);
    let p = plan();
    f.prepare("i", "k", &p);
    let a = address();
    let b = binding(&a, "i", "k");
    assert!(
        f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "t")
            .unwrap()
    );
    let (ready_tx, ready_rx) = mpsc::sync_channel(0);
    let (go_tx, go_rx) = mpsc::sync_channel(0);
    let calls = Arc::new(AtomicUsize::new(0));
    let db = f.db.clone();
    let gate = f.gate.clone();
    let calls2 = calls.clone();
    let handoff = std::thread::spawn(move || {
        let a = address();
        let b = binding(&a, "i", "k");
        let control = Control {
            calls: calls2,
            db: db.clone(),
            ready: Some(ready_tx),
            proceed: Some(std::sync::Mutex::new(go_rx)),
        };
        ScopedAuthority::new(db, gate, "authority-1".into())
            .unwrap()
            .handoff(
                &identity(),
                &grants(),
                &b,
                "scope-1",
                plan(),
                "message",
                "t",
                &control,
            )
            .unwrap()
    });
    ready_rx.recv().unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "handoff_stop::scoped_stop_child", "--nocapture"])
        .env("HERDER_SCOPED_TEST_DB", &f.db)
        .env("HERDER_SCOPED_TEST_GATE", &f.gate)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap();
    let mut stdout = BufReader::new(child.stdout.take().unwrap());
    let signal = |stdout: &mut BufReader<std::process::ChildStdout>, expected: &str| {
        let mut line = String::new();
        loop {
            line.clear();
            assert_ne!(stdout.read_line(&mut line).unwrap(), 0);
            if line.trim() == expected {
                break;
            }
        }
    };
    signal(&mut stdout, "CHILD_BUSY");
    go_tx.send(()).unwrap();
    assert!(matches!(
        handoff.join().unwrap(),
        DurableDispatch::Admitted(_)
    ));
    signal(&mut stdout, "CHILD_STOPPED");
    assert!(child.wait().unwrap().success());
    let c = Connection::open(&f.db).unwrap();
    let held: i64=c.query_row("SELECT count(*) FROM humanstop_holds WHERE scope_ref='session:issued' AND released_at IS NULL",[],|r|r.get(0)).unwrap();
    assert_eq!(held, 1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn rust_owner_stop_selects_confirmed_receipt_and_deduplicates_interrupt() {
    use herder::application::scoped_stop::mcp_stop::ScopedStopApplication;

    let f = Fixture::new();
    create(&f);
    let p = plan();
    f.prepare("i", "k", &p);
    let a = address();
    let b = binding(&a, "i", "k");
    let calls = Arc::new(AtomicUsize::new(0));
    let handoff = Control {
        calls,
        db: f.db.clone(),
        ready: None,
        proceed: None,
    };
    assert!(
        f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "t")
            .unwrap()
    );
    assert!(matches!(
        f.authority()
            .handoff(
                &identity(),
                &grants(),
                &b,
                "scope-1",
                p,
                "message",
                "t",
                &handoff
            )
            .unwrap(),
        DurableDispatch::Admitted(_)
    ));

    let interrupt = Arc::new(Interrupt {
        calls: AtomicUsize::new(0),
        lost: false,
    });
    let mut stop_grants = grants();
    stop_grants.push(Grant {
        principal: PrincipalId("alice".into()),
        resource: PrivateResource::Session(SessionRef("issued".into())),
        action: Action::Read,
    });
    let app = ScopedStopApplication::new_with_interrupt(
        f.authority(),
        a.instance,
        stop_grants,
        interrupt.clone(),
    );
    let request = || {
        catalog::Request::Stop(catalog::Stop::Stop {
            session_ref: "issued".into(),
            request_key: "stop-key".into(),
            expected_delivery_key: None,
        })
    };
    // A workflow stop with an unknown exact delivery must not fall back
    // to the most recent receipt in the same session.
    let mismatched = app
        .call(
            &identity(),
            catalog::Request::Stop(catalog::Stop::Stop {
                session_ref: "issued".into(),
                request_key: "workflow-stop".into(),
                expected_delivery_key: Some("not-the-owned-delivery".into()),
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        mismatched.structured_content.as_ref().unwrap()["native_interrupt"],
        "required_or_reconcile"
    );
    assert_eq!(interrupt.calls.load(Ordering::SeqCst), 0);
    let first = app
        .call(
            &identity(),
            catalog::Request::Stop(catalog::Stop::Stop {
                session_ref: "issued".into(),
                request_key: "workflow-stop".into(),
                expected_delivery_key: Some("k".into()),
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        first.structured_content.as_ref().unwrap()["native_interrupt"],
        "acknowledged"
    );
    assert_eq!(interrupt.calls.load(Ordering::SeqCst), 1);
    let calls_after_first = interrupt.calls.load(Ordering::SeqCst);
    let second = app.call(&identity(), request()).await.unwrap();
    assert_eq!(
        second.structured_content.as_ref().unwrap()["native_interrupt"],
        "acknowledged"
    );
    assert_eq!(interrupt.calls.load(Ordering::SeqCst), calls_after_first);
}

/// A workflow gives up an expired ask and its stop reaches the owner late: the
/// chat already works on the next delivery, which must keep running unheld.
#[tokio::test]
async fn late_stop_of_an_older_delivery_leaves_the_newer_one_alone() {
    use herder::application::scoped_stop::mcp_stop::ScopedStopApplication;

    struct Turn(&'static str);
    impl BoundedNativeHandoff for Turn {
        fn submit_bounded(&self, p: DispatchPlan, _: &str, _: &RequestKey) -> Result<Admission, SubmitError> {
            if self.0.is_empty() {
                return Err(SubmitError::DefinitelyNotSent { reason: "refused".into() });
            }
            Ok(Admission::from(NativeReceipt { target: p.target, native_id: self.0.into() }))
        }
    }

    let f = Fixture::new();
    create(&f);
    let a = address();
    let deliver = |intent: &'static str, key: &'static str, turn: &'static str| {
        let p = plan();
        f.prepare(intent, key, &p);
        let b = binding(&a, intent, key);
        assert!(f.authority().claim(&identity(), &grants(), &b, "scope-1", &p, "message", "t").unwrap());
        let sent = f.authority().handoff(&identity(), &grants(), &b, "scope-1", p, "message", "t", &Turn(turn));
        assert_eq!(matches!(sent, Ok(DurableDispatch::Admitted(_))), !turn.is_empty());
    };
    let interrupt = Arc::new(Interrupt { calls: AtomicUsize::new(0), lost: false });
    let mut stop_grants = grants();
    stop_grants.push(Grant {
        principal: PrincipalId("alice".into()),
        resource: PrivateResource::Session(SessionRef("issued".into())),
        action: Action::Read,
    });
    let app = ScopedStopApplication::new_with_interrupt(f.authority(), a.instance.clone(), stop_grants, interrupt.clone());
    let stop = async |key: &str| {
        let request = catalog::Request::Stop(catalog::Stop::Stop {
            session_ref: "issued".into(),
            request_key: format!("stop-{key}"),
            expected_delivery_key: Some(key.into()),
        });
        app.call(&identity(), request).await.unwrap().structured_content.unwrap()["native_interrupt"].clone()
    };
    let held = || {
        Connection::open(&f.db).unwrap()
            .query_row("SELECT count(*) FROM humanstop_holds WHERE scope_ref='session:issued' AND released_at IS NULL", [], |r| r.get::<_, i64>(0))
            .unwrap()
    };

    deliver("i", "old", "turn-0");
    deliver("i2", "new", "turn-1");
    assert_eq!(stop("old").await, "required_or_reconcile");
    assert_eq!((held(), interrupt.calls.load(Ordering::SeqCst)), (0, 0));

    // Nothing came after a refused delivery: its stop still holds the session.
    deliver("i3", "refused", "");
    assert_eq!(stop("refused").await, "required_or_reconcile");
    assert_eq!((held(), interrupt.calls.load(Ordering::SeqCst)), (1, 0));

    // The stop of the current delivery works as before.
    assert_eq!(stop("new").await, "acknowledged");
    assert_eq!((held(), interrupt.calls.load(Ordering::SeqCst)), (1, 1));
}

#[test]
fn lost_handoff_is_unknown_and_never_replayed() {
    let f = Fixture::new();
    create(&f);
    let p = plan();
    f.prepare("i", "k", &p);
    let a = address();
    let b = binding(&a, "i", "k");
    let calls = Arc::new(AtomicUsize::new(0));
    let control = Lost {
        calls: calls.clone(),
    };
    assert!(
        f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "t")
            .unwrap()
    );
    assert_eq!(
        f.authority()
            .handoff(
                &identity(),
                &grants(),
                &b,
                "scope-1",
                p.clone(),
                "message",
                "t",
                &control
            )
            .unwrap(),
        DurableDispatch::Unknown
    );
    assert!(
        !f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "t")
            .unwrap()
    );
    assert_eq!(
        f.authority()
            .handoff(
                &identity(),
                &grants(),
                &b,
                "scope-1",
                p.clone(),
                "message",
                "t",
                &control
            )
            .unwrap(),
        DurableDispatch::NotClaimed
    );
    f.prepare("different-intent", "new-key", &p);
    let next = binding(&a, "different-intent", "new-key");
    assert!(
        !f.authority()
            .claim(&identity(), &grants(), &next, "scope-1", &p, "message", "t")
            .unwrap()
    );
    let interrupt = Interrupt {
        calls: AtomicUsize::new(0),
        lost: false,
    };
    assert_eq!(
        f.authority()
            .stop_session_and_interrupt(&identity(), &grants(), &b, "stop", "t", &interrupt)
            .unwrap(),
        herder::application::scoped_stop::InterruptDisposition::InterruptUnknown
    );
    assert_eq!(interrupt.calls.load(Ordering::SeqCst), 0);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
