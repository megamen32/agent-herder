#![allow(dead_code)]
#![cfg(target_os = "linux")]
//! Parallel delivery behaviour of the scoped authority and the MCP deliver
//! application: ten concurrent sessions, one hung adapter, idempotent request
//! keys, durable receipts and honest diagnostics.
use herder::{
    application::{
        scoped_stop::{
            BoundedFreshRootCreate, BoundedNativeHandoff, ScopeGenerationIssuer, ScopedAuthority,
            mcp_deliver::ScopedDeliverApplication,
        },
        target::{CreateRequest, CreateResult, RegistryUnavailable, SessionRefIssuer},
        target_gate::acquire_pinned,
    },
    auth::identity::{
        Action, Caller, ConnectionIdentity, Grant, PrincipalId, PrivateResource, VerifiedPrincipal,
    },
    domain::{
        adapter::{
            Admission, DispatchPlan, NativeReceipt, NativeSessionReader, Observation, ReadError,
            RequestKey, SendMode, SessionActivity, SessionSnapshot, SubmitError,
        },
        address::{
            Authorization, Availability, Capability, CapabilityVersion, InstanceRef, NodeRef,
            SessionAddress, SessionRef, Support,
        },
    },
    mcp::{catalog, transport::ApplicationPort},
    store::Writer,
};
use rusqlite::{Connection, functions::FunctionFlags};
use std::{
    fs::{self, OpenOptions},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
        mpsc,
    },
    time::{SystemTime, UNIX_EPOCH},
};

const INSTANCE: &str = "isolated";
const PRINCIPAL: &str = "alice";

struct Fixture {
    root: PathBuf,
    db: PathBuf,
    gate: PathBuf,
    gate_dev: u64,
    gate_ino: u64,
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "herder-parallel-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
        let db = root.join("state.db");
        let gate = root.join("gate");
        drop(Writer::create_file(&db).unwrap());
        let mut c = Connection::open(&db).unwrap();
        c.pragma_update(None, "foreign_keys", true).unwrap();
        c.create_scalar_function(
            "herder_writer_version",
            0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(1),
        )
        .unwrap();
        let t = c.transaction().unwrap();
        t.execute_batch(include_str!("../src/store/migration_v1_v2.sql"))
            .unwrap();
        t.commit().unwrap();
        let t = c.transaction().unwrap();
        t.execute_batch(include_str!("../src/store/migration_v2_v3.sql"))
            .unwrap();
        t.commit().unwrap();
        drop(c);
        let file = OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&gate)
            .unwrap();
        let meta = file.metadata().unwrap();
        let guard = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
        let mut writer = Writer::open_file(&db).unwrap();
        assert!(
            writer
                .initialize_fresh_stop_authority(&guard, "authority-1", "now")
                .unwrap()
        );
        drop(writer);
        drop(guard);
        drop(file);
        let gm = fs::symlink_metadata(&gate).unwrap();
        Self {
            root,
            db,
            gate,
            gate_dev: gm.dev(),
            gate_ino: gm.ino(),
        }
    }
    fn authority(&self) -> ScopedAuthority {
        ScopedAuthority::new(self.db.clone(), self.gate.clone(), "authority-1".into()).unwrap()
    }
}

fn instance() -> &'static InstanceRef {
    static INSTANCE: std::sync::OnceLock<InstanceRef> = std::sync::OnceLock::new();
    INSTANCE.get_or_init(|| InstanceRef {
        node: NodeRef("node".into()),
        instance_id: INSTANCE_ID.into(),
    })
}
const INSTANCE_ID: &str = "isolated";

