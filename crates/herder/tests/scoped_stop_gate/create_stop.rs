use super::*;

struct BlockedCreator {
    instance: InstanceRef,
    ready: mpsc::SyncSender<()>,
    proceed: std::sync::Mutex<mpsc::Receiver<()>>,
    calls: Arc<AtomicUsize>,
}

impl BoundedFreshRootCreate for BlockedCreator {
    fn instance(&self) -> &InstanceRef {
        &self.instance
    }
    fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.ready.send(()).unwrap();
        self.proceed.lock().unwrap().recv().unwrap();
        Ok(address())
    }
}

#[test]
fn stop_during_native_create_prevents_scope_commit_and_never_redispatches() {
    let f = Fixture::new();
    let (ready_tx, ready_rx) = mpsc::sync_channel(0);
    let (go_tx, go_rx) = mpsc::sync_channel(0);
    let calls = Arc::new(AtomicUsize::new(0));
    let create_calls = calls.clone();
    let db = f.db.clone();
    let gate = f.gate.clone();
    let creator = std::thread::spawn(move || {
        ScopedAuthority::new(db, gate, "authority-1".into())
            .unwrap()
            .create_fresh_root(
                &identity(),
                &grants(),
                &BlockedCreator {
                    instance: address().instance,
                    ready: ready_tx,
                    proceed: std::sync::Mutex::new(go_rx),
                    calls: create_calls,
                },
                &Issuer,
                &Generation,
                CreateRequest {
                    intent_id: "create",
                    task_id: "create-task",
                    request_key: "create-key",
                    specification: "isolated",
                    now: "now",
                    retain_until: "later",
                },
            )
            .unwrap()
    });
    ready_rx.recv().unwrap();
    let stop_authority = f.authority();
    let (stop_tx, stop_rx) = mpsc::sync_channel(1);
    let stopper = std::thread::spawn(move || {
        stop_tx
            .send(stop_authority.stop(&identity(), &grants(), "global", "stop", "now"))
            .unwrap();
    });
    // Native creation holds its durable claim, not the global write gate.
    // Establish STOP before releasing the native reply instead of racing two
    // threads for the commit gate and accepting whichever happens to win.
    assert_eq!(
        stop_rx
            .recv_timeout(std::time::Duration::from_secs(3))
            .unwrap()
            .unwrap(),
        StopDisposition::HeldBeforeHandoff
    );
    stopper.join().unwrap();
    let db = Connection::open(&f.db).unwrap();
    let count:i64=db.query_row("SELECT (SELECT count(*) FROM session_bindings)+(SELECT count(*) FROM humanstop_sessions)+(SELECT count(*) FROM humanstop_scopes)",[],|r|r.get(0)).unwrap();
    assert_eq!(count, 0);
    drop(db);
    go_tx.send(()).unwrap();
    assert_eq!(creator.join().unwrap(), CreateResult::Unknown);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    let db = Connection::open(&f.db).unwrap();
    let result:(i64,i64,i64)=db.query_row("SELECT (SELECT count(*) FROM session_bindings WHERE session_ref='issued'),(SELECT count(*) FROM humanstop_sessions WHERE session_ref='issued' AND scope_generation='scope-1'),(SELECT count(*) FROM humanstop_scopes WHERE session_ref='issued')",[],|r|Ok((r.get(0)?,r.get(1)?,r.get(2)?))).unwrap();
    assert_eq!(result, (0, 0, 0));
    let state: String = db
        .query_row(
            "SELECT state FROM intents WHERE intent_id='create'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "unknown");
    let held: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE scope_ref='global' AND released_at IS NULL)", [], |r| r.get(0)).unwrap();
    assert!(held);
    drop(db);

    // Model an authorized release in this private fixture. Even without the
    // hold, reopening the exact durable key cannot dispatch native create again.
    let meta = fs::metadata(&f.gate).unwrap();
    let gate = acquire_pinned(&f.gate, meta.dev(), meta.ino()).unwrap();
    let writer = Connection::open(&f.db).unwrap();
    let version: i64 = writer
        .pragma_query_value(None, "user_version", |r| r.get(0))
        .unwrap();
    writer
        .create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            move |_| Ok(version),
        )
        .unwrap();
    assert_eq!(
        writer
            .execute(
                "UPDATE humanstop_holds SET released_at='later' WHERE scope_ref='global'",
                []
            )
            .unwrap(),
        1
    );
    drop(writer);
    drop(gate);
    let retry = RefusesBeforeWrite(address().instance, AtomicUsize::new(0));
    assert_eq!(
        f.authority()
            .create_fresh_root(
                &identity(),
                &grants(),
                &retry,
                &Issuer,
                &Generation,
                CreateRequest {
                    intent_id: "create",
                    task_id: "create-task",
                    request_key: "create-key",
                    specification: "isolated",
                    now: "now",
                    retain_until: "later",
                },
            )
            .unwrap(),
        CreateResult::Existing
    );
    assert_eq!(retry.1.load(Ordering::SeqCst), 0);
    let db = Connection::open(&f.db).unwrap();
    let state: String = db
        .query_row(
            "SELECT state FROM intents WHERE intent_id='create'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "unknown");
}

