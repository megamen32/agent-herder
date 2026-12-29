#![cfg(any(target_os = "linux", target_os = "macos"))]
use axum::Router;
use herder::{
    application::{
        scoped_stop::{
            BoundedFreshRootCreate, BoundedNativeHandoff, BoundedNativeInterrupt, InterruptAttempt,
            ScopeGenerationIssuer, ScopedAuthority, create_prompt::NoAdditionalGrant,
            create_recovery::RecoveredCreate, mcp_create::ScopedCreateApplication,
            mcp_stop::ScopedStopApplication, mcp_task_server::ScopedTaskServer,
            task_reconcile::ScopedReceiptReconciler,
        },
        target::{RegistryUnavailable, SessionRefIssuer},
        target_gate::acquire_pinned,
    },
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
    },
    domain::{
        adapter::{
            Admission, DispatchPlan, NativeReceipt, NativeSessionReader, Observation, ReadError,
            RequestKey, SessionActivity, SessionSnapshot, SubmitError,
        },
        address::{
            Authorization, Availability, Capability, CapabilityVersion, InstanceRef, NodeRef,
            SessionAddress, SessionRef, Support,
        },
    },
    mcp::{
        catalog::{Request, Session},
        transport::{ApplicationFuture, ApplicationPort},
    },
    store::Writer,
};
use rmcp::{
    model::CallToolResult,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde_json::{Value, json};
use std::{
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::sync::Semaphore;

struct HeldReads {
    entered: Semaphore,
    release: Semaphore,
    create: Arc<dyn ApplicationPort>,
    stop: Arc<dyn ApplicationPort>,
}

struct TestCleanup {
    app: Arc<HeldReads>,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for TestCleanup {
    fn drop(&mut self) {
        self.app.release.add_permits(4);
        self.server.abort();
    }
}

impl ApplicationPort for HeldReads {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if matches!(request, Request::Session(Session::Messages { .. })) {
                self.entered.add_permits(1);
                self.release.acquire().await.unwrap().forget();
                return Some(CallToolResult::structured(json!({"messages":[]})));
            }
            if matches!(request, Request::Session(Session::Resolve { .. })) {
                return Some(CallToolResult::structured(
                    json!({"session_ref":"session:registered-opencode"}),
                ));
            }
            if matches!(request, Request::Stop(_)) {
                self.stop.call(identity, request).await
            } else {
                self.create.call(identity, request).await
            }
        })
    }
}

struct NativeFixture {
    instance: InstanceRef,
    starts: AtomicUsize,
    turns: AtomicUsize,
    interrupts: AtomicUsize,
}
impl BoundedNativeInterrupt for NativeFixture {
    fn interrupt_exact(&self, _: &SessionAddress, _: &str) -> InterruptAttempt {
        self.interrupts.fetch_add(1, Ordering::SeqCst);
        InterruptAttempt::DefinitelyNotSent
    }
}
impl BoundedFreshRootCreate for NativeFixture {
    fn instance(&self) -> &InstanceRef {
        &self.instance
    }

    fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
        self.starts.fetch_add(1, Ordering::SeqCst);
        Ok(SessionAddress {
            instance: self.instance.clone(),
            native_session_id: "fixture-native-c".into(),
        })
    }
}
impl SessionRefIssuer for NativeFixture {
    fn issue(&self) -> Result<SessionRef, RegistryUnavailable> {
        Ok(SessionRef("session:fixture-c".into()))
    }
}
impl ScopeGenerationIssuer for NativeFixture {
    fn issue(&self) -> Result<String, ()> {
        Ok("fixture-scope".into())
    }
}
impl NativeSessionReader for NativeFixture {
    async fn snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        Ok(SessionSnapshot {
            address: target.clone(),
            activity: SessionActivity::Idle,
            human_stop: false,
            capabilities: vec![Capability {
                name: "deliver.start".into(),
                version: CapabilityVersion {
                    adapter_version: "fixture".into(),
                    capability_version: "1".into(),
                },
                supported: Support::Supported,
                available: Availability::Available,
                authorized: Authorization::Authorized,
            }],
        })
    }
    async fn reconcile(&self, receipt: &NativeReceipt) -> Result<Observation, ReadError> {
        Ok(Observation::Confirmed {
            receipt: receipt.clone(),
        })
    }
}
impl BoundedNativeHandoff for NativeFixture {
    fn submit_bounded(
        &self,
        plan: DispatchPlan,
        _: &str,
        _: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.turns.fetch_add(1, Ordering::SeqCst);
        Ok(Admission {
            warning: None,
            receipt: NativeReceipt {
                target: plan.target,
                native_id: "fixture-turn-c".into(),
            },
        })
    }
}