fn identity() -> ConnectionIdentity {
    ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId(PRINCIPAL.into()),
        }),
        None,
    )
}
fn grants(session: &str) -> Vec<Grant> {
    let mut grants = vec![
        Grant {
            principal: PrincipalId(PRINCIPAL.into()),
            resource: PrivateResource::Resource("humanstop:global".into()),
            action: Action::Write,
        },
        Grant {
            principal: PrincipalId(PRINCIPAL.into()),
            resource: PrivateResource::Resource(format!(
                "instance:{}",
                serde_json::to_string(instance()).unwrap()
            )),
            action: Action::Write,
        },
    ];
    if !session.is_empty() {
        grants.push(Grant {
            principal: PrincipalId(PRINCIPAL.into()),
            resource: PrivateResource::Session(SessionRef(session.into())),
            action: Action::Write,
        });
        grants.push(Grant {
            principal: PrincipalId(PRINCIPAL.into()),
            resource: PrivateResource::Session(SessionRef(session.into())),
            action: Action::Read,
        });
    }
    grants
}

/// One fresh root per call, so ten sessions get ten durable bindings.
struct Issuer(AtomicUsize);
impl SessionRefIssuer for Issuer {
    fn issue(&self) -> Result<SessionRef, RegistryUnavailable> {
        let n = self.0.fetch_add(1, Ordering::SeqCst);
        Ok(SessionRef(format!("session-{n}")))
    }
}
struct Generation(AtomicUsize);
impl ScopeGenerationIssuer for Generation {
    fn issue(&self) -> Result<String, ()> {
        let n = self.0.fetch_add(1, Ordering::SeqCst);
        Ok(format!("scope-{n}"))
    }
}
struct Creator(AtomicUsize);
impl BoundedFreshRootCreate for Creator {
    fn instance(&self) -> &InstanceRef {
        instance()
    }
    fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
        let n = self.0.fetch_add(1, Ordering::SeqCst);
        Ok(SessionAddress {
            instance: instance().clone(),
            native_session_id: format!("native-{n}"),
        })
    }
}

/// Create `count` fresh roots and return their session references.
fn create_sessions(f: &Arc<Fixture>, count: usize) -> Vec<String> {
    let issuer = Issuer(AtomicUsize::new(0));
    let generations = Generation(AtomicUsize::new(0));
    let creator = Creator(AtomicUsize::new(0));
    let mut sessions = Vec::new();
    for index in 0..count {
        let result = f
            .authority()
            .create_fresh_root(
                &identity(),
                &grants(""),
                &creator,
                &issuer,
                &generations,
                CreateRequest {
                    intent_id: &format!("create-{index}"),
                    task_id: &format!("create-task-{index}"),
                    request_key: &format!("create-key-{index}"),
                    specification: "isolated",
                    now: "now",
                    retain_until: "later",
                },
            )
            .unwrap();
        match result {
            CreateResult::Created(session) => sessions.push(session.0),
            other => panic!("create must produce one session: {other:?}"),
        }
    }
    sessions
}

/// A reader that reports every registered session as idle.
struct Reader;
impl NativeSessionReader for Reader {
    async fn snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        Ok(SessionSnapshot {
            address: target.clone(),
            human_stop: false,
            activity: SessionActivity::Idle,
            capabilities: vec![capability("deliver.start"), capability("deliver.queue")],
        })
    }
    async fn reconcile(&self, _receipt: &NativeReceipt) -> Result<Observation, ReadError> {
        Err(ReadError("fixture".into()))
    }
}
fn capability(name: &str) -> Capability {
    Capability {
        name: name.into(),
        version: CapabilityVersion {
            adapter_version: "fixture-1".into(),
            capability_version: "1".into(),
        },
        supported: Support::Supported,
        available: Availability::Available,
        authorized: Authorization::Authorized,
    }
}

