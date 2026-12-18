use super::*;

/// One fresh root per call, so ten sessions get ten durable bindings.
pub(super) struct Issuer(pub(super) AtomicUsize);
impl SessionRefIssuer for Issuer {
    fn issue(&self) -> Result<SessionRef, RegistryUnavailable> {
        let n = self.0.fetch_add(1, Ordering::SeqCst);
        Ok(SessionRef(format!("session-{n}")))
    }
}
pub(super) struct Generation(pub(super) AtomicUsize);
impl ScopeGenerationIssuer for Generation {
    fn issue(&self) -> Result<String, ()> {
        let n = self.0.fetch_add(1, Ordering::SeqCst);
        Ok(format!("scope-{n}"))
    }
}
pub(super) struct Creator(pub(super) AtomicUsize);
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
pub(super) fn create_sessions(f: &Arc<Fixture>, count: usize) -> Vec<String> {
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
pub(super) struct Reader;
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
pub(super) fn capability(name: &str) -> Capability {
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
pub(super) struct Control {
    pub(super) calls: Arc<AtomicUsize>,
    pub(super) hung: Option<String>,
    pub(super) ready: Option<mpsc::SyncSender<()>>,
    pub(super) proceed: Option<Mutex<mpsc::Receiver<()>>>,
    pub(super) seen: Mutex<Vec<(String, SendMode)>>,
}
impl Control {
    pub(super) fn new(hung: Option<String>) -> Self {
        Self {
            calls: Arc::new(AtomicUsize::new(0)),
            hung,
            ready: None,
            proceed: None,
            seen: Mutex::new(Vec::new()),
        }
    }
    pub(super) fn blocking(hung: &str) -> (Self, mpsc::Receiver<()>, mpsc::SyncSender<()>) {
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
        Ok(Admission::from(NativeReceipt {
            target: plan.target,
            native_id: format!("turn-{}", self.calls.load(Ordering::SeqCst)),
        }))
    }
}

pub(super) fn application(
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

pub(super) fn deliver_request(
    session: &str,
    key: &str,
    mode: catalog::DeliveryMode,
) -> catalog::Request {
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

pub(super) fn body(result: Option<rmcp::model::CallToolResult>) -> serde_json::Value {
    result
        .expect("a result")
        .structured_content
        .unwrap_or_default()
}
