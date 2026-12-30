use super::*;

#[tokio::test]
async fn current_delivery_keeps_the_exact_native_busy_turn() {
    use herder::{
        application::target::{DeliverRequest, TargetError, deliver_scoped},
        domain::adapter::{
            NativeReceipt, NativeSessionReader, Observation, ReadError, SendCommand, SendMode,
            SessionActivity, SessionSnapshot,
        },
    };
    struct BusyReader(FixtureReader);
    impl NativeSessionReader for BusyReader {
        async fn snapshot(&self, address: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
            let mut snapshot = self.0.snapshot(address).await?;
            snapshot.activity = SessionActivity::Busy {
                turn_id: "native-turn".into(),
            };
            snapshot.capabilities[0].name = "deliver.current".into();
            Ok(snapshot)
        }
        async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError> {
            self.0.reconcile(receipt).await
        }
    }
    struct CurrentSender;
    impl BoundedNativeHandoff for CurrentSender {
        fn submit_bounded(
            &self,
            plan: DispatchPlan,
            _: &str,
            _: &RequestKey,
        ) -> Result<Admission, SubmitError> {
            assert_eq!(plan.mode, SendMode::Current);
            assert_eq!(plan.expected_turn.as_deref(), Some("native-turn"));
            Ok(Admission::from(NativeReceipt {
                target: plan.target,
                native_id: "receipt".into(),
            }))
        }
    }
    let fixture = Fixture::new();
    create(&fixture);
    let target = address();
    let reader = BusyReader(FixtureReader {
        target: target.clone(),
        reads: AtomicUsize::new(0),
        db: fixture.db.clone(),
    });
    let session = SessionRef("issued".into());
    let request = || DeliverRequest {
        session: &session,
        intent_id: "current-intent",
        task_id: "current-task",
        request_key: "current-key",
        message: "continue",
        sender: None,
        command: SendCommand {
            mode: SendMode::Current,
        },
        now: "now",
        retain_until: "later",
    };
    assert_eq!(
        deliver_scoped(
            &fixture.authority(),
            &target.instance,
            &identity(),
            &grants(),
            &reader,
            &CurrentSender,
            Some("older-turn"),
            request(),
        )
        .await,
        Err(TargetError::SnapshotMismatch),
    );
    let result = deliver_scoped(
        &fixture.authority(),
        &target.instance,
        &identity(),
        &grants(),
        &reader,
        &CurrentSender,
        None,
        request(),
    )
    .await;
    assert!(
        matches!(result, Ok(DurableDispatch::Admitted(_))),
        "{result:?}"
    );
}