/// Counts native submissions and can hold one session inside the handoff.
struct Control {
    calls: Arc<AtomicUsize>,
    hung: Option<String>,
    ready: Option<mpsc::SyncSender<()>>,
    proceed: Option<Mutex<mpsc::Receiver<()>>>,
    seen: Mutex<Vec<(String, SendMode)>>,
}
impl Control {
    fn new(hung: Option<String>) -> Self {
        Self {
            calls: Arc::new(AtomicUsize::new(0)),
            hung,
            ready: None,
            proceed: None,
            seen: Mutex::new(Vec::new()),
        }
    }
    fn blocking(hung: &str) -> (Self, mpsc::Receiver<()>, mpsc::SyncSender<()>) {
        let (ready_tx, ready_rx) = mpsc::sync_channel(0);
        let (go_tx, go_rx) = mpsc::sync_channel(0);
        (
            Self {
                calls: Arc::new(AtomicUsize::new(0)),
                hung: Some(hung.into()),
                ready: Some(ready_tx),
                proceed: Some(Mutex::new(go_rx)),
                seen: Mutex::new(Vec::new()),
            },
            ready_rx,
            go_tx,
        )
    }
}
impl BoundedNativeHandoff for Control {
    fn preferred_delivery_mode(&self) -> Option<SendMode> {
        Some(SendMode::Start)
    }
    fn submit_bounded(
        &self,
        plan: DispatchPlan,
        _message: &str,
        _key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        self.seen
            .lock()
            .unwrap()
            .push((plan.target.native_session_id.clone(), plan.mode));
        if self.hung.as_deref() == Some(plan.target.native_session_id.as_str()) {
            if let Some(tx) = &self.ready {
                let _ = tx.send(());
            }
            if let Some(proceed) = &self.proceed {
                let _ = proceed.lock().unwrap().recv();
            }
        }
        Ok(Admission {
            receipt: NativeReceipt {
                target: plan.target,
                native_id: format!("turn-{}", self.calls.load(Ordering::SeqCst)),
            },
        })
    }
}

fn application(
    f: &Arc<Fixture>,
    session: &str,
    control: Arc<Control>,
) -> ScopedDeliverApplication<Reader, Control> {
    ScopedDeliverApplication::new(
        Arc::new(f.authority()),
        instance().clone(),
        grants(session),
        Arc::new(Reader),
        control,
        "later".into(),
    )
    .unwrap()
}

fn deliver_request(session: &str, key: &str, mode: catalog::DeliveryMode) -> catalog::Request {
    catalog::Request::Deliver(catalog::Deliver::Session {
        settings: None,
        session_ref: session.into(),
        message: "message".into(),
        attachments: None,
        mode,
        request_key: key.into(),
        sender: None,
        expected_turn: None,
    })
}

fn body(result: Option<rmcp::model::CallToolResult>) -> serde_json::Value {
    result
        .expect("a result")
        .structured_content
        .unwrap_or_default()
}

#[test]
fn ten_parallel_sessions_are_all_admitted() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 10);
    let control = Arc::new(Control::new(None));
    let mut handles = Vec::new();
    for (index, session) in sessions.iter().enumerate() {
        let session = session.clone();
        let key = format!("parallel-key-{index}");
        let app = application(&f, &session, control.clone());
        handles.push(std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(app.call(
                &identity(),
                deliver_request(&session, &key, catalog::DeliveryMode::Start),
            ))
        }));
    }
    let mut admitted = 0;
    for handle in handles {
        let value = body(handle.join().unwrap());
        assert!(
            value.get("_herder_delivery_task").is_some(),
            "delivery result: {value}"
        );
        admitted += 1;
    }
    assert_eq!(admitted, 10);
    assert_eq!(control.calls.load(Ordering::SeqCst), 10);
}

#[test]
fn a_hung_adapter_does_not_block_the_other_sessions() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 2);
    let (control, ready_rx, go_tx) = Control::blocking("native-0");
    let control = Arc::new(control);
    let hung_session = sessions[0].clone();
    let other_session = sessions[1].clone();
    let hung = {
        let control = control.clone();
        let session = hung_session.clone();
        let f = f.clone();
        let app = application(&f, &session, control);
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(app.call(
                &identity(),
                deliver_request(&session, "hung-key", catalog::DeliveryMode::Start),
            ))
        })
    };
    ready_rx.recv().unwrap();
    // The second session is admitted while the first one is inside its
    // bounded native handoff.
    let other = {
        let control = control.clone();
        let session = other_session.clone();
        let f = f.clone();
        let app = application(&f, &session, control);
        std::thread::spawn(move || {
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            runtime.block_on(app.call(
                &identity(),
                deliver_request(&session, "other-key", catalog::DeliveryMode::Start),
            ))
        })
    };
    let value = body(other.join().unwrap());
    assert!(
        value.get("_herder_delivery_task").is_some(),
        "the second session must not wait for the hung adapter: {value}"
    );
    go_tx.send(()).unwrap();
    let value = body(hung.join().unwrap());
    assert!(
        value.get("_herder_delivery_task").is_some(),
        "the hung session must finish: {value}"
    );
    assert_eq!(control.calls.load(Ordering::SeqCst), 2);
}