#[test]
fn only_one_unsettled_handoff_per_session_is_claimed() {
    let f = Fixture::new();
    create(&f);
    let p = plan();
    f.prepare("first", "k", &p);
    f.prepare("next", "next-key", &p);
    let a = address();
    let first = binding(&a, "first", "k");
    let next = binding(&a, "next", "next-key");
    assert!(
        f.authority()
            .claim(
                &identity(),
                &grants(),
                &first,
                "scope-1",
                &p,
                "message",
                "now"
            )
            .unwrap()
    );
    assert!(
        !f.authority()
            .claim(
                &identity(),
                &grants(),
                &next,
                "scope-1",
                &p,
                "message",
                "now"
            )
            .unwrap()
    );
    let control = Control {
        calls: Arc::new(AtomicUsize::new(0)),
        db: f.db.clone(),
        ready: None,
        proceed: None,
    };
    assert!(matches!(
        f.authority()
            .handoff(
                &identity(),
                &grants(),
                &first,
                "scope-1",
                p.clone(),
                "message",
                "now",
                &control
            )
            .unwrap(),
        DurableDispatch::Admitted(_)
    ));
    assert!(
        f.authority()
            .claim(
                &identity(),
                &grants(),
                &next,
                "scope-1",
                &p,
                "message",
                "now"
            )
            .unwrap()
    );
}

#[test]
fn global_hold_before_create_blocks_native_creation_and_intent() {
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
    assert_eq!(
        f.authority()
            .stop(&identity(), &grants(), "global", "manual", "now")
            .unwrap(),
        StopDisposition::HeldBeforeHandoff
    );
    let creator = CountingCreator {
        instance: address().instance,
        calls: AtomicUsize::new(0),
    };
    let result = f.authority().create_fresh_root(
        &identity(),
        &grants(),
        &creator,
        &Issuer,
        &Generation,
        CreateRequest {
            intent_id: "create",
            task_id: "create-task",
            request_key: "create-key",
            specification: "isolated",
            now: "now",
            retain_until: "later",
        },
    );
    assert_eq!(result, Err(GateError::Invalid));
    assert_eq!(creator.calls.load(Ordering::SeqCst), 0);
    let db = Connection::open(&f.db).unwrap();
    let count: i64 = db
        .query_row("SELECT count(*) FROM intents", [], |r| r.get(0))
        .unwrap();
    assert_eq!(count, 0);
}

