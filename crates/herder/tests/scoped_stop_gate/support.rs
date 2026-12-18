use super::*;

pub(super) struct Fixture {
    pub(super) root: PathBuf,
    pub(super) db: PathBuf,
    pub(super) gate: PathBuf,
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

impl Fixture {
    pub(super) fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "herder-scoped-gate-{}-{}",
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
        t.execute_batch(include_str!("../../src/store/migration_v1_v2.sql"))
            .unwrap();
        t.commit().unwrap();
        let t = c.transaction().unwrap();
        t.execute_batch(include_str!("../../src/store/migration_v2_v3.sql"))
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
        Self { root, db, gate }
    }
    pub(super) fn migrate_v4(&self) {
        let meta = std::fs::metadata(&self.gate).unwrap();
        let guard = acquire_pinned(&self.gate, meta.dev(), meta.ino()).unwrap();
        Writer::open_file(&self.db)
            .unwrap()
            .migrate_search_v4(&guard)
            .unwrap();
    }
    pub(super) fn authority(&self) -> ScopedAuthority {
        ScopedAuthority::new(self.db.clone(), self.gate.clone(), "authority-1".into()).unwrap()
    }
    pub(super) fn prepare(&self, id: &str, key: &str, plan: &DispatchPlan) {
        let mut w = Writer::open_file(&self.db).unwrap();
        w.prepare_intent(&NewIntent {
            intent_id: id,
            task_id: &format!("task-{id}"),
            principal: "alice",
            target: "issued",
            request_key: key,
            payload_hash: &dispatch_payload_binding(plan, "message"),
            now: "now",
            retain_until: "later",
        })
        .unwrap();
    }
}

pub(super) fn address() -> SessionAddress {
    SessionAddress {
        instance: InstanceRef {
            node: NodeRef("node".into()),
            instance_id: "isolated".into(),
        },
        native_session_id: "native-root".into(),
    }
}

pub(super) fn identity() -> ConnectionIdentity {
    ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId("alice".into()),
        }),
        None,
    )
}

pub(super) fn grants() -> Vec<Grant> {
    let p = PrincipalId("alice".into());
    let instance = serde_json::to_string(&address().instance).unwrap();
    vec![
        Grant {
            principal: p.clone(),
            resource: PrivateResource::Session(SessionRef("issued".into())),
            action: Action::Write,
        },
        Grant {
            principal: p.clone(),
            resource: PrivateResource::Resource("humanstop:global".into()),
            action: Action::Write,
        },
        Grant {
            principal: p,
            resource: PrivateResource::Resource(format!("instance:{instance}")),
            action: Action::Write,
        },
    ]
}

pub(super) struct Issuer;

impl SessionRefIssuer for Issuer {
    fn issue(&self) -> Result<SessionRef, RegistryUnavailable> {
        Ok(SessionRef("issued".into()))
    }
}

pub(super) struct Generation;

impl ScopeGenerationIssuer for Generation {
    fn issue(&self) -> Result<String, ()> {
        Ok("scope-1".into())
    }
}

pub(super) struct Creator(pub(super) InstanceRef);

pub(super) struct RefusesBeforeWrite(pub(super) InstanceRef, pub(super) AtomicUsize);

impl BoundedFreshRootCreate for RefusesBeforeWrite {
    fn instance(&self) -> &InstanceRef {
        &self.0
    }
    fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
        self.1.fetch_add(1, Ordering::SeqCst);
        Err(SubmitError::DefinitelyNotSent {
            reason: "fixture before write".into(),
        })
    }
}

impl BoundedFreshRootCreate for Creator {
    fn instance(&self) -> &InstanceRef {
        &self.0
    }
    fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
        Ok(address())
    }
}

pub(super) fn create(f: &Fixture) {
    let a = address();
    assert_eq!(
        f.authority()
            .create_fresh_root(
                &identity(),
                &grants(),
                &Creator(a.instance),
                &Issuer,
                &Generation,
                CreateRequest {
                    intent_id: "create",
                    task_id: "create-task",
                    request_key: "create-key",
                    specification: "isolated",
                    now: "now",
                    retain_until: "later"
                }
            )
            .unwrap(),
        CreateResult::Created(SessionRef("issued".into()))
    );
}

pub(super) fn plan() -> DispatchPlan {
    DispatchPlan {
        target: address(),
        mode: SendMode::Start,
        expected_turn: None,
    }
}

pub(super) struct Control {
    pub(super) calls: Arc<AtomicUsize>,
    pub(super) db: PathBuf,
    pub(super) ready: Option<mpsc::SyncSender<()>>,
    pub(super) proceed: Option<std::sync::Mutex<mpsc::Receiver<()>>>,
}