#[test]
fn the_same_request_key_delivers_only_once() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let control = Arc::new(Control::new(None));
    let app = application(&f, &session, control.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let first = runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "same-key", catalog::DeliveryMode::Start),
    ));
    let second = runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "same-key", catalog::DeliveryMode::Start),
    ));
    let first = body(first);
    let second = body(second);
    assert_eq!(
        first.get("_herder_delivery_task"),
        second.get("_herder_delivery_task"),
        "the same request key must return the same operation: {first} / {second}"
    );
    assert_eq!(control.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn the_receipt_is_readable_and_names_the_effective_delivery_mode() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let control = Arc::new(Control::new(None));
    let app = application(&f, &session, control.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "receipt-key", catalog::DeliveryMode::Start),
    ));
    let receipt = runtime.block_on(app.call(
        &identity(),
        catalog::Request::Deliver(catalog::Deliver::Receipt {
            reconcile: false,
            session_ref: session.clone(),
            request_key: "receipt-key".into(),
        }),
    ));
    let receipt = body(receipt);
    assert_eq!(receipt["found"], true, "receipt: {receipt}");
    assert_eq!(receipt["state"], "admitted", "receipt: {receipt}");
    assert_eq!(
        receipt["effective_delivery_mode"], "start",
        "receipt: {receipt}"
    );
    assert!(
        receipt["native_receipt"]["native_id"].is_string(),
        "receipt: {receipt}"
    );
}

/// A fresh authority handle over the same store proves the receipt is durable.
#[test]
fn the_receipt_survives_a_restart() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let control = Arc::new(Control::new(None));
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    {
        let app = application(&f, &session, control.clone());
        runtime.block_on(app.call(
            &identity(),
            deliver_request(&session, "restart-key", catalog::DeliveryMode::Start),
        ));
    }
    // A new application instance stands in for a restarted process.
    let restarted = ScopedDeliverApplication::new(
        Arc::new(f.authority()),
        instance().clone(),
        grants(&session),
        Arc::new(Reader),
        Arc::new(Control::new(None)),
        "later".into(),
    )
    .unwrap();
    let receipt = runtime.block_on(restarted.call(
        &identity(),
        catalog::Request::Deliver(catalog::Deliver::Receipt {
            reconcile: false,
            session_ref: session.clone(),
            request_key: "restart-key".into(),
        }),
    ));
    let receipt = body(receipt);
    assert_eq!(receipt["found"], true, "receipt after restart: {receipt}");
    assert_eq!(
        receipt["state"], "admitted",
        "receipt after restart: {receipt}"
    );
    assert_eq!(control.calls.load(Ordering::SeqCst), 1);
}

/// The adapter's capabilities decide the mode; the caller does not guess.
#[test]
fn the_delivery_mode_is_negotiated_from_the_adapter() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let control = Arc::new(Control::new(None));
    let app = application(&f, &session, control.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "queue-key", catalog::DeliveryMode::Queue),
    ));
    let seen = control.seen.lock().unwrap().clone();
    assert_eq!(seen.len(), 1, "one native submission: {seen:?}");
    assert!(
        matches!(seen[0].1, SendMode::Start | SendMode::Queue),
        "the negotiated mode must be one the adapter supports: {seen:?}"
    );
    let receipt = runtime.block_on(app.call(
        &identity(),
        catalog::Request::Deliver(catalog::Deliver::Receipt {
            reconcile: false,
            session_ref: session.clone(),
            request_key: "queue-key".into(),
        }),
    ));
    let receipt = body(receipt);
    assert_eq!(receipt["found"], true, "receipt: {receipt}");
    assert!(
        receipt["effective_delivery_mode"].is_string(),
        "the receipt must name the effective mode: {receipt}"
    );
}

