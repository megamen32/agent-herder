use super::*;

#[tokio::test]
async fn restricted_owner_create_reports_actionable_input_errors_without_effect_or_echo() {
    check_restricted_create("alice", true).await;
}

#[tokio::test]
async fn delegated_instance_writer_cannot_select_owner_cwd() {
    check_restricted_create("other-owner", false).await;
}

async fn check_restricted_create(owner: &str, restrict_cwd: bool) {
    use herder::{
        application::scoped_stop::{
            create_prompt::NoAdditionalGrant, mcp_create::ScopedCreateApplication,
            mcp_task_server::ScopedTaskServer,
        },
        domain::adapter::{NativeSessionReader, Observation, ReadError, SessionSnapshot},
    };
    use rmcp::ServiceExt;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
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
    struct Reader;
    impl NativeSessionReader for Reader {
        async fn snapshot(&self, _: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
            panic!("no snapshot for invalid create")
        }
        async fn reconcile(&self, _: &NativeReceipt) -> Result<Observation, ReadError> {
            panic!("no reconciliation for invalid create")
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
            panic!("no submit for invalid create")
        }
    }
    let f = Fixture::new();
    let authority = Arc::new(f.authority());
    let creator = Arc::new(Create(address().instance, AtomicUsize::new(0)));
    let sender = Arc::new(Submit(AtomicUsize::new(0)));
    let app = Arc::new(
        ScopedCreateApplication::new(
            authority.clone(),
            "profile-ref".into(),
            grants(),
            creator.clone(),
            Arc::new(Issuer),
            Arc::new(Generation),
            Arc::new(Reader),
            sender.clone(),
            Arc::new(NoAdditionalGrant),
            "9999-12-31T23:59:59Z".into(),
        )
        .unwrap()
        .with_codex_owner(owner.into(), restrict_cwd),
    );
    let server = ScopedTaskServer::new(identity(), grants(), authority.clone(), app.clone());
    let (client, io) = tokio::io::duplex(65536);
    let job = tokio::spawn(async move { server.serve(io).await.unwrap().waiting().await.unwrap() });
    let (r, mut w) = tokio::io::split(client);
    let mut lines = BufReader::new(r).lines();
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{"extensions":{"io.modelcontextprotocol/tasks":{}}},"io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"}});
    for (id, args, field, code) in [
        (
            1,
            json!({"instance_ref":"wrong","prompt":"secret-marker","request_key":"key"}),
            "instance_ref",
            "instance_mismatch",
        ),
        (
            2,
            json!({"instance_ref":"profile-ref","project_ref":"private-project","prompt":"secret-marker","request_key":"key"}),
            "project_ref",
            "project_unsupported",
        ),
        (
            3,
            json!({"instance_ref":"profile-ref","prompt":"","request_key":"key"}),
            "prompt",
            "prompt_required",
        ),
        (
            4,
            json!({"instance_ref":"profile-ref","prompt":"secret-marker","request_key":""}),
            "request_key",
            "request_key_invalid",
        ),
        (
            5,
            json!({"instance_ref":"profile-ref","prompt":"secret-marker","request_key":"bad\nkey"}),
            "request_key",
            "request_key_invalid",
        ),
    ] {
        let request = json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"_meta":meta,"name":"session_create","arguments":args}});
        w.write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let response: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        let d = &response["result"]["structuredContent"];
        assert_eq!(d["code"], code, "{response}");
        assert_eq!(d["field"], field);
        assert_eq!(d["effect"], "none");
        assert!(d["expected"].as_array().is_some_and(|x| !x.is_empty()));
        assert!(d["correction"].as_str().is_some_and(|x| !x.is_empty()));
        assert!(!response.to_string().contains("secret-marker"));
        assert!(!response.to_string().contains("private-project"));
    }
    assert_eq!(creator.1.load(Ordering::SeqCst), 0);
    assert_eq!(sender.0.load(Ordering::SeqCst), 0);
    let db = Connection::open(&f.db).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM intents", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(w);
    drop(lines);
    job.await.unwrap();
    let bob = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId("bob".into()),
        }),
        None,
    );
    let server = ScopedTaskServer::new(bob, grants(), authority, app);
    let (client, io) = tokio::io::duplex(65536);
    let job = tokio::spawn(async move { server.serve(io).await.unwrap().waiting().await.unwrap() });
    let (r, mut w) = tokio::io::split(client);
    let mut lines = BufReader::new(r).lines();
    let request = json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"_meta":meta,"name":"session_create","arguments":{"instance_ref":"wrong","project_ref":"private-project","prompt":"secret-marker","request_key":""}}});
    w.write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let response: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    let diagnostic = &response["result"]["structuredContent"];
    assert_eq!(diagnostic["code"], "unauthorized", "{response}");
    assert_eq!(diagnostic["effect"], "none");
    assert!(diagnostic.get("field").is_none(), "{response}");
    let rendered = response.to_string();
    for secret in [
        "secret-marker",
        "private-project",
        "profile-ref",
        "instance_mismatch",
    ] {
        assert!(!rendered.contains(secret), "{response}");
    }
    assert_eq!(creator.1.load(Ordering::SeqCst), 0);
    assert_eq!(sender.0.load(Ordering::SeqCst), 0);
    let db = Connection::open(&f.db).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM intents", [], |r| r.get::<_, i64>(0))
            .unwrap(),
        0
    );
    drop(w);
    drop(lines);
    job.await.unwrap();
}