#[test]
fn archive_is_scoped_durable_and_does_not_repeat_after_restart() {
    use serde_json::json;
    let f = Fixture::new();
    create(&f);
    let calls = AtomicUsize::new(0);
    let archive = |id: &str| {
        calls.fetch_add(1, Ordering::SeqCst);
        Ok(json!({"ok":true,"sessionId":id}))
    };
    let result = f
        .authority()
        .archive_session(
            &identity(),
            &grants(),
            &SessionRef("issued".into()),
            &address().instance,
            "cleanup-1",
            archive,
        )
        .unwrap();
    assert_eq!(result["archived"], true);
    let again = f
        .authority()
        .archive_session(
            &identity(),
            &grants(),
            &SessionRef("issued".into()),
            &address().instance,
            "cleanup-1",
            archive,
        )
        .unwrap();
    assert_eq!(result, again);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        f.authority()
            .archive_session(
                &identity(),
                &[],
                &SessionRef("issued".into()),
                &address().instance,
                "cleanup-2",
                archive
            )
            .is_err()
    );
    let mut wrong = address().instance;
    wrong.instance_id = "other".into();
    assert!(
        f.authority()
            .archive_session(
                &identity(),
                &grants(),
                &SessionRef("issued".into()),
                &wrong,
                "cleanup-2",
                archive
            )
            .is_err()
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn a_failed_archive_says_why_and_a_new_key_tries_again() {
    use serde_json::json;
    let f = Fixture::new();
    create(&f);
    let (s, i) = (SessionRef("issued".into()), address().instance);
    for (key, effect, code) in [
        ("first", "none", "archive_refused"),
        ("internal", "unknown", "archive_outcome_unknown"),
    ] {
        let failed = f
            .authority()
            .archive_session(&identity(), &grants(), &s, &i, key, |id| {
                Ok(json!({"ok":false,"sessionId":id,"effect":effect,"reason":"Cross-device link"}))
            })
            .unwrap();
        assert_eq!(
            failed,
            json!({"session_ref":"issued","code":code,"effect":effect,"reason":"Cross-device link"})
        );
        let replayed = f
            .authority()
            .archive_session(&identity(), &grants(), &s, &i, key, |_| panic!("replay"))
            .unwrap();
        assert_eq!(replayed, failed);
    }
    let second = f
        .authority()
        .archive_session(&identity(), &grants(), &s, &i, "second", |id| {
            Ok(json!({"ok":true,"sessionId":id}))
        })
        .unwrap();
    assert_eq!(second["effect"], "confirmed");
}

#[test]
fn archive_preserves_unknown_and_respects_stop() {
    use serde_json::json;
    let f = Fixture::new();
    create(&f);
    let s = SessionRef("issued".into());
    let i = address().instance;
    let unknown = f
        .authority()
        .archive_session(&identity(), &grants(), &s, &i, "unknown", |_| Err(()))
        .unwrap();
    assert_eq!(unknown["effect"], "unknown");
    assert_eq!(
        f.authority()
            .archive_session(&identity(), &grants(), &s, &i, "unknown", |_| panic!(
                "replay"
            ))
            .unwrap(),
        unknown
    );
    let stopped = Fixture::new();
    create(&stopped);
    stopped
        .authority()
        .stop(&identity(), &grants(), "global", "test", "t")
        .unwrap();
    // A stopped session can be put away; the stop stays and still refuses
    // bringing it back out.
    assert_eq!(
        stopped
            .authority()
            .archive_session(&identity(), &grants(), &s, &i, "held", |id| Ok(
                json!({"ok":true,"sessionId":id})
            ))
            .unwrap()["effect"],
        "confirmed"
    );
    assert_eq!(
        stopped
            .authority()
            .set_archived(&identity(), &grants(), &s, &i, "held-back", false, |_| panic!(
                "a stopped session is not brought back"
            ))
            .unwrap()["code"],
        "human_stop"
    );
    let parsed = herder::mcp::catalog::dispatch(
        "session",
        json!({"action":"archive","session_ref":"issued","request_key":"cleanup"}),
    )
    .unwrap();
    assert_eq!(parsed.access, herder::mcp::catalog::Access::Mutate);
}

#[test]
fn migration_quarantine_create_gate_blocks_before_native_effect() {
    let outcome = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "archive_migration::migration_quarantine_create_gate_child",
            "--nocapture",
        ])
        .env("HERDER_MIGRATION_CREATE_FIXTURE", "1")
        .env("AGENT_HERDER_MIGRATION_EPOCH", "migration-create-fixture")
        .output()
        .unwrap();
    assert!(
        outcome.status.success(),
        "stdout={} stderr={}",
        String::from_utf8_lossy(&outcome.stdout),
        String::from_utf8_lossy(&outcome.stderr)
    );
}

