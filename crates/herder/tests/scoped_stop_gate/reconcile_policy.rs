use super::*;

#[tokio::test]
async fn create_prompt_recovers_stopped_before_handoff_before_and_after_projection() {
    use herder::application::scoped_stop::create_prompt::{
        CreatePromptOutcome, NoAdditionalGrant, create_with_prompt,
    };
    use sha2::{Digest, Sha256};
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
    for scope in ["session:issued", "global"] {
        let f = Fixture::new();
        let target = address();
        let creator = Create {
            instance: target.instance.clone(),
            calls: AtomicUsize::new(0),
        };
        let req = || CreateRequest {
            intent_id: "create",
            task_id: "create-task",
            request_key: "create-key",
            specification: "isolated",
            now: "now",
            retain_until: "later",
        };
        assert_eq!(
            f.authority()
                .create_fresh_root(
                    &identity(),
                    &grants(),
                    &creator,
                    &Issuer,
                    &Generation,
                    req()
                )
                .unwrap(),
            CreateResult::Created(SessionRef("issued".into()))
        );
        let hash = Sha256::digest(
            serde_json::to_vec(&("create-prompt-v1", "alice", &target.instance, "create-key"))
                .unwrap(),
        )
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
        let key = format!("create-prompt:{hash}");
        let b = binding(&target, "delivery-stopped", &key);
        let p = plan();
        let mut writer = Writer::open_file(&f.db).unwrap();
        writer
            .prepare_intent(&NewIntent {
                intent_id: b.intent_id,
                task_id: "delivery-task",
                principal: "alice",
                target: "issued",
                request_key: &key,
                payload_hash: &dispatch_payload_binding(&p, "isolated"),
                now: "now",
                retain_until: "later",
            })
            .unwrap();
        drop(writer);
        assert!(
            f.authority()
                .claim(&identity(), &grants(), &b, "scope-1", &p, "isolated", "now")
                .unwrap()
        );
        f.authority()
            .stop(&identity(), &grants(), scope, "human", "now")
            .unwrap();
        let sends = Arc::new(AtomicUsize::new(0));
        let control = NotSent {
            calls: sends.clone(),
        };
        assert_eq!(
            f.authority()
                .handoff(
                    &identity(),
                    &grants(),
                    &b,
                    "scope-1",
                    p,
                    "isolated",
                    "now",
                    &control
                )
                .unwrap(),
            DurableDispatch::StoppedBeforeHandoff
        );
        let reader = FixtureReader {
            target,
            reads: AtomicUsize::new(0),
            db: f.db.clone(),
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
            &control,
            &NoAdditionalGrant,
            req(),
        )
        .await
        .unwrap();
        assert_eq!(
            first,
            CreatePromptOutcome::StoppedBeforeHandoff {
                session: SessionRef("issued".into())
            }
        );
        let mut read_grants = grants();
        read_grants.push(Grant {
            principal: PrincipalId("alice".into()),
            resource: PrivateResource::Session(SessionRef("issued".into())),
            action: Action::Read,
        });
        assert!(
            authority
                .get_delivery_task(&identity(), &read_grants, "delivery-task")
                .unwrap()
                .is_some()
        );
        let after = create_with_prompt(
            &authority,
            &identity(),
            &grants(),
            &creator,
            &Issuer,
            &Generation,
            &reader,
            &control,
            &NoAdditionalGrant,
            req(),
        )
        .await
        .unwrap();
        assert_eq!(
            after,
            CreatePromptOutcome::StoppedBeforeHandoff {
                session: SessionRef("issued".into())
            }
        );
        assert_eq!(creator.calls.load(Ordering::SeqCst), 1);
        assert_eq!(sends.load(Ordering::SeqCst), 0);
    }
}

