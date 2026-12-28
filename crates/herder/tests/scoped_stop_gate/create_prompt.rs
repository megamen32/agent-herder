use super::*;

#[tokio::test]
async fn create_prompt_composition_keeps_create_after_uncertain_delivery() {
    use herder::application::scoped_stop::create_prompt::{
        CreatePromptOutcome, create_with_prompt,
    };
    struct Create {
        instance: InstanceRef,
        calls: AtomicUsize,
    }
    impl BoundedFreshRootCreate for Create {
        fn instance(&self) -> &InstanceRef {
            &self.instance
        }
        fn create_root_bounded(&self, _: &str, spec: &str) -> Result<SessionAddress, SubmitError> {
            assert_eq!(spec, "unique prompt");
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(address())
        }
    }
    struct Submit(AtomicUsize);
    impl BoundedNativeHandoff for Submit {
        fn submit_bounded(
            &self,
            plan: DispatchPlan,
            message: &str,
            key: &RequestKey,
        ) -> Result<Admission, SubmitError> {
            assert_eq!(plan.target, address());
            assert_eq!(message, "unique prompt");
            assert!(key.0.starts_with("create-prompt:"));
            self.0.fetch_add(1, Ordering::SeqCst);
            Err(SubmitError::OutcomeUnknown {
                receipt: None,
                reason: "fixture lost response".into(),
            })
        }
    }
    let f = Fixture::new();
    let target = address();
    let create = Create {
        instance: target.instance.clone(),
        calls: AtomicUsize::new(0),
    };
    let submit = Submit(AtomicUsize::new(0));
    let reader = FixtureReader {
        target,
        reads: AtomicUsize::new(0),
        db: f.db.clone(),
    };
    let request = || CreateRequest {
        intent_id: "create",
        task_id: "create-task",
        request_key: "create-key",
        specification: "unique prompt",
        now: "now",
        retain_until: "later",
    };
    let authority = f.authority();
    let first = create_with_prompt(
        &authority,
        &identity(),
        &grants(),
        &create,
        &Issuer,
        &Generation,
        &reader,
        &submit,
        &herder::application::scoped_stop::create_prompt::NoAdditionalGrant,
        request(),
    )
    .await
    .unwrap();
    assert_eq!(
        first,
        CreatePromptOutcome::DeliveryUnknownOrBlocked {
            session: SessionRef("issued".into())
        }
    );
    let replay = create_with_prompt(
        &authority,
        &identity(),
        &grants(),
        &create,
        &Issuer,
        &Generation,
        &reader,
        &submit,
        &herder::application::scoped_stop::create_prompt::NoAdditionalGrant,
        request(),
    )
    .await
    .unwrap();
    assert_eq!(
        replay,
        CreatePromptOutcome::DeliveryUnknownOrBlocked {
            session: SessionRef("issued".into())
        }
    );
    let instance_only: Vec<_> = grants()
        .into_iter()
        .filter(
            |g| matches!(&g.resource,PrivateResource::Resource(r) if r.starts_with("instance:")),
        )
        .collect();
    let revoked = create_with_prompt(
        &authority,
        &identity(),
        &instance_only,
        &create,
        &Issuer,
        &Generation,
        &reader,
        &submit,
        &herder::application::scoped_stop::create_prompt::NoAdditionalGrant,
        request(),
    )
    .await
    .unwrap();
    assert!(
        matches!(
            revoked,
            CreatePromptOutcome::DeliveryUnknownOrBlocked { .. }
        ),
        "a prior UNKNOWN must not become no-effect after grant revocation"
    );
    assert_eq!(create.calls.load(Ordering::SeqCst), 1);
    assert_eq!(submit.0.load(Ordering::SeqCst), 1);
    let db = Connection::open(&f.db).unwrap();
    let result:(i64,i64)=db.query_row("SELECT (SELECT count(*) FROM session_bindings WHERE session_ref='issued'),(SELECT count(*) FROM intents WHERE state='unknown')",[],|r|Ok((r.get(0)?,r.get(1)?))).unwrap();
    assert_eq!(result, (1, 1));
}

