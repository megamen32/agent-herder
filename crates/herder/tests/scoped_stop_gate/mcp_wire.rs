use super::*;

#[tokio::test]
async fn mcp_read_wire_requires_read_grant_and_exact_scoped_mapping() {
    use herder::{
        application::scoped_stop::mcp_read::{ScopedMessageReader, ScopedReadApplication},
        mcp::transport::NativeServer,
    };
    use rmcp::ServiceExt;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    struct Reader(Arc<AtomicUsize>);
    impl ScopedMessageReader for Reader {
        fn read_messages(&mut self, address: &SessionAddress) -> Result<Value, ()> {
            assert_eq!(*address, super_address());
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(
                json!({"messages":[{"id":"fixture-message","text":"fixture-text"}],"coverage":"complete"}),
            )
        }
        fn read_attachment(
            &mut self,
            address: &SessionAddress,
            message: &str,
            file: &str,
        ) -> Result<herder::domain::attachment::InlineAttachment, ()> {
            assert_eq!(*address, super_address());
            assert_eq!((message, file), ("fixture-message", "f1"));
            self.0.fetch_add(1, Ordering::SeqCst);
            Ok(herder::domain::attachment::InlineAttachment {
                name: "bytes.bin".into(),
                mime_type: "application/octet-stream".into(),
                data_base64: "AP8=".into(),
            })
        }
    }
    fn super_address() -> SessionAddress {
        address()
    }
    async fn read(
        identity: ConnectionIdentity,
        app: Arc<ScopedReadApplication<Reader>>,
        arguments: Value,
    ) -> Value {
        let server = NativeServer::with_connection_identity(identity, app);
        let (client, io) = tokio::io::duplex(65536);
        let task =
            tokio::spawn(async move { server.serve(io).await.unwrap().waiting().await.unwrap() });
        let (r, mut w) = tokio::io::split(client);
        let mut lines = BufReader::new(r).lines();
        let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"},"principal":"alice"});
        let name = match arguments["action"].as_str() {
            Some("messages") => "session_messages",
            Some("attachment") => "session_attachment",
            other => panic!("unexpected read action: {other:?}"),
        };
        let mut arguments = arguments;
        arguments
            .as_object_mut()
            .expect("read arguments are an object")
            .remove("action");
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"_meta":meta,"name":name,"arguments":arguments}});
        w.write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let result = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        drop(w);
        drop(lines);
        task.await.unwrap();
        result
    }
    let f = Fixture::new();
    create(&f);
    let calls = Arc::new(AtomicUsize::new(0));
    let read_grant = Grant {
        principal: PrincipalId("alice".into()),
        resource: PrivateResource::Session(SessionRef("issued".into())),
        action: Action::Read,
    };
    let db = Connection::open(&f.db).unwrap();
    db.create_scalar_function(
        "herder_writer_version",
        0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |_| Ok(3),
    )
    .unwrap();
    db.execute(
        "INSERT INTO session_bindings VALUES ('imported','node','isolated','imported-native')",
        [],
    )
    .unwrap();
    let imported_grant = Grant {
        principal: PrincipalId("alice".into()),
        resource: PrivateResource::Session(SessionRef("imported".into())),
        action: Action::Read,
    };
    let app = Arc::new(ScopedReadApplication::new(
        f.authority(),
        address().instance,
        vec![read_grant, imported_grant],
        Reader(calls.clone()),
    ));
    let bob = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId("bob".into()),
        }),
        None,
    );
    let messages = |session: &str, cursor: Option<&str>| json!({"action":"messages","session_ref":session,"cursor":cursor});
    let attachment = |session: &str| json!({"action":"attachment","session_ref":session,"message_id":"fixture-message","attachment_id":"f1"});
    for request in [messages("issued", None), attachment("issued")] {
        assert_eq!(
            read(bob.clone(), app.clone(), request).await["result"]["structuredContent"]["code"],
            "unauthorized"
        );
    }
    assert_eq!(
        read(
            identity(),
            app.clone(),
            messages("issued", Some("foreign-cursor"))
        )
        .await["result"]["structuredContent"]["code"],
        "unsupported_cursor"
    );
    for request in [messages("imported", None), attachment("imported")] {
        assert_eq!(
            read(identity(), app.clone(), request).await["result"]["structuredContent"]["code"],
            "scope_unavailable"
        );
    }
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    let result = read(identity(), app.clone(), messages("issued", None)).await;
    assert_eq!(
        result["result"]["structuredContent"]["page"]["messages"][0]["text"],
        "fixture-text"
    );
    let result = read(identity(), app, attachment("issued")).await;
    assert_eq!(result["result"]["structuredContent"]["data_base64"], "AP8=");
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[test]
fn mcp_stop_wire_waits_for_inflight_handoff_then_commits_hold() {
    use herder::{
        application::scoped_stop::mcp_stop::ScopedStopApplication, mcp::transport::NativeServer,
    };
    use rmcp::ServiceExt;
    use serde_json::{Value, json};
    use std::time::Duration;
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    let f = Fixture::new();
    create(&f);
    let p = plan();
    f.prepare("intent", "k", &p);
    let target = address();
    let b = binding(&target, "intent", "k");
    assert!(
        f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "now")
            .unwrap()
    );
    let (ready_tx, ready_rx) = mpsc::sync_channel(0);
    let (go_tx, go_rx) = mpsc::sync_channel(0);
    let db = f.db.clone();
    let gate = f.gate.clone();
    let calls = Arc::new(AtomicUsize::new(0));
    let submit_calls = calls.clone();
    let handoff = std::thread::spawn(move || {
        let target = address();
        let binding = binding(&target, "intent", "k");
        let control = Control {
            calls: submit_calls,
            db: db.clone(),
            ready: Some(ready_tx),
            proceed: Some(std::sync::Mutex::new(go_rx)),
        };
        ScopedAuthority::new(db, gate, "authority-1".into())
            .unwrap()
            .handoff(
                &identity(),
                &grants(),
                &binding,
                "scope-1",
                plan(),
                "message",
                "now",
                &control,
            )
            .unwrap()
    });
    ready_rx.recv().unwrap();
    let app = Arc::new(ScopedStopApplication::new(
        f.authority(),
        target.instance,
        grants(),
    ));
    let (sent_tx, sent_rx) = mpsc::sync_channel(0);
    let (result_tx, result_rx) = mpsc::sync_channel(1);
    let stop = std::thread::spawn(move || {
        tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap().block_on(async move {
            let server=NativeServer::with_connection_identity(identity(),app);
            let (client,io)=tokio::io::duplex(65536);
            let task=tokio::spawn(async move {server.serve(io).await.unwrap().waiting().await.unwrap()});
            let (r,mut w)=tokio::io::split(client); let mut lines=BufReader::new(r).lines();
            let meta=json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"barrier","version":"1"}});
            let request=json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"_meta":meta,"name":"session_stop","arguments":{"session_ref":"issued","request_key":"stop-key"}}});
            w.write_all(format!("{request}\n").as_bytes()).await.unwrap(); sent_tx.send(()).unwrap();
            let response:Value=serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            result_tx.send(response).unwrap(); drop(w); drop(lines); task.await.unwrap();
        });
    });
    sent_rx.recv().unwrap();
    let early = result_rx.recv_timeout(Duration::from_millis(300));
    go_tx.send(()).unwrap();
    assert!(matches!(
        handoff.join().unwrap(),
        DurableDispatch::Admitted(_)
    ));
    let result = match early {
        Ok(v) => v,
        Err(mpsc::RecvTimeoutError::Timeout) => result_rx.recv().unwrap(),
        Err(e) => panic!("{e}"),
    };
    stop.join().unwrap();
    assert_eq!(
        result["result"]["structuredContent"]["hold"], "active",
        "{result}"
    );
    assert_eq!(
        result["result"]["structuredContent"]["native_interrupt"],
        "required_or_reconcile"
    );
    let c = Connection::open(&f.db).unwrap();
    assert_eq!(c.query_row("SELECT count(*) FROM humanstop_holds WHERE scope_ref='session:issued' AND released_at IS NULL",[],|r|r.get::<_,i64>(0)).unwrap(),1);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}