#[test]
fn migration_quarantine_create_gate_child() {
    if std::env::var("HERDER_MIGRATION_CREATE_FIXTURE").as_deref() != Ok("1") {
        return;
    }
    use herder::application::scoped_stop::migration_quarantine::{KEY, SCOPE, digest};
    struct CountingCreate(InstanceRef, AtomicUsize);
    impl BoundedFreshRootCreate for CountingCreate {
        fn instance(&self) -> &InstanceRef {
            &self.0
        }
        fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
            self.1.fetch_add(1, Ordering::SeqCst);
            Ok(SessionAddress {
                instance: self.0.clone(),
                native_session_id: "created-native".into(),
            })
        }
    }
    fn snapshot(f: &Fixture, hold_profile: &str, hold_native: Option<&str>, key: &str) {
        let source_sha = "a".repeat(64);
        let inventory = digest(format!("/sealed/fixture.json\0{source_sha}\n").as_bytes());
        let value = serde_json::json!({"version":1,"kind":"herder-legacy-quarantine",
            "epoch":"migration-create-fixture","authority_generation":"authority-1",
            "node_ref":"node","instance_ref":"isolated","writer_drain_sha256":"d".repeat(64),
            "inventory_sha256":inventory,"sources":[{"path":"/sealed/fixture.json","sha256":source_sha}],
            "records":[{"record_ref":"legacy-create","source_path":"/sealed/fixture.json",
                "source_sha256":source_sha,"record_sha256":"b".repeat(64),"request_keys":[key],
                "outcome":"unknown","holds":[{"node_ref":"node","instance_ref":hold_profile,
                    "native_session_id":hold_native}]}]});
        let meta = fs::metadata(&f.gate).unwrap();
        let _guard = acquire_pinned(&f.gate, meta.dev(), meta.ino()).unwrap();
        migration_fixture_connection(f).execute(
            "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES (?1,?2,?3,1,'fixture')",
            rusqlite::params![SCOPE,KEY,value.to_string()],
        ).unwrap();
    }
    fn create(f: &Fixture, control: &CountingCreate, key: &str) -> Result<CreateResult, GateError> {
        f.authority().create_fresh_root(
            &identity(),
            &grants(),
            control,
            &Issuer,
            &Generation,
            CreateRequest {
                intent_id: "migration-create",
                task_id: "migration-create-task",
                request_key: key,
                specification: "isolated",
                now: "now",
                retain_until: "later",
            },
        )
    }
    for case in ["missing", "profile", "reserved", "unaffected"] {
        let f = Fixture::new();
        let control = CountingCreate(address().instance, AtomicUsize::new(0));
        match case {
            "profile" => snapshot(&f, "isolated", None, "other-key"),
            "reserved" => snapshot(&f, "other-profile", None, "new-key"),
            "unaffected" => snapshot(&f, "other-profile", None, "other-key"),
            _ => (),
        }
        let outcome = create(&f, &control, "new-key");
        if case == "unaffected" {
            assert!(
                matches!(outcome, Ok(CreateResult::Created(_))),
                "{case}: {outcome:?}"
            );
            assert_eq!(control.1.load(Ordering::SeqCst), 1);
            // Exact recovery remains a read even after a new profile hold.
            migration_fixture_connection(&f)
                .execute(
                    "DELETE FROM settings WHERE scope=?1 AND setting_key=?2",
                    rusqlite::params![SCOPE, KEY],
                )
                .unwrap();
            snapshot(&f, "isolated", None, "new-key");
            assert_eq!(create(&f, &control, "new-key"), Ok(CreateResult::Existing));
            assert_eq!(control.1.load(Ordering::SeqCst), 1);
        } else {
            assert!(outcome.is_err(), "{case}: {outcome:?}");
            assert_eq!(control.1.load(Ordering::SeqCst), 0, "{case}");
            let count: i64 = Connection::open(&f.db)
                .unwrap()
                .query_row("SELECT COUNT(*) FROM intents", [], |r| r.get(0))
                .unwrap();
            assert_eq!(count, 0, "{case}: must refuse before fresh intent");
        }
    }
}