#[tokio::test]
async fn create_prompt_success_and_unknown_create_are_never_replayed() {
    use herder::application::scoped_stop::create_prompt::{
        CreatePromptOutcome, create_with_prompt,
    };
    struct Create {
        instance: InstanceRef,
        calls: AtomicUsize,
        unknown: bool,
    }
    impl BoundedFreshRootCreate for Create {
        fn instance(&self) -> &InstanceRef {
            &self.instance
        }
        fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.unknown {
                Err(SubmitError::OutcomeUnknown {
                    receipt: None,
                    reason: "create reply lost".into(),
                })
            } else {
                Ok(address())
            }
        }
    }
    struct Submit(AtomicUsize);
    impl BoundedNativeHandoff for Submit {
        fn submit_bounded(
            &self,
            plan: DispatchPlan,
            message: &str,
            _: &RequestKey,
        ) -> Result<Admission, SubmitError> {
            assert_eq!(message, "prompt");
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Admission::from(NativeReceipt {
                target: plan.target,
                native_id: "turn-created".into(),
            }))
        }
    }
    for unknown in [false, true] {
        let f = Fixture::new();
        let target = address();
        let creator = Create {
            instance: target.instance.clone(),
            calls: AtomicUsize::new(0),
            unknown,
        };
        let sender = Submit(AtomicUsize::new(0));
        let reader = FixtureReader {
            target,
            reads: AtomicUsize::new(0),
            db: f.db.clone(),
        };
        let request = || CreateRequest {
            intent_id: "create",
            task_id: "task",
            request_key: "key",
            specification: "prompt",
            now: "now",
            retain_until: "later",
        };
        let authority = f.authority();
        let first = create_with_prompt(
            &authority,
            &identity(),
            &grants(),
            &creator,
            &Issuer,
            &Generation,
            &reader,
            &sender,
            &herder::application::scoped_stop::create_prompt::NoAdditionalGrant,
            request(),
        )
        .await
        .unwrap();
        if unknown {
            assert_eq!(first, CreatePromptOutcome::CreateUnknown);
        } else {
            assert!(matches!(first, CreatePromptOutcome::Admitted { .. }));
        }
        let second = create_with_prompt(
            &authority,
            &identity(),
            &grants(),
            &creator,
            &Issuer,
            &Generation,
            &reader,
            &sender,
            &herder::application::scoped_stop::create_prompt::NoAdditionalGrant,
            request(),
        )
        .await
        .unwrap();
        if unknown {
            assert_eq!(second, CreatePromptOutcome::CreateUnknown);
        } else {
            assert!(
                matches!(second,CreatePromptOutcome::Admitted{ref session,ref receipt,..} if session.0=="issued" && receipt.native_id=="turn-created"),
                "exact prior receipt must be recovered: {second:?}"
            );
        }
        assert_eq!(creator.calls.load(Ordering::SeqCst), 1);
        assert_eq!(sender.0.load(Ordering::SeqCst), if unknown { 0 } else { 1 });
    }
}

