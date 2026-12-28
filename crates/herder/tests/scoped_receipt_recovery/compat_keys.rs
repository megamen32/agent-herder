use super::*;

#[derive(Default)]
pub(super) struct CanonicalKeyNative {
    pub(super) submissions: AtomicUsize,
    pub(super) uploads: AtomicBool,
    pub(super) corrupt_registry: Option<PathBuf>,
}
impl NativeSessionReader for CanonicalKeyNative {
    async fn snapshot(&self, target: &SessionAddress) -> Result<SessionSnapshot, ReadError> {
        use herder::domain::{
            adapter::SessionActivity,
            address::{Authorization, Availability, Capability, CapabilityVersion, Support},
        };
        if let Some(directory) = &self.corrupt_registry {
            let record = fs::read_dir(directory)
                .unwrap()
                .filter_map(Result::ok)
                .find(|entry| entry.path().extension().is_some_and(|v| v == "json"))
                .unwrap()
                .path();
            let mut value: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
            value["payload_hash"] = json!(format!("sha256-dispatch-v1:{}", "c".repeat(64)));
            fs::write(&record, serde_json::to_vec(&value).unwrap()).unwrap();
        }
        Ok(SessionSnapshot {
            address: target.clone(),
            human_stop: false,
            activity: SessionActivity::Idle,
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
impl BoundedNativeHandoff for CanonicalKeyNative {
    fn supports_attachments(&self) -> bool {
        self.uploads.load(Ordering::SeqCst)
    }
    fn submit_bounded_payload(
        &self,
        plan: DispatchPlan,
        payload: herder::domain::adapter::SendPayload<'_>,
        key: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        if !payload.attachments().is_empty() {
            assert!(self.supports_attachments());
            assert_eq!(payload.attachments()[0].data_base64, "YQ==");
        }
        self.submit_bounded(plan, payload.text, key)
    }
    fn submit_bounded(
        &self,
        plan: DispatchPlan,
        _: &str,
        _: &RequestKey,
    ) -> Result<Admission, SubmitError> {
        self.submissions.fetch_add(1, Ordering::SeqCst);
        Ok(Admission::from(NativeReceipt {
            target: plan.target,
            native_id: "native-global-key".into(),
        }))
    }
}
pub(super) fn global_keys(
    fixture: &Fixture,
) -> Arc<herder::application::delivery_keys::DeliveryKeyRegistry> {
    use herder::ownership::manifest::{AuthorityRoute, StorageAuthority, StorageId};
    let root = fixture.root.join("resources-authority");
    fs::create_dir(&root).unwrap();
    fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
    let marker = root.join("storage.json");
    fs::write(&marker, r#"{"schema":"v1","storage_id":"qa-native-keys"}"#).unwrap();
    fs::set_permissions(marker, fs::Permissions::from_mode(0o600)).unwrap();
    Arc::new(
        herder::application::delivery_keys::DeliveryKeyRegistry::new(StorageAuthority {
            storage_id: StorageId("qa-native-keys".into()),
            authority_node: NodeRef("node".into()),
            root,
            schema: "v1".into(),
            route: AuthorityRoute::Local,
        })
        .unwrap(),
    )
}
pub(super) fn key_send(session: &str, key: &str) -> herder::mcp::catalog::Request {
    use herder::mcp::catalog::{Deliver, DeliveryMode, Request};
    Request::Deliver(Deliver::Session {
        settings: None,
        session_ref: session.into(),
        request_key: key.into(),
        message: "one selected payload".into(),
        attachments: None,
        mode: DeliveryMode::Start,
        sender: None,
        expected_turn: None,
    })
}
#[tokio::test]
async fn compatibility_key_target_switch_is_rejected_before_a_second_native_submission() {
    use herder::mcp::{catalog, transport::ApplicationPort};
    let fixture = Fixture::new("rejected", true);
    fixture.other_scope();
    let keys = global_keys(&fixture);
    let native = Arc::new(CanonicalKeyNative::default());
    let mut allowed = grants("alice");
    for session in ["issued", "other-issued"] {
        allowed.push(Grant {
            principal: PrincipalId("alice".into()),
            resource: PrivateResource::Session(SessionRef(session.into())),
            action: Action::Write,
        });
        allowed.push(Grant {
            principal: PrincipalId("alice".into()),
            resource: PrivateResource::Session(SessionRef(session.into())),
            action: Action::Read,
        });
    }
    let app = herder::application::scoped_stop::mcp_deliver::ScopedDeliverApplication::new(
        Arc::new(fixture.authority()),
        address().instance,
        allowed,
        native.clone(),
        native.clone(),
        "retain".into(),
    )
    .unwrap()
    .with_delivery_keys(keys);
    let key = format!("compat-resume:v1:{}", "a".repeat(64));
    let first = app
        .call(&identity("alice"), key_send("issued", &key))
        .await
        .unwrap();
    assert_ne!(first.is_error, Some(true), "{first:?}");
    assert_eq!(native.submissions.load(Ordering::SeqCst), 1);
    let second = app
        .call(&identity("alice"), key_send("other-issued", &key))
        .await
        .unwrap();
    assert_eq!(
        second.structured_content.unwrap()["code"],
        "idempotency_conflict"
    );
    let read = app
        .call(
            &identity("alice"),
            catalog::Request::Deliver(catalog::Deliver::Receipt {
                reconcile: false,
                session_ref: "other-issued".into(),
                request_key: key.clone(),
            }),
        )
        .await
        .unwrap();
    assert_eq!(
        read.structured_content.unwrap()["code"],
        "idempotency_conflict"
    );
    let replay = app
        .call(&identity("alice"), key_send("issued", &key))
        .await
        .unwrap();
    assert_ne!(replay.is_error, Some(true));
    assert_eq!(native.submissions.load(Ordering::SeqCst), 1);
}
#[tokio::test]
async fn compatibility_key_is_revalidated_inside_the_actual_native_handoff() {
    use herder::mcp::transport::ApplicationPort;
    let fixture = Fixture::new("rejected", true);
    let keys = global_keys(&fixture);
    let native = Arc::new(CanonicalKeyNative {
        corrupt_registry: Some(fixture.root.join("resources-authority/delivery-bindings")),
        ..Default::default()
    });
    let mut allowed = grants("alice");
    allowed.push(Grant {
        principal: PrincipalId("alice".into()),
        resource: PrivateResource::Session(SessionRef("issued".into())),
        action: Action::Write,
    });
    let app = herder::application::scoped_stop::mcp_deliver::ScopedDeliverApplication::new(
        Arc::new(fixture.authority()),
        address().instance,
        allowed,
        native.clone(),
        native.clone(),
        "retain".into(),
    )
    .unwrap()
    .with_delivery_keys(keys);
    let key = format!("compat-resume:v1:{}", "b".repeat(64));
    let _ = app
        .call(&identity("alice"), key_send("issued", &key))
        .await
        .unwrap();
    assert_eq!(native.submissions.load(Ordering::SeqCst), 0);
    let state: String = Connection::open(&fixture.db)
        .unwrap()
        .query_row(
            "SELECT state FROM intents WHERE request_key=?1",
            [key],
            |r| r.get(0),
        )
        .unwrap();
    assert_eq!(state, "rejected");
}

#[tokio::test]
async fn attachments_bind_the_canonical_key_and_replay_after_capability_is_withdrawn() {
    use herder::{
        application::scoped_stop::mcp_deliver::ScopedDeliverApplication,
        mcp::{catalog, transport::ApplicationPort},
    };
    let fixture = Fixture::new("rejected", true);
    let keys = global_keys(&fixture);
    let native = Arc::new(CanonicalKeyNative::default());
    let mut allowed = grants("alice");
    allowed.push(Grant {
        principal: PrincipalId("alice".into()),
        resource: PrivateResource::Session(SessionRef("issued".into())),
        action: Action::Write,
    });
    let app = ScopedDeliverApplication::new(
        Arc::new(fixture.authority()),
        address().instance,
        allowed,
        native.clone(),
        native.clone(),
        "retain".into(),
    )
    .unwrap()
    .with_delivery_keys(keys.clone());
    let key = format!("compat-resume:v1:{}", "c".repeat(64));
    let request = |data: &str| {
        catalog::dispatch(
            "deliver_message",
            json!({
                "session_ref":"issued","request_key":key,"mode":"start","message":"",
                "attachments":[{"name":"f","mime_type":"text/plain","data_base64":data}]
            }),
        )
        .unwrap()
        .request
    };
    let alice = identity("alice");
    let denied = app.call(&alice, request("YQ==")).await.unwrap();
    assert_eq!(
        denied.structured_content.unwrap()["code"],
        "attachments_unsupported"
    );
    assert!(
        keys.lookup("alice", "issued", &address(), &key)
            .unwrap()
            .is_none()
    );
    native.uploads.store(true, Ordering::SeqCst);
    let admitted = app.call(&alice, request("YQ==")).await.unwrap();
    assert_ne!(admitted.is_error, Some(true), "{admitted:?}");
    assert!(
        keys.lookup("alice", "issued", &address(), &key)
            .unwrap()
            .is_some()
    );
    native.uploads.store(false, Ordering::SeqCst);
    let replay = app.call(&alice, request("YQ==")).await.unwrap();
    assert_eq!(replay.structured_content, admitted.structured_content);
    let conflict = app.call(&alice, request("Yg==")).await.unwrap();
    assert_eq!(
        conflict.structured_content.unwrap()["code"],
        "idempotency_conflict"
    );
    assert_eq!(native.submissions.load(Ordering::SeqCst), 1);
}
