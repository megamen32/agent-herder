use super::*;

#[test]
fn durable_dispatch_fake_control_binds_request_and_never_resends_after_restart() {
    let f = Fixture::new();
    create(&f);
    let p = plan();
    f.prepare("i", "k", &p);
    let a = address();
    let b = binding(&a, "i", "k");
    let calls = Arc::new(AtomicUsize::new(0));
    let control = Control {
        calls: calls.clone(),
        db: f.db.clone(),
        ready: None,
        proceed: None,
    };
    assert!(
        !f.authority()
            .claim(
                &identity(),
                &grants(),
                &b,
                "scope-1",
                &p,
                "different",
                "now"
            )
            .unwrap()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(
        f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "now")
            .unwrap()
    );
    assert!(matches!(
        f.authority()
            .handoff(
                &identity(),
                &grants(),
                &b,
                "scope-1",
                p.clone(),
                "message",
                "now",
                &control
            )
            .unwrap(),
        DurableDispatch::Admitted(_)
    ));
    let reopened = Writer::open_file(&f.db).unwrap();
    assert!(matches!(
        reopened.load_native_receipt(&b).unwrap(),
        herder::application::reconcile::StoredReceipt::Found(_)
    ));
    drop(reopened);
    assert!(
        !f.authority()
            .claim(
                &identity(),
                &grants(),
                &b,
                "scope-1",
                &p,
                "message",
                "retry"
            )
            .unwrap()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    f.prepare("lost", "lost-key", &p);
    let lost = binding(&a, "lost", "lost-key");
    let lost_calls = Arc::new(AtomicUsize::new(0));
    let fake = Lost {
        calls: lost_calls.clone(),
    };
    assert!(
        f.authority()
            .claim(
                &identity(),
                &grants(),
                &lost,
                "scope-1",
                &p,
                "message",
                "now"
            )
            .unwrap()
    );
    assert_eq!(
        f.authority()
            .handoff(
                &identity(),
                &grants(),
                &lost,
                "scope-1",
                p.clone(),
                "message",
                "now",
                &fake
            )
            .unwrap(),
        DurableDispatch::Unknown
    );
    let reopened = Writer::open_file(&f.db).unwrap();
    assert_eq!(
        reopened.load_native_receipt(&lost).unwrap(),
        herder::application::reconcile::StoredReceipt::Unknown
    );
    drop(reopened);
    assert!(
        !f.authority()
            .claim(
                &identity(),
                &grants(),
                &lost,
                "scope-1",
                &p,
                "message",
                "retry"
            )
            .unwrap()
    );
    assert_eq!(
        f.authority()
            .handoff(
                &identity(),
                &grants(),
                &lost,
                "scope-1",
                p,
                "message",
                "retry",
                &fake
            )
            .unwrap(),
        DurableDispatch::NotClaimed
    );
    assert_eq!(lost_calls.load(Ordering::SeqCst), 1);
}

#[test]
fn global_hold_stale_generation_and_imported_target_fail_closed() {
    let f = Fixture::new();
    create(&f);
    let p = plan();
    f.prepare("i", "k", &p);
    let a = address();
    let b = binding(&a, "i", "k");
    assert!(
        !f.authority()
            .claim(
                &identity(),
                &grants(),
                &b,
                "stale-generation",
                &p,
                "message",
                "now"
            )
            .unwrap()
    );
    let stranger = ConnectionIdentity::new(Caller::Unknown, None);
    assert_eq!(
        f.authority()
            .claim(&stranger, &grants(), &b, "scope-1", &p, "message", "now"),
        Err(GateError::Invalid)
    );
    let c = Connection::open(&f.db).unwrap();
    c.create_scalar_function(
        "herder_writer_version",
        0,
        FunctionFlags::SQLITE_UTF8,
        |_| Ok(3),
    )
    .unwrap();
    c.execute(
        "INSERT INTO session_bindings VALUES ('imported','node','isolated','old-native')",
        [],
    )
    .unwrap();
    drop(c);
    let imported = SessionAddress {
        native_session_id: "old-native".into(),
        ..a.clone()
    };
    let ib = ReceiptBinding {
        target_ref: "imported",
        address: &imported,
        ..b
    };
    let mut allowed = grants();
    allowed.push(Grant {
        principal: PrincipalId("alice".into()),
        resource: PrivateResource::Session(SessionRef("imported".into())),
        action: Action::Write,
    });
    assert!(
        f.authority()
            .resolve_session(
                &identity(),
                &allowed,
                &SessionRef("imported".into()),
                &imported.instance
            )
            .is_err()
    );
    let imported_plan = DispatchPlan {
        target: imported.clone(),
        ..p.clone()
    };
    assert!(
        !f.authority()
            .claim(
                &identity(),
                &allowed,
                &ib,
                "scope-1",
                &imported_plan,
                "message",
                "now"
            )
            .unwrap()
    );
    assert_eq!(
        f.authority()
            .stop(&identity(), &grants(), "global", "manual", "now")
            .unwrap(),
        StopDisposition::HeldBeforeHandoff
    );
    assert!(
        !f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "now")
            .unwrap()
    );
}