#[tokio::test]
async fn migration_quarantine_create_prompt_rechecks_original_key_and_recovers_receipt() {
    use herder::application::scoped_stop::{
        create_prompt::{CreatePromptOutcome, NoAdditionalGrant, create_with_prompt},
        migration_quarantine::{KEY, SCOPE, digest},
    };
    struct Create(InstanceRef, AtomicUsize);
    impl BoundedFreshRootCreate for Create {
        fn instance(&self) -> &InstanceRef {
            &self.0
        }
        fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
            self.1.fetch_add(1, Ordering::SeqCst);
            Ok(address())
        }
    }
    struct Submit(AtomicUsize);
    impl BoundedNativeHandoff for Submit {
        fn submit_bounded(
            &self,
            _: DispatchPlan,
            _: &str,
            _: &RequestKey,
        ) -> Result<Admission, SubmitError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(SubmitError::DefinitelyNotSent {
                reason: "fixture no native effect".into(),
            })
        }
    }
    for prior_prompt in [false, true] {
        let f = Fixture::new();
        let authority = f.authority();
        let create = Create(address().instance, AtomicUsize::new(0));
        let submit = Submit(AtomicUsize::new(0));
        let reader = FixtureReader {
            target: address(),
            reads: AtomicUsize::new(0),
            db: f.db.clone(),
        };
        let request = || CreateRequest {
            intent_id: "create",
            task_id: "create-task",
            request_key: "original-create-key",
            specification: "prompt",
            now: "now",
            retain_until: "later",
        };
        if prior_prompt {
            assert!(matches!(
                create_with_prompt(
                    &authority,
                    &identity(),
                    &grants(),
                    &create,
                    &Issuer,
                    &Generation,
                    &reader,
                    &submit,
                    &NoAdditionalGrant,
                    request()
                )
                .await
                .unwrap(),
                CreatePromptOutcome::DeliveryDefinitelyNotSent { .. }
            ));
        } else {
            assert!(matches!(
                authority
                    .create_fresh_root(
                        &identity(),
                        &grants(),
                        &create,
                        &Issuer,
                        &Generation,
                        request()
                    )
                    .unwrap(),
                CreateResult::Created(_)
            ));
        }
        let source_sha = "a".repeat(64);
        let snapshot = serde_json::json!({"version":1,"kind":"herder-legacy-quarantine","epoch":"test-epoch",
            "authority_generation":"authority-1","node_ref":"node","instance_ref":"isolated",
            "writer_drain_sha256":"d".repeat(64),"inventory_sha256":digest(format!("/sealed/source\0{source_sha}\n").as_bytes()),
            "sources":[{"path":"/sealed/source","sha256":source_sha}],
            "records":[{"record_ref":"legacy-original","source_path":"/sealed/source","source_sha256":source_sha,
                "record_sha256":"b".repeat(64),"request_keys":["original-create-key"],"outcome":"unknown",
                "holds":[{"node_ref":"node","instance_ref":"different-profile","native_session_id":null}]}]});
        let meta = fs::metadata(&f.gate).unwrap();
        {
            let _guard = acquire_pinned(&f.gate, meta.dev(), meta.ino()).unwrap();
            migration_fixture_connection(&f).execute(
                "INSERT INTO settings(scope,setting_key,value_json,revision,updated_at) VALUES (?1,?2,?3,1,'now')",
                rusqlite::params![SCOPE,KEY,snapshot.to_string()]).unwrap();
        }
        let outcome = create_with_prompt(
            &authority,
            &identity(),
            &grants(),
            &create,
            &Issuer,
            &Generation,
            &reader,
            &submit,
            &NoAdditionalGrant,
            request(),
        )
        .await
        .unwrap();
        if prior_prompt {
            assert!(matches!(
                outcome,
                CreatePromptOutcome::DeliveryDefinitelyNotSent { reason: Some(ref reason), .. }
                    if reason == "fixture no native effect"
            ));
            assert_eq!(submit.0.load(Ordering::SeqCst), 1);
            let task: String = Connection::open(&f.db).unwrap().query_row(
                "SELECT task_id FROM intents WHERE request_key LIKE 'create-prompt:%'", [], |r| r.get(0)).unwrap();
            let mut read_grants = grants();
            read_grants.push(Grant {
                principal: PrincipalId("alice".into()),
                resource: PrivateResource::Session(SessionRef("issued".into())),
                action: Action::Read,
            });
            authority.get_delivery_task(&identity(), &read_grants, &task).unwrap().unwrap();
            let after_poll = create_with_prompt(&authority, &identity(), &grants(), &create, &Issuer, &Generation, &reader, &submit, &NoAdditionalGrant, request()).await.unwrap();
            assert!(
                matches!(after_poll, CreatePromptOutcome::DeliveryDefinitelyNotSent { reason: Some(ref reason), .. } if reason == "fixture no native effect"),
                "a finished task keeps the reason: {after_poll:?}"
            );
            for (raw, expected) in [("private prompt", None), ("browser_before_send", Some("browser_before_send"))] {
                let diagnostic = serde_json::json!({"outcome":"rejected","native_submit":"definitely_not_sent","reason":raw});
                let meta = fs::metadata(&f.gate).unwrap();
                {
                    let _guard = acquire_pinned(&f.gate, meta.dev(), meta.ino()).unwrap();
                    migration_fixture_connection(&f).execute("UPDATE tasks SET result_json=?1 WHERE task_id IN (SELECT task_id FROM intents WHERE request_key LIKE 'create-prompt:%')", [diagnostic.to_string()]).unwrap();
                }
                let recovered = create_with_prompt(&authority, &identity(), &grants(), &create, &Issuer, &Generation, &reader, &submit, &NoAdditionalGrant, request()).await.unwrap();
                assert!(matches!(recovered, CreatePromptOutcome::DeliveryDefinitelyNotSent { reason, .. } if reason.as_deref() == expected));
                assert_eq!(submit.0.load(Ordering::SeqCst), 1);
            }
        } else {
            assert!(
                matches!(outcome, CreatePromptOutcome::StoppedBeforeHandoff { .. }),
                "{outcome:?}"
            );
            assert_eq!(submit.0.load(Ordering::SeqCst), 0);
            let diagnostic:String=Connection::open(&f.db).unwrap().query_row(
                "SELECT t.result_json FROM tasks t JOIN intents i ON i.task_id=t.task_id WHERE i.request_key LIKE 'create-prompt:%'",[],|r|r.get(0)).unwrap();
            assert!(diagnostic.contains("migration_quarantined"));
        }
        assert_eq!(create.1.load(Ordering::SeqCst), 1);
    }
}