impl BoundedNativeHandoff for Control {
    fn submit_bounded(
        &self,
        p: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        assert_eq!(p.target, address());
        assert_eq!(message, "message");
        assert_eq!(key.0, "k");
        self.calls.fetch_add(1, Ordering::SeqCst);
        // This would fail if a transaction remained open over the network wait.
        let c = Connection::open(&self.db).unwrap();
        c.execute_batch("BEGIN IMMEDIATE; ROLLBACK;").unwrap();
        if let Some(tx) = &self.ready {
            tx.send(()).unwrap();
            self.proceed
                .as_ref()
                .unwrap()
                .lock()
                .unwrap()
                .recv()
                .unwrap();
        }
        Ok(Admission::from(NativeReceipt {
            target: p.target,
            native_id: "turn-1".into(),
        }))
    }
}

pub(super) fn binding<'a>(a: &'a SessionAddress, id: &'a str, key: &'a str) -> ReceiptBinding<'a> {
    ReceiptBinding {
        intent_id: id,
        principal: "alice",
        target_ref: "issued",
        request_key: key,
        address: a,
    }
}

pub(super) struct Lost {
    pub(super) calls: Arc<AtomicUsize>,
}

impl BoundedNativeHandoff for Lost {
    fn submit_bounded(
        &self,
        plan: DispatchPlan,
        message: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        assert_eq!(plan.target, address());
        assert_eq!(message, "message");
        assert!(key.0 == "k" || key.0 == "lost-key");
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(SubmitError::OutcomeUnknown {
            receipt: None,
            reason: "simulated disconnect after write".into(),
        })
    }
}

pub(super) struct Interrupt {
    pub(super) calls: AtomicUsize,
    pub(super) lost: bool,
}

impl herder::application::scoped_stop::BoundedNativeInterrupt for Interrupt {
    fn interrupt_exact(
        &self,
        target: &SessionAddress,
        native_turn_id: &str,
    ) -> herder::application::scoped_stop::InterruptAttempt {
        assert_eq!(*target, address());
        assert_eq!(native_turn_id, "turn-1");
        self.calls.fetch_add(1, Ordering::SeqCst);
        if self.lost {
            herder::application::scoped_stop::InterruptAttempt::OutcomeUnknown
        } else {
            herder::application::scoped_stop::InterruptAttempt::Interrupted
        }
    }
}

pub(super) struct FixtureReader {
    pub(super) target: SessionAddress,
    pub(super) reads: AtomicUsize,
    pub(super) db: PathBuf,
}

impl herder::domain::adapter::NativeSessionReader for FixtureReader {
    async fn snapshot(
        &self,
        _: &SessionAddress,
    ) -> Result<herder::domain::adapter::SessionSnapshot, herder::domain::adapter::ReadError> {
        use herder::domain::{
            adapter::{SessionActivity, SessionSnapshot},
            address::{Authorization, Availability, Capability, CapabilityVersion, Support},
        };
        self.reads.fetch_add(1, Ordering::SeqCst);
        let db = Connection::open(&self.db)
            .map_err(|e| herder::domain::adapter::ReadError(e.to_string()))?;
        let human_stop: bool = db.query_row("SELECT EXISTS(SELECT 1 FROM humanstop_scopes s JOIN humanstop_holds h ON h.scope_ref=s.scope_ref WHERE s.session_ref='issued' AND h.released_at IS NULL) OR EXISTS(SELECT 1 FROM holds WHERE released_at IS NULL AND session_ref IN ('global','issued','session:issued'))", [], |r| r.get(0)).map_err(|e| herder::domain::adapter::ReadError(e.to_string()))?;
        Ok(SessionSnapshot {
            address: self.target.clone(),
            human_stop,
            activity: SessionActivity::Idle,
            capabilities: vec![Capability {
                name: "deliver.start".into(),
                version: CapabilityVersion {
                    adapter_version: "test".into(),
                    capability_version: "test".into(),
                },
                supported: Support::Supported,
                available: Availability::Available,
                authorized: Authorization::Authorized,
            }],
        })
    }
    async fn reconcile(
        &self,
        receipt: &NativeReceipt,
    ) -> Result<herder::domain::adapter::Observation, herder::domain::adapter::ReadError> {
        Ok(herder::domain::adapter::Observation::Confirmed {
            receipt: receipt.clone(),
        })
    }
}

pub(super) struct NotSent {
    pub(super) calls: Arc<AtomicUsize>,
}

impl BoundedNativeHandoff for NotSent {
    fn submit_bounded(
        &self,
        _: DispatchPlan,
        _: &str,
        _: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        Err(SubmitError::DefinitelyNotSent {
            reason: "fixture refused before write".into(),
        })
    }
}