#[tokio::test]
async fn delivery_requires_authority_exact_instance_and_snapshot_before_fake_submit() {
    use herder::application::target::{DeliverRequest, TargetError, deliver_scoped};
    use herder::domain::adapter::SendCommand;
    let f = Fixture::new();
    create(&f);
    let ref_id = SessionRef("issued".into());
    let target = address();
    let reader = FixtureReader {
        target: target.clone(),
        reads: AtomicUsize::new(0),
        db: f.db.clone(),
    };
    let calls = Arc::new(AtomicUsize::new(0));
    let control = Control {
        calls: calls.clone(),
        db: f.db.clone(),
        ready: None,
        proceed: None,
    };
    let request = || DeliverRequest {
        session: &ref_id,
        intent_id: "i",
        task_id: "task-i",
        request_key: "k",
        message: "message",
        sender: None,
        command: SendCommand {
            mode: SendMode::Start,
        },
        now: "now",
        retain_until: "later",
    };
    assert_eq!(
        deliver_scoped(
            &f.authority(),
            &target.instance,
            &identity(),
            &[],
            &reader,
            &control,
            None,
            request()
        )
        .await,
        Err(TargetError::Unauthorized)
    );
    assert_eq!(reader.reads.load(Ordering::SeqCst), 0);
    let wrong_instance = InstanceRef {
        node: NodeRef("other".into()),
        instance_id: "isolated".into(),
    };
    assert_eq!(
        deliver_scoped(
            &f.authority(),
            &wrong_instance,
            &identity(),
            &grants(),
            &reader,
            &control,
            None,
            request()
        )
        .await,
        Err(TargetError::RegistryUnavailable)
    );
    assert_eq!(reader.reads.load(Ordering::SeqCst), 0);
    let wrong = FixtureReader {
        target: SessionAddress {
            instance: wrong_instance,
            native_session_id: target.native_session_id.clone(),
        },
        reads: AtomicUsize::new(0),
        db: f.db.clone(),
    };
    assert_eq!(
        deliver_scoped(
            &f.authority(),
            &target.instance,
            &identity(),
            &grants(),
            &wrong,
            &control,
            None,
            request()
        )
        .await,
        Err(TargetError::SnapshotMismatch)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(matches!(
        deliver_scoped(
            &f.authority(),
            &target.instance,
            &identity(),
            &grants(),
            &reader,
            &control,
            Some("different-turn"),
            request()
        )
        .await,
        Err(TargetError::Decision(_))
    ));
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let first_delivery = deliver_scoped(
        &f.authority(),
        &target.instance,
        &identity(),
        &grants(),
        &reader,
        &control,
        None,
        request(),
    )
    .await;
    assert!(
        matches!(first_delivery, Ok(DurableDispatch::Admitted(_))),
        "first delivery: {first_delivery:?}"
    );
    assert_eq!(
        deliver_scoped(
            &f.authority(),
            &target.instance,
            &identity(),
            &grants(),
            &reader,
            &control,
            None,
            request()
        )
        .await,
        Ok(DurableDispatch::NotClaimed)
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn ordered_stop_child() {
    use std::io::{BufRead, Write};
    let Some(db) = std::env::var_os("HERDER_ORDERED_STOP_DB") else {
        return;
    };
    let gate = std::env::var_os("HERDER_ORDERED_STOP_GATE").unwrap();
    println!("CHILD_READY");
    std::io::stdout().flush().unwrap();
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line).unwrap();
    assert_eq!(line.trim(), "stop");
    let authority = ScopedAuthority::new(db.into(), gate.into(), "authority-1".into()).unwrap();
    let result = authority
        .stop(&identity(), &grants(), "session:issued", "manual", "t")
        .unwrap();
    println!("CHILD_STOP:{result:?}");
    std::io::stdout().flush().unwrap();
}

#[test]
fn separate_process_stop_before_claim_and_between_claim_handoff() {
    use std::{
        io::{BufRead, BufReader, Write},
        process::{Command, Stdio},
    };
    for before in [true, false] {
        let f = Fixture::new();
        create(&f);
        let p = plan();
        f.prepare("i", "k", &p);
        let a = address();
        let b = binding(&a, "i", "k");
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "durable_dispatch::ordered_stop_child",
                "--nocapture",
            ])
            .env("HERDER_ORDERED_STOP_DB", &f.db)
            .env("HERDER_ORDERED_STOP_GATE", &f.gate)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let stdout = BufReader::new(child.stdout.take().unwrap());
        let (tx, rx) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in stdout.lines() {
                if tx.send(line).is_err() { break; }
            }
        });
        let expect = |child: &mut std::process::Child, expected: &str| {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            loop {
                match rx.recv_timeout(deadline.saturating_duration_since(std::time::Instant::now())) {
                    Ok(Ok(line)) if line.contains(expected) => break,
                    Ok(Ok(_)) => continue,
                    failure => {
                        let _ = child.kill();
                        let _ = child.wait();
                        panic!("missing child signal {expected}: {failure:?}");
                    }
                }
            }
        };
        expect(&mut child, "CHILD_READY");
        if !before {
            assert!(
                f.authority()
                    .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "t")
                    .unwrap()
            );
        }
        let mut stdin = child.stdin.take().unwrap();
        writeln!(stdin, "stop").unwrap();
        stdin.flush().unwrap();
        expect(
            &mut child,
            if before {
                "CHILD_STOP:HeldBeforeHandoff"
            } else {
                "CHILD_STOP:InterruptOrReconcileRequired"
            },
        );
        assert!(child.wait().unwrap().success());
        let calls = Arc::new(AtomicUsize::new(0));
        let control = Control {
            calls: calls.clone(),
            db: f.db.clone(),
            ready: None,
            proceed: None,
        };
        if before {
            assert!(
                !f.authority()
                    .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "t")
                    .unwrap()
            );
        } else {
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
        }
        assert_eq!(calls.load(Ordering::SeqCst), 0);
    }
}