/// A busy gate is an honest, retryable refusal - never an unknown outcome.
#[test]
fn a_busy_gate_is_reported_as_scope_busy() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let control = Arc::new(Control::new(None));
    let app = application(&f, &session, control.clone());
    // Hold the canonical gate exactly like an in-flight native handoff.
    let meta = fs::metadata(&f.gate).unwrap();
    let guard = acquire_pinned(&f.gate, meta.dev(), meta.ino()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let result = runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "busy-key", catalog::DeliveryMode::Start),
    ));
    let value = body(result);
    assert_eq!(
        value["code"], "scope_busy",
        "a busy gate must not be reported as an unknown outcome: {value}"
    );
    assert_eq!(value["effect"], "none", "busy diagnostic: {value}");
    assert_eq!(value["retry"], "safe_same_key", "busy diagnostic: {value}");
    assert_eq!(control.calls.load(Ordering::SeqCst), 0);
    drop(guard);
}

/// Reads never take the exclusive write gate, so one busy adapter cannot make
/// an unrelated session unreadable.
#[test]
fn reads_stay_available_while_the_gate_is_held() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let meta = fs::metadata(&f.gate).unwrap();
    let guard = acquire_pinned(&f.gate, meta.dev(), meta.ino()).unwrap();
    let authority = f.authority();
    let read = authority.resolve_session_read(
        &identity(),
        &grants(&session),
        &SessionRef(session.clone()),
        instance(),
    );
    assert!(
        read.is_ok(),
        "a read must not need the write gate: {read:?}"
    );
    drop(guard);
}

#[test]
fn the_delivery_is_admitted_as_a_durable_dispatch() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let control = Arc::new(Control::new(None));
    let app = application(&f, &session, control.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "durable-key", catalog::DeliveryMode::Start),
    ));
    let db = Connection::open(&f.db).unwrap();
    let (state, phase): (String, String) = db
        .query_row(
            "SELECT i.state, d.phase FROM intents i JOIN humanstop_dispatches d ON d.intent_id=i.intent_id WHERE i.request_key='durable-key'",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .unwrap();
    assert_eq!(state, "admitted");
    assert_eq!(phase, "finished");
    drop(db);
}

#[test]
fn an_in_flight_operation_stays_durable() {
    // The dispatched operation stays durable while the native call is in
    // flight; a lost answer therefore never repeats the delivery.
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let (control, ready_rx, go_tx) = Control::blocking("native-0");
    let control = Arc::new(control);
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let app = application(&f, &session, control.clone());
    let handle = std::thread::spawn(move || {
        runtime.block_on(app.call(
            &identity(),
            deliver_request(&session, "inflight-key", catalog::DeliveryMode::Start),
        ))
    });
    ready_rx.recv().unwrap();
    let db = Connection::open(&f.db).unwrap();
    let state: String = db
        .query_row(
            "SELECT i.state FROM intents i WHERE i.request_key='inflight-key'",
            [],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(
        state, "dispatching",
        "the in-flight operation stays durable"
    );
    drop(db);
    go_tx.send(()).unwrap();
    let value = body(handle.join().unwrap());
    assert!(
        value.get("_herder_delivery_task").is_some(),
        "result: {value}"
    );
}

#[test]
fn a_failed_dispatch_is_never_reported_as_an_unknown_outcome() {
    // A refused native submission is a definite refusal, not an unknown
    // outcome: the caller must be able to act on it.
    struct Refuse;
    impl BoundedNativeHandoff for Refuse {
        fn submit_bounded(
            &self,
            _plan: DispatchPlan,
            _message: &str,
            _key: &RequestKey,
        ) -> Result<Admission, SubmitError> {
            Err(SubmitError::DefinitelyNotSent {
                reason: "fixture refusal".into(),
            })
        }
    }
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let app = ScopedDeliverApplication::new(
        Arc::new(f.authority()),
        instance().clone(),
        grants(&session),
        Arc::new(Reader),
        Arc::new(Refuse),
        "later".into(),
    )
    .unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let value = body(runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "refused-key", catalog::DeliveryMode::Start),
    )));
    // The durable intent is the reconciliation surface: the durable task
    // record carries the concrete refusal, never an unknown outcome.
    assert!(
        value.get("_herder_delivery_task").is_some(),
        "a refused delivery still has a durable task: {value}"
    );
    let db = Connection::open(&f.db).unwrap();
    let (raw, task_status, intent_state): (String, String, String) = db
        .query_row(
            "SELECT t.result_json,t.status,i.state FROM tasks t JOIN intents i ON i.task_id=t.task_id WHERE i.request_key='refused-key'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    let result: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(result["isError"], true, "refusal: {raw}");
    assert_eq!(result["structuredContent"]["code"], "adapter_refused");
    assert_eq!(result["structuredContent"]["effect"], "none");
    assert_eq!(result["structuredContent"]["retry"], "forbidden");
    assert_eq!(task_status, "completed");
    assert_eq!(intent_state, "rejected");
    assert!(
        !raw.contains("fixture refusal"),
        "private native diagnostic leaked: {raw}"
    );
}