#[tokio::test]
async fn create_prompt_requires_trusted_grant_for_new_exact_session() {
    use herder::application::scoped_stop::create_prompt::{
        CreatePromptOutcome, create_with_prompt,
    };
    struct IssuerFresh;
    impl SessionRefIssuer for IssuerFresh {
        fn issue(&self) -> Result<SessionRef, RegistryUnavailable> {
            Ok(SessionRef("fresh-dynamic-ref".into()))
        }
    }
    struct Create {
        instance: InstanceRef,
        calls: AtomicUsize,
    }
    impl BoundedFreshRootCreate for Create {
        fn instance(&self) -> &InstanceRef {
            &self.instance
        }
        fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(address())
        }
    }
    struct Submit(AtomicUsize);
    impl BoundedNativeHandoff for Submit {
        fn submit_bounded(
            &self,
            plan: DispatchPlan,
            _: &str,
            _: &RequestKey,
        ) -> Result<Admission, SubmitError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Admission::from(NativeReceipt {
                target: plan.target,
                native_id: "turn".into(),
            }))
        }
    }
    let f = Fixture::new();
    let target = address();
    let creator = Create {
        instance: target.instance.clone(),
        calls: AtomicUsize::new(0),
    };
    let reader = FixtureReader {
        target,
        reads: AtomicUsize::new(0),
        db: f.db.clone(),
    };
    let submit = Submit(AtomicUsize::new(0));
    let only_instance: Vec<_> = grants()
        .into_iter()
        .filter(
            |g| matches!(&g.resource,PrivateResource::Resource(r) if r.starts_with("instance:")),
        )
        .collect();
    let request = || CreateRequest {
        intent_id: "new-create",
        task_id: "new-task",
        request_key: "new-key",
        specification: "prompt",
        now: "now",
        retain_until: "later",
    };
    struct Policy(std::sync::atomic::AtomicBool);
    impl herder::application::scoped_stop::create_prompt::FreshSessionGrantPolicy for Policy {
        fn session_write_grant(
            &self,
            principal: &PrincipalId,
            instance: &InstanceRef,
            session: &SessionRef,
        ) -> Result<Option<Grant>, ()> {
            assert_eq!(*instance, address().instance);
            assert_eq!(session.0, "fresh-dynamic-ref");
            Ok(Some(Grant {
                principal: principal.clone(),
                resource: PrivateResource::Session(if self.0.load(Ordering::SeqCst) {
                    session.clone()
                } else {
                    SessionRef("unrelated-session".into())
                }),
                action: Action::Write,
            }))
        }
    }
    let policy = Policy(std::sync::atomic::AtomicBool::new(false));
    let outcome = create_with_prompt(
        &f.authority(),
        &identity(),
        &only_instance,
        &creator,
        &IssuerFresh,
        &Generation,
        &reader,
        &submit,
        &policy,
        request(),
    )
    .await
    .unwrap();
    match outcome {
        CreatePromptOutcome::DeliveryNotSent {
            session,
            diagnostic,
        } => {
            assert_eq!(session, SessionRef("fresh-dynamic-ref".into()));
            assert_eq!(diagnostic.code, "session_write_grant_required");
            assert_eq!(diagnostic.effect, herder::error::Effect::None);
            assert_eq!(diagnostic.retry, herder::error::Retry::SafeSameKey);
            assert!(diagnostic.expected.unwrap()[0].contains("trusted policy"));
        }
        other => panic!("expected safe policy diagnostic, got {other:?}"),
    }
    assert_eq!(creator.calls.load(Ordering::SeqCst), 1);
    assert_eq!(submit.0.load(Ordering::SeqCst), 0);
    policy.0.store(true, Ordering::SeqCst);
    let authority = f.authority();
    let after = create_with_prompt(
        &authority,
        &identity(),
        &only_instance,
        &creator,
        &IssuerFresh,
        &Generation,
        &reader,
        &submit,
        &policy,
        request(),
    )
    .await
    .unwrap();
    assert!(matches!(after, CreatePromptOutcome::Admitted { .. }));
    let repeat = create_with_prompt(
        &authority,
        &identity(),
        &only_instance,
        &creator,
        &IssuerFresh,
        &Generation,
        &reader,
        &submit,
        &policy,
        request(),
    )
    .await
    .unwrap();
    assert!(matches!(repeat, CreatePromptOutcome::Admitted { .. }));
    assert_eq!(creator.calls.load(Ordering::SeqCst), 1);
    assert_eq!(submit.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mcp_delivery_task_persists_terminal_result_and_requires_exact_read_grant() {
    for outcome in ["not_sent", "unknown", "confirmed"] {
        let f = Fixture::new();
        create(&f);
        let p = plan();
        f.prepare("i", "k", &p);
        let target = address();
        let b = binding(&target, "i", "k");
        assert!(
            f.authority()
                .claim(
                    &identity(),
                    &grants(),
                    &b,
                    "scope-1",
                    &p,
                    "message",
                    "2026-11-07T10:00:00Z"
                )
                .unwrap()
        );
        let calls = Arc::new(AtomicUsize::new(0));
        match outcome {
            "not_sent" => {
                let control = NotSent {
                    calls: calls.clone(),
                };
                assert_eq!(
                    f.authority()
                        .handoff(
                            &identity(),
                            &grants(),
                            &b,
                            "scope-1",
                            p.clone(),
                            "message",
                            "2026-11-07T10:00:00Z",
                            &control
                        )
                        .unwrap(),
                    DurableDispatch::DefinitelyNotSent(Some("fixture refused before write".into()))
                );
            }
            "unknown" => {
                let control = Lost {
                    calls: calls.clone(),
                };
                assert_eq!(
                    f.authority()
                        .handoff(
                            &identity(),
                            &grants(),
                            &b,
                            "scope-1",
                            p.clone(),
                            "message",
                            "2026-11-07T10:00:00Z",
                            &control
                        )
                        .unwrap(),
                    DurableDispatch::Unknown
                );
            }
            _ => {
                let control = Control {
                    calls: calls.clone(),
                    db: f.db.clone(),
                    ready: None,
                    proceed: None,
                };
                assert!(matches!(
                    f.authority()
                        .handoff(
                            &identity(),
                            &grants(),
                            &b,
                            "scope-1",
                            p.clone(),
                            "message",
                            "2026-11-07T10:00:00Z",
                            &control
                        )
                        .unwrap(),
                    DurableDispatch::Admitted(_)
                ));
            }
        }
        assert!(
            f.authority()
                .get_delivery_task(&identity(), &grants(), "task-i")
                .is_err()
        );
        let mut read_grants = grants();
        read_grants.push(Grant {
            principal: PrincipalId("alice".into()),
            resource: PrivateResource::Session(SessionRef("issued".into())),
            action: Action::Read,
        });
        if outcome == "confirmed" {
            let reader = FixtureReader {
                target: address(),
                reads: AtomicUsize::new(0),
                db: f.db.clone(),
            };
            assert!(matches!(
                f.authority()
                    .reconcile_delivery_task(&identity(), &read_grants, "task-i", &reader)
                    .await
                    .unwrap(),
                herder::application::reconcile::Reconciliation::Confirmed(_)
            ));
        }
        let task = f
            .authority()
            .get_delivery_task(&identity(), &read_grants, "task-i")
            .unwrap()
            .unwrap();
        let wire = serde_json::to_value(&task).unwrap();
        assert_eq!(wire["status"], "completed");
        let result = &wire["result"]["structuredContent"];
        match outcome {
            "not_sent" => assert_eq!(result["effect"], "none"),
            "unknown" => assert_eq!(result["effect"], "unknown"),
            _ => assert_eq!(result["outcome"], "confirmed"),
        }
        let db = Connection::open(&f.db).unwrap();
        let (status, result): (String, String) = db
            .query_row(
                "SELECT status,result_json FROM tasks WHERE task_id='task-i'",
                [],
                |r| Ok((r.get(0)?, r.get(1)?)),
            )
            .unwrap();
        assert_eq!(status, "completed");
        assert!(result.contains("structuredContent"));
        drop(db);
        assert_eq!(
            f.authority()
                .get_delivery_task(&identity(), &read_grants, "task-i")
                .unwrap()
                .unwrap(),
            task
        );
        if outcome == "not_sent" {
            for (raw, expected) in [("private message", None), ("browser_before_send", Some("browser_before_send"))] {
                let diagnostic = serde_json::json!({"outcome":"rejected","native_submit":"definitely_not_sent","reason":raw});
                let db = crate::archive_migration::migration_fixture_connection(&f);
                db.execute("UPDATE tasks SET status='working',result_json=?1 WHERE task_id='task-i'", [diagnostic.to_string()]).unwrap();
                drop(db);
                let recovered = f.authority().get_delivery_task(&identity(), &read_grants, "task-i").unwrap().unwrap();
                let wire = serde_json::to_value(recovered).unwrap();
                assert_eq!(wire["result"]["structuredContent"]["reason"].as_str(), expected);
            }
        }
        assert_eq!(calls.load(Ordering::SeqCst), 1);
    }
}