/// A dispatch claimed and then abandoned (restart, crash) blocks the session's next
/// delivery only while it is fresh; after ten minutes the next delivery goes through.
#[test]
fn an_interrupted_dispatch_blocks_the_next_delivery_only_until_it_is_stale() {
    let stamp = |age_secs: i64| {
        (chrono::Utc::now() - chrono::Duration::seconds(age_secs)).format("%Y-%m-%dT%H:%M:%SZ").to_string()
    };
    for (age_secs, next_is_prepared) in [(30, false), (9 * 60, false), (11 * 60, true), (3 * 3600, true)] {
        let f = Fixture::new();
        create(&f);
        let p = plan();
        let a = address();
        f.prepare("stuck", "stuck-key", &p);
        let stuck = binding(&a, "stuck", "stuck-key");
        assert!(
            f.authority()
                .claim(&identity(), &grants(), &stuck, "scope-1", &p, "message", &stamp(age_secs))
                .unwrap()
        );
        let next = binding(&a, "next", "next-key");
        let prepared = f
            .authority()
            .prepare_with_sender(
                &identity(), &grants(), &next, "scope-1", &p, "message", "task-next", &stamp(0), "later", None,
            )
            .unwrap();
        assert_eq!(prepared.is_some(), next_is_prepared, "claimed {age_secs}s ago");
    }
}