#[tokio::test]
async fn task_reconciliation_checks_exact_receipt_without_holding_gate_or_transaction() {
    use herder::application::reconcile::Reconciliation;
    use herder::domain::adapter::{NativeSessionReader, Observation, ReadError, SessionSnapshot};
    struct Reader {
        db: PathBuf,
        gate: PathBuf,
        mismatch: bool,
        reads: AtomicUsize,
    }
    impl NativeSessionReader for Reader {
        async fn snapshot(&self, _: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
            unreachable!()
        }
        async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            let meta = std::fs::metadata(&self.gate).unwrap();
            let guard = acquire_pinned(&self.gate, meta.dev(), meta.ino()).unwrap();
            let db = Connection::open(&self.db).unwrap();
            db.execute_batch("BEGIN IMMEDIATE; ROLLBACK;").unwrap();
            drop(guard);
            let mut observed = receipt.clone();
            if self.mismatch {
                observed.native_id = "different-turn".into();
            }
            Ok(Observation::Confirmed { receipt: observed })
        }
    }
    let f = Fixture::new();
    create(&f);
    let p = plan();
    f.prepare("i", "k", &p);
    let target = address();
    let b = binding(&target, "i", "k");
    assert!(
        f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "now")
            .unwrap()
    );
    let sends = Arc::new(AtomicUsize::new(0));
    let control = Control {
        calls: sends.clone(),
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
                "now",
                &control
            )
            .unwrap(),
        DurableDispatch::Admitted(_)
    ));
    let mut read_grants = grants();
    read_grants.push(Grant {
        principal: PrincipalId("alice".into()),
        resource: PrivateResource::Session(SessionRef("issued".into())),
        action: Action::Read,
    });
    let mismatch = Reader {
        db: f.db.clone(),
        gate: f.gate.clone(),
        mismatch: true,
        reads: AtomicUsize::new(0),
    };
    assert_eq!(
        f.authority()
            .reconcile_delivery_task(&identity(), &read_grants, "task-i", &mismatch)
            .await
            .unwrap(),
        Reconciliation::Unknown
    );
    assert_eq!(
        serde_json::to_value(
            f.authority()
                .get_delivery_task(&identity(), &read_grants, "task-i")
                .unwrap()
                .unwrap()
        )
        .unwrap()["status"],
        "working"
    );
    let matched = Reader {
        db: f.db.clone(),
        gate: f.gate.clone(),
        mismatch: false,
        reads: AtomicUsize::new(0),
    };
    assert!(matches!(
        f.authority()
            .reconcile_delivery_task(&identity(), &read_grants, "task-i", &matched)
            .await
            .unwrap(),
        Reconciliation::Confirmed(_)
    ));
    let task = f
        .authority()
        .get_delivery_task(&identity(), &read_grants, "task-i")
        .unwrap()
        .unwrap();
    let wire = serde_json::to_value(&task).unwrap();
    assert_eq!(wire["status"], "completed");
    assert_eq!(wire["result"]["structuredContent"]["outcome"], "confirmed");
    assert_eq!(
        f.authority()
            .get_delivery_task(&identity(), &read_grants, "task-i")
            .unwrap()
            .unwrap(),
        task
    );
    assert!(
        !f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "now")
            .unwrap()
    );
    assert_eq!(sends.load(Ordering::SeqCst), 1);
    assert_eq!(mismatch.reads.load(Ordering::SeqCst), 1);
    assert_eq!(matched.reads.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn direct_delivery_task_uses_current_exact_policy_after_reopen() {
    use herder::{
        application::scoped_stop::{
            create_prompt::FreshSessionGrantPolicy, mcp_deliver::ScopedDeliverApplication,
            mcp_task_server::ScopedTaskServer, task_reconcile::ScopedReceiptReconciler,
        },
        domain::adapter::{NativeSessionReader, Observation, ReadError, SessionSnapshot},
    };
    use rmcp::ServiceExt;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    struct Policy {
        allow: std::sync::atomic::AtomicBool,
        gate: PathBuf,
    }
    impl FreshSessionGrantPolicy for Policy {
        fn session_write_grant(
            &self,
            p: &PrincipalId,
            _: &InstanceRef,
            s: &SessionRef,
        ) -> Result<Option<Grant>, ()> {
            Ok(self.allow.load(Ordering::SeqCst).then(|| Grant {
                principal: p.clone(),
                resource: PrivateResource::Session(s.clone()),
                action: Action::Write,
            }))
        }
        fn session_read_grant(
            &self,
            p: &PrincipalId,
            _: &InstanceRef,
            s: &SessionRef,
        ) -> Result<Option<Grant>, ()> {
            let m = std::fs::metadata(&self.gate).unwrap();
            let guard = acquire_pinned(&self.gate, m.dev(), m.ino())
                .expect("policy must be called outside gate");
            drop(guard);
            Ok(self.allow.load(Ordering::SeqCst).then(|| Grant {
                principal: p.clone(),
                resource: PrivateResource::Session(s.clone()),
                action: Action::Read,
            }))
        }
    }
    struct Reader {
        db: PathBuf,
        reads: AtomicUsize,
    }
    impl NativeSessionReader for Reader {
        async fn snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
            FixtureReader {
                target: target.clone(),
                reads: AtomicUsize::new(0),
                db: self.db.clone(),
            }
            .snapshot(target)
            .await
        }
        async fn reconcile(&self, r: &NativeReceipt) -> Result<Observation, ReadError> {
            self.reads.fetch_add(1, Ordering::SeqCst);
            Ok(Observation::Confirmed { receipt: r.clone() })
        }
    }
    struct Submit(AtomicUsize);
    impl BoundedNativeHandoff for Submit {
        fn submit_bounded(
            &self,
            p: DispatchPlan,
            _: &str,
            _: &RequestKey,
        ) -> Result<Admission, SubmitError> {
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Admission::from(NativeReceipt {
                target: p.target,
                native_id: "turn-policy".into(),
            }))
        }
    }
    async fn exchange(server: ScopedTaskServer, requests: Vec<Value>) -> Vec<Value> {
        let (client, io) = tokio::io::duplex(65536);
        let job =
            tokio::spawn(async move { server.serve(io).await.unwrap().waiting().await.unwrap() });
        let (r, mut w) = tokio::io::split(client);
        let mut lines = BufReader::new(r).lines();
        let mut out = Vec::new();
        for req in requests {
            w.write_all(format!("{req}\n").as_bytes()).await.unwrap();
            out.push(serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap())
        }
        drop(w);
        drop(lines);
        job.await.unwrap();
        out
    }
    let f = Fixture::new();
    create(&f);
    let authority = Arc::new(f.authority());
    let base: Vec<_> = grants()
        .into_iter()
        .filter(
            |g| matches!(&g.resource,PrivateResource::Resource(r) if r.starts_with("instance:")),
        )
        .collect();
    let policy = Arc::new(Policy {
        allow: std::sync::atomic::AtomicBool::new(true),
        gate: f.gate.clone(),
    });
    let reader = Arc::new(Reader {
        db: f.db.clone(),
        reads: AtomicUsize::new(0),
    });
    let sender = Arc::new(Submit(AtomicUsize::new(0)));
    let app = Arc::new(
        ScopedDeliverApplication::new(
            authority.clone(),
            address().instance,
            base.clone(),
            reader.clone(),
            sender.clone(),
            "9999-12-31T23:59:59Z".into(),
        )
        .unwrap()
        .with_policy(policy.clone()),
    );
    let server = || {
        ScopedTaskServer::new(identity(), base.clone(), authority.clone(), app.clone())
            .with_create_policy(policy.clone())
            .with_reconciler(Arc::new(ScopedReceiptReconciler::new(
                authority.clone(),
                reader.clone(),
            )))
    };
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}},"io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"},"principal":"spoofed"});
    let first=exchange(server(),vec![json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"_meta":meta,"name":"deliver_message","arguments":{"session_ref":"issued","message":"message","mode":"start","request_key":"direct-key"}}})]).await;
    assert_eq!(first[0]["result"]["resultType"], "task", "{:?}", first);
    let task = first[0]["result"]["taskId"].as_str().unwrap().to_owned();
    let get = || json!({"jsonrpc":"2.0","id":2,"method":"tasks/get","params":{"_meta":meta,"taskId":task}});
    let completed = exchange(server(), vec![get()]).await;
    assert_eq!(
        completed[0]["result"]["status"], "completed",
        "{:?}",
        completed
    );
    assert_eq!(
        completed[0]["result"]["result"]["structuredContent"]["outcome"],
        "confirmed"
    );
    let reopen = exchange(server(), vec![get()]).await;
    assert_eq!(reopen[0]["result"]["status"], "completed");
    policy.allow.store(false, Ordering::SeqCst);
    let denied = exchange(server(), vec![get()]).await;
    assert!(denied[0].get("error").is_some(), "{:?}", denied);
    let denied_after_reopen = exchange(server(), vec![get()]).await;
    assert!(denied_after_reopen[0].get("error").is_some());
    assert_eq!(sender.0.load(Ordering::SeqCst), 1);
    assert_eq!(reader.reads.load(Ordering::SeqCst), 1);
    let db = Connection::open(&f.db).unwrap();
    assert_eq!(
        db.query_row("SELECT status FROM tasks WHERE task_id=?1", [&task], |r| {
            r.get::<_, String>(0)
        })
        .unwrap(),
        "completed"
    );
}