#[test]
fn recover_exact_create_after_unknown_delivery_never_recreates_or_resends() {
    use herder::application::scoped_stop::create_recovery::RecoveredCreate;
    struct CountingCreator {
        instance: InstanceRef,
        calls: AtomicUsize,
    }
    impl BoundedFreshRootCreate for CountingCreator {
        fn instance(&self) -> &InstanceRef {
            &self.instance
        }
        fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            Ok(address())
        }
    }
    let f = Fixture::new();
    let target = address();
    let control = CountingCreator {
        instance: target.instance.clone(),
        calls: AtomicUsize::new(0),
    };
    let request = || CreateRequest {
        intent_id: "create",
        task_id: "create-task",
        request_key: "create-key",
        specification: "unique prompt",
        now: "now",
        retain_until: "later",
    };
    assert_eq!(
        f.authority()
            .recover_fresh_create(
                &identity(),
                &grants(),
                &target.instance,
                "create-key",
                "unique prompt"
            )
            .unwrap(),
        RecoveredCreate::Missing
    );
    assert_eq!(
        f.authority()
            .create_fresh_root(
                &identity(),
                &grants(),
                &control,
                &Issuer,
                &Generation,
                request()
            )
            .unwrap(),
        CreateResult::Created(SessionRef("issued".into()))
    );
    let p = plan();
    f.prepare("delivery", "k", &p);
    let b = binding(&target, "delivery", "k");
    assert!(
        f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "now")
            .unwrap()
    );
    let sends = Arc::new(AtomicUsize::new(0));
    let lost = Lost {
        calls: sends.clone(),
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
                "now",
                &lost
            )
            .unwrap(),
        DurableDispatch::Unknown
    );
    assert_eq!(
        f.authority()
            .create_fresh_root(
                &identity(),
                &grants(),
                &control,
                &Issuer,
                &Generation,
                request()
            )
            .unwrap(),
        CreateResult::Existing
    );
    assert_eq!(
        f.authority()
            .recover_fresh_create(
                &identity(),
                &grants(),
                &target.instance,
                "create-key",
                "unique prompt"
            )
            .unwrap(),
        RecoveredCreate::Created {
            native_input: None,
            task_id: "create-task".into(),
            session: SessionRef("issued".into()),
            address: target.clone()
        }
    );
    assert_eq!(
        f.authority()
            .recover_fresh_create(
                &identity(),
                &grants(),
                &target.instance,
                "create-key",
                "other prompt"
            )
            .unwrap(),
        RecoveredCreate::Conflict
    );
    assert!(
        !f.authority()
            .claim(&identity(), &grants(), &b, "scope-1", &p, "message", "now")
            .unwrap()
    );
    assert_eq!(control.calls.load(Ordering::SeqCst), 1);
    assert_eq!(sends.load(Ordering::SeqCst), 1);
    assert!(
        f.authority()
            .recover_fresh_create(
                &identity(),
                &[],
                &target.instance,
                "create-key",
                "unique prompt"
            )
            .is_err()
    );
}