#[tokio::test]
async fn fresh_create_uses_explicit_trusted_queue_mode_and_never_replays() {
    use herder::application::scoped_stop::create_prompt::{
        CreatePromptOutcome, NoAdditionalGrant, create_with_prompt,
    };
    use herder::domain::adapter::{
        NativeReceipt, NativeSessionReader, Observation, ReadError, SendMode, SessionSnapshot,
    };
    struct Create {
        instance: InstanceRef,
        calls: AtomicUsize,
        queue: std::sync::atomic::AtomicBool,
    }
    impl BoundedFreshRootCreate for Create {
        fn instance(&self) -> &InstanceRef {
            &self.instance
        }
        fn initial_delivery_mode(&self) -> SendMode {
            if self.queue.load(Ordering::SeqCst) {
                SendMode::Queue
            } else {
                SendMode::Start
            }
        }
        fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(address())
        }
    }
    struct QueueReader(FixtureReader);
    impl NativeSessionReader for QueueReader {
        async fn snapshot(&self, a: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
            let mut s = self.0.snapshot(a).await?;
            s.capabilities[0].name = "deliver.queue".into();
            Ok(s)
        }
        async fn reconcile(&self, r: &NativeReceipt) -> Result<Observation, ReadError> {
            self.0.reconcile(r).await
        }
    }
    struct Sender(AtomicUsize);
    impl BoundedNativeHandoff for Sender {
        fn submit_bounded(
            &self,
            p: DispatchPlan,
            _: &str,
            _: &RequestKey,
        ) -> Result<Admission, SubmitError> {
            assert_eq!(p.mode, SendMode::Queue);
            assert_eq!(p.expected_turn, None);
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Admission::from(NativeReceipt {
                target: p.target,
                native_id: "queue-receipt".into(),
            }))
        }
    }
    let f = Fixture::new();
    let a = address();
    let creator = Create {
        instance: a.instance.clone(),
        calls: AtomicUsize::new(0),
        queue: std::sync::atomic::AtomicBool::new(true),
    };
    let sender = Sender(AtomicUsize::new(0));
    let reader = QueueReader(FixtureReader {
        target: a,
        reads: AtomicUsize::new(0),
        db: f.db.clone(),
    });
    let req = || CreateRequest {
        intent_id: "queue-create",
        task_id: "queue-task",
        request_key: "queue-key",
        specification: "prompt",
        now: "now",
        retain_until: "later",
    };
    let auth = f.authority();
    for attempt in 0..2 {
        let result = create_with_prompt(
            &auth,
            &identity(),
            &grants(),
            &creator,
            &Issuer,
            &Generation,
            &reader,
            &sender,
            &NoAdditionalGrant,
            req(),
        )
        .await
        .unwrap();
        assert!(
            matches!(result, CreatePromptOutcome::Admitted { .. }),
            "{result:?}"
        );
        if attempt == 0 {
            creator.queue.store(false, Ordering::SeqCst);
        }
    }
    assert_eq!(creator.calls.load(Ordering::SeqCst), 1);
    assert_eq!(sender.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn direct_queue_delivery_requires_capability_and_deduplicates_across_activity_changes() {
    use herder::{
        application::scoped_stop::mcp_deliver::ScopedDeliverApplication,
        domain::adapter::{
            NativeReceipt, NativeSessionReader, Observation, ReadError, SendMode, SessionSnapshot,
        },
        mcp::{catalog, transport::ApplicationPort},
    };
    struct QueueReader {
        inner: FixtureReader,
        busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
        authorized: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }
    impl NativeSessionReader for QueueReader {
        async fn snapshot(&self, a: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
            let mut s = self.inner.snapshot(a).await?;
            if self.busy.load(Ordering::SeqCst) {
                s.activity = herder::domain::adapter::SessionActivity::Busy {
                    turn_id: "other-turn".into(),
                };
            }
            s.capabilities[0].name = "deliver.queue".into();
            s.capabilities[0].authorized = if self.authorized.load(Ordering::SeqCst) {
                herder::domain::address::Authorization::Authorized
            } else {
                herder::domain::address::Authorization::Denied
            };
            Ok(s)
        }
        async fn reconcile(&self, r: &NativeReceipt) -> Result<Observation, ReadError> {
            self.inner.reconcile(r).await
        }
    }
    struct Sender(AtomicUsize);
    impl BoundedNativeHandoff for Sender {
        fn submit_bounded(
            &self,
            p: DispatchPlan,
            _: &str,
            _: &RequestKey,
        ) -> Result<Admission, SubmitError> {
            assert_eq!(p.mode, SendMode::Queue);
            assert_eq!(p.expected_turn, None);
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(Admission::from(NativeReceipt {
                target: p.target,
                native_id: "msg_ABC".into(),
            }))
        }
    }
    let f = Fixture::new();
    create(&f);
    let mut allowed = grants();
    allowed.push(Grant {
        principal: PrincipalId("alice".into()),
        resource: PrivateResource::Session(SessionRef("issued".into())),
        action: Action::Read,
    });
    let a = address();
    let busy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
    let authorized = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader = std::sync::Arc::new(QueueReader {
        inner: FixtureReader {
            target: a.clone(),
            reads: AtomicUsize::new(0),
            db: f.db.clone(),
        },
        busy: busy.clone(),
        authorized: authorized.clone(),
    });
    let sender = std::sync::Arc::new(Sender(AtomicUsize::new(0)));
    let app = ScopedDeliverApplication::new(
        std::sync::Arc::new(f.authority()),
        a.instance.clone(),
        allowed.clone(),
        reader.clone(),
        sender.clone(),
        "later".into(),
    )
    .unwrap();
    let req = || {
        catalog::Request::Deliver(catalog::Deliver::Session {
            settings: None,
            session_ref: "issued".into(),
            message: "hi".into(),
            attachments: None,
            mode: catalog::DeliveryMode::Queue,
            request_key: "queue-key".into(),
            sender: None,
            expected_turn: None,
        })
    };
    let denied = app.call(&identity(), req()).await.unwrap();
    assert_eq!(denied.is_error, Some(true));
    assert_eq!(sender.0.load(Ordering::SeqCst), 0);
    let db = Connection::open(&f.db).unwrap();
    let intents: i64 = db
        .query_row(
            "SELECT count(*) FROM intents WHERE request_key='queue-key'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(intents, 0);
    drop(db);
    authorized.store(true, Ordering::SeqCst);
    // A supported queue is allowed while busy and is not tied to that turn.
    let first = app.call(&identity(), req()).await.unwrap();
    assert_eq!(first.is_error, Some(false));
    assert!(first.structured_content.as_ref().unwrap()["_herder_delivery_task"].is_string());
    assert_eq!(sender.0.load(Ordering::SeqCst), 1);
    let queue = app.with_delivery_mode(SendMode::Queue).unwrap();
    busy.store(false, Ordering::SeqCst);
    let second = queue.call(&identity(), req()).await.unwrap();
    assert_eq!(first.structured_content, second.structured_content);
    let third = queue.call(&identity(), req()).await.unwrap();
    assert_eq!(first.structured_content, third.structured_content);
    assert_eq!(sender.0.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn create_with_a_model_outside_the_instance_catalog_starts_on_the_default_model_with_a_warning() {
    use herder::application::scoped_stop::{
        create_prompt::FreshSessionGrantPolicy, mcp_create::ScopedCreateApplication,
    };
    struct Create {
        instance: InstanceRef,
        listed: Result<bool, &'static str>,
        calls: AtomicUsize,
    }
    impl BoundedFreshRootCreate for Create {
        fn instance(&self) -> &InstanceRef {
            &self.instance
        }
        fn model_in_catalog(&self, _: &str) -> Result<bool, String> {
            self.listed.map_err(str::to_owned)
        }
        fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(address())
        }
    }
    struct Unused;
    impl BoundedNativeHandoff for Unused {
        fn submit_bounded(
            &self,
            _: DispatchPlan,
            _: &str,
            _: &RequestKey,
        ) -> Result<Admission, SubmitError> {
            panic!("a refused create never reaches delivery")
        }
    }
    impl FreshSessionGrantPolicy for Unused {
        fn session_write_grant(
            &self,
            _: &PrincipalId,
            _: &InstanceRef,
            _: &SessionRef,
        ) -> Result<Option<Grant>, ()> {
            Ok(None)
        }
    }
    let only_instance: Vec<_> = grants()
        .into_iter()
        .filter(
            |g| matches!(&g.resource,PrivateResource::Resource(r) if r.starts_with("instance:")),
        )
        .collect();
    for (listed, code) in [
        (Ok(false), "unsupported_model"),
        (Err("catalog offline"), "model_catalog_unavailable"),
    ] {
        let f = Fixture::new();
        let creator = Arc::new(Create {
            instance: address().instance,
            listed,
            calls: AtomicUsize::new(0),
        });
        let app = ScopedCreateApplication::new(
            Arc::new(f.authority()),
            "isolated".into(),
            only_instance.clone(),
            creator.clone(),
            Arc::new(Issuer),
            Arc::new(Generation),
            Arc::new(FixtureReader {
                target: address(),
                reads: AtomicUsize::new(0),
                db: f.db.clone(),
            }),
            Arc::new(Unused),
            Arc::new(Unused),
            "9999-12-31T23:59:59Z".into(),
        )
        .unwrap()
        .with_codex_owner("alice".into(), false);
        let dispatched = catalog::dispatch(
            "create",
            serde_json::json!({
                "action":"create","instance_ref":"isolated","prompt":"prompt",
                "request_key":"outside-catalog","settings":{"model":"gpt-9-nope"}
            }),
        )
        .unwrap();
        let result = ApplicationPort::call(&app, &identity(), dispatched.request)
            .await
            .unwrap();
        let value = result.structured_content.unwrap();
        assert_ne!(result.is_error, Some(true), "{value}");
        assert_eq!(value["warnings"][0]["code"], code, "{value}");
        assert_eq!(value["warnings"][0]["model"], "gpt-9-nope");
        assert_eq!(value["warnings"][0]["effect"], "default_model");
        assert_eq!(creator.calls.load(Ordering::SeqCst), 1, "{value}");
    }
}

#[tokio::test]
async fn loaded_busy_zcode_queues_once_without_inventing_a_native_turn() {
    use herder::{
        adapters::{ahap::{AhapClient, AhapConfig}, ahap_opencode::{AhapOpenCode, AhapPortPolicy}},
        application::scoped_stop::mcp_deliver::ScopedDeliverApplication,
        domain::adapter::{NativeSessionReader, SessionActivity},
    };
    let f = Fixture::new();
    create(&f);
    let target = address();
    let script = f.root.join("zcode-fixture.py");
    // A real stdio exchange with a synthetic AHAP peer, not a native runtime.
    fs::write(&script, r#"import json, pathlib, sys
for line in sys.stdin:
    r=json.loads(line); m=r['method']; p=r.get('params',{})
    state=pathlib.Path('status').read_text()
    with open('trace','a') as trace: trace.write(m+'\n')
    if m=='initialize':
        v={'harness':'zcode','capabilities':{'methods':['init','getSession','getSessionMessages','getQueuedContinuationState','sendMessage'],'deliveryModes':['queue'],'nativeAutomaticContinuation':'cold-queue-subscription-v1'}}
    elif m=='init': v=None
    elif m=='getQueuedContinuationState':
        assert p['id']=='native-root'
        if state=='unreadable':
            print(json.dumps({'jsonrpc':'2.0','id':r['id'],'error':{'code':-32000,'message':'fixture unavailable'}}),flush=True); continue
        v={'id':'native-root','harness':'zcode','status':'running','meta':{'nativeLoaded':True,'nativeStateObserved':True,'humanStop':state=='held'}}
    elif m=='getSessionMessages':
        v=[{'id':'msg_fixture','role':'user','text':'hi','inputId':'key'}] if pathlib.Path('wire').exists() else []
    elif m=='sendMessage':
        assert state=='busy' and p['id']=='native-root'
        with open('wire','a') as wire: wire.write(json.dumps(p)+'\n')
        v={'ok':True,'admitted':True,'nativeInputMessageId':'msg_fixture'}
    else: raise Exception(m)
    print(json.dumps({'jsonrpc':'2.0','id':r['id'],'result':v}),flush=True)
"#).unwrap();
    fs::write(f.root.join("status"), "busy").unwrap();
    let client = AhapClient::open(AhapConfig {
        instance_id: target.instance.instance_id.clone(),
        harness: "zcode".into(),
        executable: fs::canonicalize("/usr/bin/python3").unwrap(),
        args: vec![script.to_string_lossy().into_owned()],
        cwd: f.root.clone(),
        env: vec![],
        timeout: std::time::Duration::from_secs(3),
    }).unwrap();
    let adapter = Arc::new(AhapOpenCode::new_with_policy(
        Arc::new(client), target.instance.clone(), f.root.clone(), "fixture".into(),
        AhapPortPolicy { harness: "zcode".into(), initial_delivery_mode: SendMode::Queue },
    ).unwrap());
    let snapshot = adapter.snapshot(&target).await.unwrap();
    assert_eq!(snapshot.activity, SessionActivity::Unknown);
    assert!(snapshot.capabilities.iter().any(|c| c.name == "deliver.queue"
        && c.supported == herder::domain::address::Support::Supported
        && c.available == herder::domain::address::Availability::Available
        && c.authorized == herder::domain::address::Authorization::Authorized));
    let mut allowed = grants();
    allowed.push(Grant { principal: PrincipalId("alice".into()), resource: PrivateResource::Session(SessionRef("issued".into())), action: Action::Read });
    let app = ScopedDeliverApplication::new(Arc::new(f.authority()), target.instance.clone(), allowed, adapter.clone(), adapter, "later".into()).unwrap();
    let request = |mode, expected_turn| catalog::Request::Deliver(catalog::Deliver::Session {
        settings: None, session_ref: "issued".into(), message: "hi".into(), attachments: None,
        mode, request_key: "key".into(), sender: None, expected_turn,
    });
    for state in ["unreadable", "held"] {
        fs::write(f.root.join("status"), state).unwrap();
        let refused = app.call(&identity(), request(catalog::DeliveryMode::Queue, None)).await.unwrap();
        assert_eq!(refused.is_error, Some(true), "{state}");
        assert!(!f.root.join("wire").exists());
    }
    fs::write(f.root.join("status"), "busy").unwrap();
    let refused = app.call(&identity(), request(catalog::DeliveryMode::Current, Some("unverified-turn".into()))).await.unwrap();
    assert_eq!(refused.is_error, Some(true));
    assert!(!f.root.join("wire").exists());
    let first = app.call(&identity(), request(catalog::DeliveryMode::Queue, None)).await.unwrap();
    assert_eq!(first.is_error, Some(false), "{first:?}");
    let second = app.call(&identity(), request(catalog::DeliveryMode::Queue, None)).await.unwrap();
    assert_eq!(first.structured_content, second.structured_content);
    let wire = fs::read_to_string(f.root.join("wire")).unwrap();
    assert_eq!(wire.lines().count(), 1);
    let sent: serde_json::Value = serde_json::from_str(wire.trim()).unwrap();
    assert_eq!(sent["options"]["queue"], true);
    assert_eq!(sent["options"]["activeTurnOnly"], false);
    assert_ne!(sent["options"]["start"], true);
    assert_ne!(sent["options"]["steer"], true);
    assert_eq!(sent["options"]["inputId"], "key");
    let trace = fs::read_to_string(f.root.join("trace")).unwrap();
    assert_eq!(trace.lines().filter(|m| *m == "sendMessage").count(), 1);
    assert!(!trace.lines().any(|m| m == "getCoordinationActiveTurnId"));
}
