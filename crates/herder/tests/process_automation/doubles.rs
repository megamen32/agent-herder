use super::*;

pub(super) fn instance() -> InstanceRef {
    InstanceRef {
        node: NodeRef("node".into()),
        instance_id: "profile".into(),
    }
}
pub(super) fn identity(principal: &str) -> ConnectionIdentity {
    ConnectionIdentity::new(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId(principal.into()),
        }),
        None,
    )
}
pub(super) fn base_grants() -> Vec<Grant> {
    vec![
        Grant {
            principal: PrincipalId("alice".into()),
            resource: PrivateResource::Resource(format!(
                "instance:{}",
                serde_json::to_string(&instance()).unwrap()
            )),
            action: Action::Write,
        },
        Grant {
            principal: PrincipalId("alice".into()),
            resource: PrivateResource::Resource("humanstop:global".into()),
            action: Action::Write,
        },
    ]
}
pub(super) struct Id;
impl SessionRefIssuer for Id {
    fn issue(&self) -> Result<SessionRef, RegistryUnavailable> {
        Ok(SessionRef("parent".into()))
    }
}
pub(super) struct Generation;
impl ScopeGenerationIssuer for Generation {
    fn issue(&self) -> Result<String, ()> {
        Ok("scope-parent".into())
    }
}
pub(super) struct Creator(pub(super) SessionAddress);
impl BoundedFreshRootCreate for Creator {
    fn instance(&self) -> &InstanceRef {
        &self.0.instance
    }
    fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
        Ok(self.0.clone())
    }
}
pub(super) struct Policy {
    pub(super) allow: bool,
}
impl FreshSessionGrantPolicy for Policy {
    fn session_write_grant(
        &self,
        principal: &PrincipalId,
        _: &InstanceRef,
        session: &SessionRef,
    ) -> Result<Option<Grant>, ()> {
        Ok(self.allow.then(|| Grant {
            principal: principal.clone(),
            resource: PrivateResource::Session(session.clone()),
            action: Action::Write,
        }))
    }
    fn session_read_grant(
        &self,
        principal: &PrincipalId,
        _: &InstanceRef,
        session: &SessionRef,
    ) -> Result<Option<Grant>, ()> {
        Ok(self.allow.then(|| Grant {
            principal: principal.clone(),
            resource: PrivateResource::Session(session.clone()),
            action: Action::Read,
        }))
    }
}
pub(super) struct Native {
    pub(super) submits: AtomicUsize,
    pub(super) snapshots: AtomicUsize,
    pub(super) reconciliations: AtomicUsize,
    pub(super) busy: AtomicBool,
    pub(super) lose_ack: AtomicBool,
    pub(super) recovery_enabled: AtomicBool,
    pub(super) recoveries: AtomicUsize,
    pub(super) accepted: std::sync::Mutex<Option<(SessionAddress, String)>>,
}
impl Native {
    pub(super) fn new() -> Arc<Self> {
        Arc::new(Self {
            submits: AtomicUsize::new(0),
            snapshots: AtomicUsize::new(0),
            reconciliations: AtomicUsize::new(0),
            busy: AtomicBool::new(false),
            lose_ack: AtomicBool::new(false),
            recovery_enabled: AtomicBool::new(false),
            recoveries: AtomicUsize::new(0),
            accepted: std::sync::Mutex::new(None),
        })
    }
}
impl NativeSessionReader for Native {
    async fn snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        self.snapshots.fetch_add(1, Ordering::SeqCst);
        Ok(SessionSnapshot {
            address: target.clone(),
            human_stop: false,
            activity: if self.busy.load(Ordering::SeqCst) {
                SessionActivity::Busy {
                    turn_id: "parent-turn".into(),
                }
            } else {
                SessionActivity::Idle
            },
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
        self.reconciliations.fetch_add(1, Ordering::SeqCst);
        Ok(Observation::Confirmed {
            receipt: receipt.clone(),
        })
    }
    async fn recover_admission(
        &self,
        target: &SessionAddress,
        key: &RequestKey,
    ) -> Result<Option<NativeReceipt>, ReadError> {
        self.recoveries.fetch_add(1, Ordering::SeqCst);
        if !self.recovery_enabled.load(Ordering::SeqCst) {
            return Ok(None);
        }
        let accepted = self.accepted.lock().unwrap();
        Ok(accepted
            .as_ref()
            .filter(|(address, original)| address == target && original == &key.0)
            .map(|(address, _)| NativeReceipt {
                target: address.clone(),
                native_id: "fixture-wake".into(),
            }))
    }
}
impl BoundedNativeHandoff for Native {
    fn submit_bounded(
        &self,
        plan: DispatchPlan,
        _: &str,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        assert_eq!(plan.target.native_session_id, "native-parent");
        self.submits.fetch_add(1, Ordering::SeqCst);
        *self.accepted.lock().unwrap() = Some((plan.target.clone(), key.0.clone()));
        if self.lose_ack.load(Ordering::SeqCst) {
            return Err(SubmitError::OutcomeUnknown {
                receipt: None,
                reason: "injected ACK loss after native effect".into(),
            });
        }
        Ok(Admission::from(NativeReceipt {
            target: plan.target,
            native_id: "fixture-wake".into(),
        }))
    }
}
pub(super) fn application(
    fixture: &Fixture,
    native: Arc<Native>,
    allow_session: bool,
) -> Arc<ProcessAutomationApplication> {
    let authority = Arc::new(fixture.authority());
    let policy = Arc::new(Policy {
        allow: allow_session,
    });
    let deliver: Arc<dyn ApplicationPort> = Arc::new(
        ScopedDeliverApplication::new(
            authority.clone(),
            instance(),
            base_grants(),
            native.clone(),
            native.clone(),
            "later".into(),
        )
        .unwrap()
        .with_delivery_mode(SendMode::Start)
        .unwrap()
        .with_policy(policy.clone()),
    );
    let reconciler = Arc::new(ScopedReceiptReconciler::new(authority.clone(), native));
    Arc::new(
        ProcessAutomationApplication::new(
            authority,
            instance(),
            base_grants(),
            policy,
            deliver,
            catalog::DeliveryMode::Start,
            reconciler,
            fixture.config.clone(),
        )
        .unwrap(),
    )
}
pub(super) async fn raw_call(
    app: &ProcessAutomationApplication,
    principal: &str,
    request: catalog::Automation,
) -> CallToolResult {
    app.call(&identity(principal), catalog::Request::Automation(request))
        .await
        .unwrap()
}
pub(super) async fn call(
    app: &ProcessAutomationApplication,
    request: catalog::Automation,
) -> Value {
    let result = raw_call(app, "alice", request).await;
    assert_ne!(result.is_error, Some(true), "{result:?}");
    result.structured_content.unwrap()
}
pub(super) fn reference(value: &Value, name: &str) -> String {
    value[name]
        .as_str()
        .unwrap_or_else(|| panic!("missing {name}: {value}"))
        .to_owned()
}
pub(super) fn reconcile(rule: &str) -> catalog::Automation {
    catalog::Automation::ReconcileProcess {
        rule_ref: rule.into(),
    }
}
pub(super) async fn until_phase(
    app: &ProcessAutomationApplication,
    rule: &str,
    phase: &str,
) -> Value {
    let deadline = Instant::now() + Duration::from_secs(8);
    loop {
        let result = raw_call(app, "alice", reconcile(rule)).await;
        if result.is_error == Some(true) {
            let error = result.structured_content.unwrap();
            assert_eq!(
                error["code"], "scope_unavailable",
                "unexpected reconciliation failure: {error}"
            );
            assert!(
                Instant::now() < deadline,
                "authority remained busy: {error}"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
            continue;
        }
        let value = result.structured_content.unwrap();
        if value["wait"]["phase"] == phase {
            return value;
        }
        assert!(
            Instant::now() < deadline,
            "expected {phase}, observed {value}"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
}
pub(super) async fn wait_counter(counter: &AtomicUsize, minimum: usize) {
    tokio::time::timeout(Duration::from_secs(8), async {
        while counter.load(Ordering::SeqCst) < minimum {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    })
    .await
    .unwrap();
}

pub(super) fn native_wait_query(native: &str) -> catalog::Automation {
    catalog::Automation::WaitStatus {
        harness: "fixture".into(),
        native_session_id: native.into(),
        node_ref: Some("node".into()),
    }
}