pub(crate) fn migration_fixture_connection(f: &Fixture) -> Connection {
    let connection = Connection::open(&f.db).unwrap();
    connection
        .create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(3),
        )
        .unwrap();
    connection
}

#[test]
fn zcode_queue_resume_recovers_only_its_own_intent_and_obeys_human_stop() {
    use herder::application::scoped_stop::zcode_queue::QueueAdmission;
    let f = Fixture::new();
    create(&f);
    let authority = f.authority();
    let session = SessionRef("issued".into());
    let prepare = |key, rev, addr: &SessionAddress| {
        authority.prepare_zcode_queue(
            &identity(),
            &grants()[0],
            &session,
            addr,
            "scope-1",
            key,
            rev,
        )
    };
    let mut foreign = address();
    foreign.instance.node.0 = "other".into();
    assert!(prepare("resume", 9, &foreign).is_err());
    {
        let QueueAdmission::Pending(mut first) = prepare("resume", 9, &address()).unwrap() else {
            panic!("expected admission")
        };
        assert!(first.allow_send);
        assert_eq!(first.dispatch_epoch, None);
        first.mark_dispatch("epoch").unwrap();
    }
    assert!(prepare("resume", 10, &address()).is_err());
    let QueueAdmission::Pending(mut replay) = prepare("resume", 9, &address()).unwrap() else {
        panic!("expected reconciliation")
    };
    assert_eq!(replay.dispatch_epoch.as_deref(), Some("epoch"));
    assert!(replay.mark_dispatch("other").is_err());
    let result = serde_json::json!({"outcome":"accepted"});
    replay.finish(&result, true).unwrap();
    assert!(
        matches!(prepare("resume", 9, &address()),Ok(QueueAdmission::Stored(v)) if v == result)
    );
    authority
        .stop(&identity(), &grants(), "session:issued", "manual", "later")
        .unwrap();
    let QueueAdmission::Pending(stopped) = prepare("second", 11, &address()).unwrap() else {
        panic!("expected guarded attempt")
    };
    assert!(!stopped.allow_send);
}