#[test]
fn the_create_outcome_unknown_names_its_recovery_path() {
    // The create diagnostic must tell the caller that the same request key
    // recovers the session instead of creating a second one.
    let diagnostic = serde_json::to_value(herder::error::Diagnostic::create_unknown(Some(
        "mcp-create-intent:abc".into(),
    )))
    .unwrap();
    assert_eq!(diagnostic["effect"], "unknown");
    assert_eq!(diagnostic["retry"], "safe_same_key");
    assert_eq!(diagnostic["receipt_ref"], "mcp-create-intent:abc");
}

#[test]
fn a_repeated_operation_is_recovered_not_resubmitted() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 1);
    let session = sessions[0].clone();
    let control = Arc::new(Control::new(None));
    let app = application(&f, &session, control.clone());
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap();
    let first = body(runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "recovered-key", catalog::DeliveryMode::Start),
    )));
    let second = body(runtime.block_on(app.call(
        &identity(),
        deliver_request(&session, "recovered-key", catalog::DeliveryMode::Start),
    )));
    assert_eq!(
        first.get("_herder_delivery_task"),
        second.get("_herder_delivery_task"),
        "repeated key: {first} / {second}"
    );
    assert_ne!(second["code"], "outcome_unknown", "repeated key: {second}");
    assert_eq!(control.calls.load(Ordering::SeqCst), 1);
}

#[test]
fn zz_bench_one_sequential_delivery() {
    let f = Arc::new(Fixture::new());
    let sessions = create_sessions(&f, 4);
    let control = Arc::new(Control::new(None));
    let mut lines = Vec::new();
    for (i, session) in sessions.iter().enumerate() {
        let app = application(&f, session, control.clone());
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let request = deliver_request(
            session,
            &format!("bench-key-{i}"),
            catalog::DeliveryMode::Start,
        );
        let start = std::time::Instant::now();
        let value = body(runtime.block_on(app.call(&identity(), request)));
        lines.push(format!(
            "call {} us={} task={}",
            i,
            start.elapsed().as_micros(),
            value.get("_herder_delivery_task").is_some()
        ));
    }
    // Split the cost of one Writer::open_file on THIS store (the shape deliveries use).
    let mut connect = Vec::new();
    let mut total = Vec::new();
    for _ in 0..12 {
        let start = std::time::Instant::now();
        let c = Connection::open_with_flags(&f.db, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)
            .unwrap();
        let _v: i32 = c
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        connect.push(start.elapsed().as_micros());
        drop(c);
        let start = std::time::Instant::now();
        drop(Writer::open_file(&f.db).unwrap());
        total.push(start.elapsed().as_micros());
    }
    connect.sort();
    total.sort();
    lines.push(format!(
        "connect p50={}us  open_file total p50={}us  => validate+configure p50={}us",
        connect[6],
        total[6],
        total[6] - connect[6]
    ));
    std::fs::write(f.root.join("bench_one.out"), lines.join("\n")).unwrap();
}
