use super::*;

pub(super) struct Owner {
    pub(super) store: Arc<Store>,
    pub(super) session: String,
    pub(super) instance: InstanceRef,
    pub(super) policy: Arc<Policy>,
    pub(super) native: Arc<Native>,
    pub(super) source: Arc<DependencySource>,
}
impl Owner {
    pub(super) fn new(label: &str) -> Self {
        Self::in_store(Store::new(), label, label)
    }
    pub(super) fn in_store(store: Arc<Store>, label: &str, native_id: &str) -> Self {
        let instance = InstanceRef {
            node: NodeRef("node".into()),
            instance_id: format!("profile-{label}"),
        };
        let session = format!("session-{label}");
        let address = SessionAddress {
            instance: instance.clone(),
            native_session_id: native_id.into(),
        };
        let grants = Self::grants_for(&instance);
        let issuer = Issuer(session.clone());
        let result = store
            .authority()
            .create_fresh_root(
                &identity(),
                &grants,
                &Creator(address.clone()),
                &issuer,
                &issuer,
                CreateRequest {
                    intent_id: &format!("create-{label}"),
                    task_id: &format!("create-task-{label}"),
                    request_key: label,
                    specification: "fixture",
                    now: "now",
                    retain_until: "later",
                },
            )
            .unwrap();
        assert_eq!(result, CreateResult::Created(SessionRef(session.clone())));
        let policy = Arc::new(Policy {
            instance: instance.clone(),
            session: session.clone(),
            revoked: AtomicBool::new(false),
        });
        let native = Arc::new(Native {
            address,
            turn: Mutex::new(Some(NativeTurn {
                turn_id: format!("turn-{label}"),
                completed_at_ms: None,
                status: NativeTurnStatus::Running,
                failure: None,
                last_assistant: None,
            })),
            reads: AtomicUsize::new(0),
            submits: AtomicUsize::new(0),
            lost_ack: AtomicBool::new(false),
            reject_submit: AtomicBool::new(false),
            receipt_ready: AtomicBool::new(true),
            last_key: Mutex::new(None),
            must_hold_gates: Mutex::new(Vec::new()),
            must_not_hold_gates: Mutex::new(Vec::new()),
            history_reads: AtomicUsize::new(0),
        });
        let source = Arc::new(DependencySource::new(
            store.authority(),
            instance.clone(),
            "fixture-harness".into(),
            PrincipalId("alice".into()),
            grants,
            policy.clone(),
            native.clone(),
        ));
        Self {
            store,
            session,
            instance,
            policy,
            native,
            source,
        }
    }
    pub(super) fn grants_for(i: &InstanceRef) -> Vec<Grant> {
        vec![
            Grant {
                principal: PrincipalId("alice".into()),
                resource: PrivateResource::Resource(format!(
                    "instance:{}",
                    serde_json::to_string(i).unwrap()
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
    pub(super) fn app(&self, registry: Arc<DependencyRegistry>) -> Arc<WaitAutomationApplication> {
        self.app_with_capability(registry, true)
    }
    pub(super) fn app_with_capability(
        &self,
        registry: Arc<DependencyRegistry>,
        allowed: bool,
    ) -> Arc<WaitAutomationApplication> {
        let authority = self.store.authority();
        let deliver = Arc::new(
            ScopedDeliverApplication::new(
                authority.clone(),
                self.instance.clone(),
                Self::grants_for(&self.instance),
                self.native.clone(),
                self.native.clone(),
                "9999-12-31T23:59:59Z".into(),
            )
            .unwrap()
            .with_delivery_mode(SendMode::Start)
            .unwrap()
            .with_policy(self.policy.clone()),
        );
        let reconciler = Arc::new(ScopedReceiptReconciler::new(authority, self.native.clone()));
        Arc::new(
            WaitAutomationApplication::new(
                self.source.clone(),
                registry,
                deliver,
                catalog::DeliveryMode::Start,
                reconciler,
                self.policy.clone(),
            )
            .with_automatic_continuation(allowed),
        )
    }
    pub(super) fn stop_and_release(&self) {
        self.store
            .authority()
            .stop(
                &identity(),
                &Self::grants_for(&self.instance),
                "global",
                "fixture stop",
                "now",
            )
            .unwrap();
        self.store
            .change("UPDATE humanstop_holds SET released_at='later' WHERE scope_ref='global'");
    }
    pub(super) fn timer(&self, key: &str, trigger: catalog::TimerTrigger) -> catalog::Automation {
        catalog::Automation::Create {
            session_ref: self.session.clone(),
            request_key: key.into(),
            rule: catalog::AutomationRule::Timer {
                binding: None,
                trigger,
                wake_message: "resume fixture".into(),
            },
        }
    }
    pub(super) fn depends(&self, key: &str, refs: Vec<String>) -> catalog::Automation {
        catalog::Automation::Create {
            session_ref: self.session.clone(),
            request_key: key.into(),
            rule: catalog::AutomationRule::SessionCompletion {
                binding: None,
                dependencies: refs,
                wake_message: "inspect completed turns".into(),
            },
        }
    }
}