fn authority(root: &Path) -> ScopedAuthority {
    use rusqlite::functions::FunctionFlags;
    let db = root.join("state.db");
    let gate = root.join("gate");
    drop(Writer::create_file(&db).unwrap());
    let connection = rusqlite::Connection::open(&db).unwrap();
    connection
        .create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(1),
        )
        .unwrap();
    connection
        .execute_batch(include_str!("../../herder/src/store/migration_v1_v2.sql"))
        .unwrap();
    connection
        .execute_batch(include_str!("../../herder/src/store/migration_v2_v3.sql"))
        .unwrap();
    drop(connection);
    let file = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&gate)
        .unwrap();
    let metadata = file.metadata().unwrap();
    let lock = acquire_pinned(&gate, metadata.dev(), metadata.ino()).unwrap();
    assert!(
        Writer::open_file(&db)
            .unwrap()
            .initialize_fresh_stop_authority(&lock, "fixture", "now")
            .unwrap()
    );
    ScopedAuthority::new(db, gate, "fixture".into()).unwrap()
}

async fn call(endpoint: &str, name: &str, arguments: Value) -> Value {
    let response = rpc(
        endpoint,
        "tools/call",
        name,
        json!({"name":name,"arguments":arguments}),
    )
    .await;
    assert!(response.get("error").is_none(), "{response}");
    response["result"]["structuredContent"].clone()
}

async fn rpc(endpoint: &str, method: &str, name: &str, mut params: Value) -> Value {
    let capabilities = if method == "tasks/get" {
        json!({"extensions":{"io.modelcontextprotocol/tasks":{}}})
    } else {
        json!({})
    };
    params["_meta"] = json!({
        "io.modelcontextprotocol/protocolVersion":"2026-07-28",
        "io.modelcontextprotocol/clientCapabilities":capabilities
    });
    let response = reqwest::Client::new()
        .post(endpoint)
        .header("accept", "application/json, text/event-stream")
        .header("mcp-method", method)
        .header("mcp-name", name)
        .header("mcp-protocol-version", "2026-07-28")
        .json(&json!({"jsonrpc":"2.0","id":1,"method":method,"params":params}))
        .send()
        .await
        .unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    assert!(status.is_success(), "{method}: {status} {body}");
    serde_json::from_str(&body).unwrap()
}