#[test]
fn definitely_not_sent_is_durable_and_allows_a_new_key() {
    let f = Fixture::new();
    create(&f);
    let a = address();
    let p = plan();
    let old = binding(&a, "not-sent", "old-key");
    f.prepare(old.intent_id, old.request_key, &p);
    assert!(
        f.authority()
            .claim(&identity(), &grants(), &old, "scope-1", &p, "message", "t")
            .unwrap()
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let control = NotSent {
        calls: calls.clone(),
    };
    let outcome = f
        .authority()
        .handoff(
            &identity(),
            &grants(),
            &old,
            "scope-1",
            p.clone(),
            "message",
            "t",
            &control,
        )
        .unwrap();
    assert_eq!(outcome, DurableDispatch::DefinitelyNotSent(Some("fixture refused before write".into())));
    let db = Connection::open(&f.db).unwrap();
    let (state, diagnostic): (String, Option<String>) = db.query_row("SELECT i.state,t.result_json FROM intents i JOIN tasks t ON t.task_id=i.task_id WHERE i.intent_id=?1", [old.intent_id], |r| Ok((r.get(0)?,r.get(1)?))).unwrap();
    assert_eq!(
        state, "rejected",
        "outcome={outcome:?}, diagnostic={diagnostic:?}"
    );
    let diagnostic = diagnostic.expect("durable diagnostic");
    assert!(
        diagnostic.contains("definitely_not_sent")
            && diagnostic.contains("fixture refused before write"),
        "{diagnostic}"
    );
    drop(db);
    assert!(
        !f.authority()
            .claim(&identity(), &grants(), &old, "scope-1", &p, "message", "t")
            .unwrap()
    );
    assert_eq!(
        f.authority()
            .handoff(
                &identity(),
                &grants(),
                &old,
                "scope-1",
                p.clone(),
                "message",
                "t",
                &control
            )
            .unwrap(),
        DurableDispatch::NotClaimed
    );
    let new = binding(&a, "new-intent", "new-key");
    f.prepare(new.intent_id, new.request_key, &p);
    assert!(
        f.authority()
            .claim(&identity(), &grants(), &new, "scope-1", &p, "message", "t")
            .unwrap()
    );
    assert_eq!(
        f.authority()
            .handoff(
                &identity(),
                &grants(),
                &new,
                "scope-1",
                p.clone(),
                "message",
                "t",
                &control
            )
            .unwrap(),
        DurableDispatch::DefinitelyNotSent(Some("fixture refused before write".into()))
    );
    assert_eq!(calls.load(Ordering::SeqCst), 2);
}

#[tokio::test]
async fn mcp_stop_wire_holds_only_authorized_scoped_session() {
    use herder::{
        application::scoped_stop::mcp_stop::ScopedStopApplication, mcp::transport::NativeServer,
    };
    use rmcp::ServiceExt;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    async fn stop(
        identity: ConnectionIdentity,
        app: Arc<ScopedStopApplication>,
        session: &str,
    ) -> Value {
        let server = NativeServer::with_connection_identity(identity, app);
        let (client, io) = tokio::io::duplex(65536);
        let task =
            tokio::spawn(async move { server.serve(io).await.unwrap().waiting().await.unwrap() });
        let (read, mut write) = tokio::io::split(client);
        let mut lines = BufReader::new(read).lines();
        let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"},"principal":"alice"});
        let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"_meta":meta,"name":"session_stop","arguments":{"session_ref":session,"request_key":"stop-key"}}});
        write
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let response = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        drop(write);
        drop(lines);
        task.await.unwrap();
        response
    }
    let f = Fixture::new();
    create(&f);
    let p = plan();
    f.prepare("intent", "key", &p);
    let app = Arc::new(ScopedStopApplication::new(
        f.authority(),
        address().instance,
        grants(),
    ));
    let bob = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId("bob".into()),
        }),
        None,
    );
    let denied = stop(bob, app.clone(), "issued").await;
    assert_eq!(
        denied["result"]["structuredContent"]["code"],
        "unauthorized"
    );
    let db = Connection::open(&f.db).unwrap();
    assert_eq!(
        db.query_row("SELECT count(*) FROM humanstop_holds", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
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
    let mut imported_grants = grants();
    imported_grants.push(Grant {
        principal: PrincipalId("alice".into()),
        resource: PrivateResource::Session(SessionRef("imported".into())),
        action: Action::Write,
    });
    let imported_app = Arc::new(ScopedStopApplication::new(
        f.authority(),
        address().instance,
        imported_grants,
    ));
    let imported = stop(identity(), imported_app, "imported").await;
    assert_eq!(
        imported["result"]["structuredContent"]["code"],
        "scope_unavailable"
    );
    assert_eq!(
        db.query_row("SELECT count(*) FROM humanstop_holds", [], |r| r
            .get::<_, i64>(0))
            .unwrap(),
        0
    );
    let accepted = stop(identity(), app, "issued").await;
    assert_eq!(accepted["result"]["structuredContent"]["hold"], "active");
    assert_eq!(
        accepted["result"]["structuredContent"]["native_interrupt"],
        "not_attempted_no_known_handoff"
    );
    let target = address();
    let first_binding = binding(&target, "intent", "key");
    assert!(
        !f.authority()
            .claim(
                &identity(),
                &grants(),
                &first_binding,
                "scope-1",
                &p,
                "message",
                "now"
            )
            .unwrap()
    );
    assert_eq!(db.query_row("SELECT count(*) FROM humanstop_holds WHERE scope_ref='session:issued' AND released_at IS NULL",[],|r|r.get::<_,i64>(0)).unwrap(),1);

    let f2 = Fixture::new();
    create(&f2);
    f2.prepare("after", "k", &p);
    let target = address();
    let sent = binding(&target, "after", "k");
    assert!(
        f2.authority()
            .claim(
                &identity(),
                &grants(),
                &sent,
                "scope-1",
                &p,
                "message",
                "now"
            )
            .unwrap()
    );
    let calls = Arc::new(AtomicUsize::new(0));
    let control = Control {
        calls: calls.clone(),
        db: f2.db.clone(),
        ready: None,
        proceed: None,
    };
    assert!(matches!(
        f2.authority()
            .handoff(
                &identity(),
                &grants(),
                &sent,
                "scope-1",
                p.clone(),
                "message",
                "now",
                &control
            )
            .unwrap(),
        DurableDispatch::Admitted(_)
    ));
    let app = Arc::new(ScopedStopApplication::new(
        f2.authority(),
        target.instance,
        grants(),
    ));
    let stopped = stop(identity(), app, "issued").await;
    assert_eq!(
        stopped["result"]["structuredContent"]["native_interrupt"],
        "required_or_reconcile"
    );
    assert_eq!(calls.load(Ordering::SeqCst), 1);
}