#[tokio::test]
async fn canonical_create_waits_for_owner_capacity() {
    let root = tempfile::tempdir().unwrap();
    std::fs::set_permissions(root.path(), std::fs::Permissions::from_mode(0o700)).unwrap();
    let authority = Arc::new(authority(root.path()));
    let principal = PrincipalId("fixture-owner".into());
    let identity = ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: principal.clone(),
        }),
        None,
    );
    let instance = InstanceRef {
        node: NodeRef("fixture-node".into()),
        instance_id: "codex-test".into(),
    };
    let grant = |resource, action| Grant {
        principal: principal.clone(),
        resource,
        action,
    };
    let grants = vec![
        grant(
            PrivateResource::Resource(format!(
                "instance:{}",
                serde_json::to_string(&instance).unwrap()
            )),
            Action::Write,
        ),
        grant(
            PrivateResource::Session(SessionRef("session:fixture-c".into())),
            Action::Write,
        ),
        grant(
            PrivateResource::Session(SessionRef("session:fixture-c".into())),
            Action::Read,
        ),
    ];
    let native = Arc::new(NativeFixture {
        instance,
        starts: AtomicUsize::new(0),
        turns: AtomicUsize::new(0),
        interrupts: AtomicUsize::new(0),
    });
    let create = Arc::new(
        ScopedCreateApplication::new(
            authority.clone(),
            "codex-test".into(),
            grants.clone(),
            native.clone(),
            native.clone(),
            native.clone(),
            native.clone(),
            native.clone(),
            Arc::new(NoAdditionalGrant),
            "9999-12-31T23:59:59Z".into(),
        )
        .unwrap(),
    );
    let app = Arc::new(HeldReads {
        entered: Semaphore::new(0),
        release: Semaphore::new(0),
        create: create.clone(),
        stop: Arc::new(ScopedStopApplication::new_with_interrupt(
            (*authority).clone(),
            native.instance.clone(),
            grants.clone(),
            native.clone(),
        )),
    });
    let reconciler = Arc::new(ScopedReceiptReconciler::new(
        authority.clone(),
        native.clone(),
    ));
    let sibling = ScopedTaskServer::new(identity.clone(), vec![], authority.clone(), app.clone());
    let mut handler =
        ScopedTaskServer::new(identity.clone(), grants.clone(), authority, app.clone())
            .with_request_limit(4)
            .with_reconciler(reconciler)
            .with_saturated_stop_hold()
            .with_create_queue(create);
    let node = Arc::new(Semaphore::new(8));
    handler.set_node_slots(node.clone());
    let service = StreamableHttpService::new(
        move || Ok(handler.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, Router::new().nest_service("/mcp", service))
            .await
            .unwrap()
    });
    let cleanup = TestCleanup {
        app: app.clone(),
        server,
    };
    let reads: Vec<_> = (0..4)
        .map(|_| {
            let endpoint = endpoint.clone();
            tokio::spawn(async move {
                call(
                    &endpoint,
                    "session_messages",
                    json!({"session_ref":"session:fixture"}),
                )
                .await
            })
        })
        .collect();
    tokio::time::timeout(Duration::from_secs(10), app.entered.acquire_many(4))
        .await
        .unwrap()
        .unwrap()
        .forget();
    assert_eq!(node.available_permits(), 4);
    let input = json!({"instance_ref":"codex-test","request_key":"under-pressure","prompt":"inert fixture","on_complete":"none"});
    let response = tokio::time::timeout(
        Duration::from_secs(2),
        call(&endpoint, "session_create", input.clone()),
    )
    .await
    .unwrap();
    let duplicate = call(&endpoint, "session_create", input.clone()).await;
    assert_eq!(response, duplicate);
    let mut conflicting = input.clone();
    conflicting["prompt"] = json!("different fixture input");
    let rejected = call(&endpoint, "session_create", conflicting).await;
    assert_eq!(rejected["code"], "idempotency_conflict", "{rejected}");
    assert_eq!(rejected["effect"], "none");
    assert_eq!(response["state"], "queued", "{response}");
    let task = response["task_ref"].as_str().unwrap();
    assert!(task.starts_with("create-operation:"));
    assert!(!sibling.has_task(task).unwrap());
    let gate_path = root.path().join("gate");
    let gate_identity = std::fs::metadata(&gate_path).unwrap();
    let reopened = ScopedAuthority::new(
        root.path().join("state.db"),
        gate_path.clone(),
        "fixture".into(),
    )
    .unwrap();
    let recover = |prompt| {
        reopened
            .recover_fresh_create(
                &identity,
                &grants,
                &native.instance,
                "under-pressure",
                prompt,
            )
            .unwrap()
    };
    // The reopened authority has no access to the transport's reserved key.
    // The queued acknowledgement must bind the payload before native intent.
    assert_eq!(recover("inert fixture"), RecoveredCreate::Missing);
    assert_eq!(
        recover("different fixture input"),
        RecoveredCreate::Conflict
    );
    let database = rusqlite::Connection::open(root.path().join("state.db")).unwrap();
    let native_intents: i64 = database
        .query_row(
            "SELECT count(*) FROM intents WHERE request_key='under-pressure'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(native_intents, 0);
    let writer = acquire_pinned(&gate_path, gate_identity.dev(), gate_identity.ino()).unwrap();
    let pending = rpc(&endpoint, "tasks/get", task, json!({"taskId":task})).await;
    assert_eq!(pending["result"]["status"], "working", "{pending}");
    drop(writer);
    assert_eq!(native.starts.load(Ordering::SeqCst), 0);
    assert_eq!(node.available_permits(), 4);
    let resolved = call(
        &endpoint,
        "session_resolve",
        json!({"node_ref":"fixture-node","harness":"opencode","native_session_id":"fixture-open"}),
    )
    .await;
    assert_eq!(resolved["session_ref"], "session:registered-opencode");
    app.release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(3), async {
        while native.turns.load(Ordering::SeqCst) != 1 {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap();
    app.release.add_permits(3);
    for read in reads {
        assert_eq!(read.await.unwrap()["messages"], json!([]));
    }
    let recovered = tokio::time::timeout(Duration::from_secs(3), async {
        loop {
            let r = rpc(&endpoint, "tasks/get", task, json!({"taskId":task})).await;
            if r["result"]["status"] == "completed" {
                break r;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert_eq!(
        recovered.pointer("/result/result/structuredContent/create/session_ref"),
        Some(&json!("session:fixture-c")),
        "{recovered}"
    );
    let repeated = call(&endpoint, "session_create", input).await;
    assert_eq!(
        repeated["create"]["session_ref"], "session:fixture-c",
        "{repeated}"
    );
    assert_eq!(native.starts.load(Ordering::SeqCst), 1);
    assert_eq!(native.turns.load(Ordering::SeqCst), 1);
    drop(node.clone().acquire_many_owned(8).await.unwrap());
    let writer = acquire_pinned(&gate_path, gate_identity.dev(), gate_identity.ino()).unwrap();
    let conflict = call(&endpoint, "session_create", json!({
        "instance_ref":"codex-test","request_key":"under-pressure","prompt":"changed after completion","on_complete":"none"
    })).await;
    assert_eq!(conflict["code"], "idempotency_conflict", "{conflict}");
    assert_eq!(conflict["effect"], "none");
    drop(writer);
    let child: String = database
        .query_row(
            "SELECT task_id FROM intents WHERE target='session:fixture-c' AND state='confirmed'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    let active = node.clone().acquire_many_owned(8).await.unwrap();
    let queued = call(&endpoint, "session_create", json!({
        "instance_ref":"codex-test","request_key":"under-pressure","prompt":"inert fixture","on_complete":"none"
    })).await;
    assert_eq!(queued["task_ref"], task, "{queued}");
    let writer = acquire_pinned(&gate_path, gate_identity.dev(), gate_identity.ino()).unwrap();
    drop(active);
    tokio::time::timeout(Duration::from_secs(2), async {
        while node.available_permits() == 8 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("queued worker must acquire capacity while the writer gate is held");
    let poll = tokio::time::timeout(
        Duration::from_secs(2),
        rpc(&endpoint, "tasks/get", &child, json!({"taskId":child})),
    )
    .await;
    drop(writer);
    let poll = poll.expect("confirmed receipt polling must not wait for the writer gate");
    assert_eq!(
        poll.pointer("/result/result/structuredContent/native_receipt_id"),
        Some(&json!("fixture-turn-c")),
        "{poll}"
    );
    assert_eq!(native.starts.load(Ordering::SeqCst), 1);
    assert_eq!(native.turns.load(Ordering::SeqCst), 1);
    let active = node.clone().acquire_many_owned(8).await.unwrap();
    let stop = call(
        &endpoint,
        "session_stop",
        json!({"session_ref":"session:fixture-c","request_key":"fixture-stop-c"}),
    )
    .await;
    assert_eq!(stop["hold"], "active", "{stop}");
    assert_ne!(stop["native_interrupt"], "acknowledged", "{stop}");
    assert_eq!(native.interrupts.load(Ordering::SeqCst), 0);
    let hold: bool = database.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_holds WHERE scope_ref='session:session:fixture-c' AND released_at IS NULL)", [], |row| row.get(0)).unwrap();
    assert!(hold);
    drop(active);
    drop(cleanup);
}
