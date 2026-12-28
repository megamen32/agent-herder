#[tokio::test]
async fn native_create_attribution_uses_authenticated_parent_session() {
    check_native_create_attribution(false, None).await;
}

#[tokio::test]
async fn native_create_preserves_bound_creator_and_explicit_cloud_parent() {
    check_native_create_attribution(true, None).await;
}

#[tokio::test]
async fn recovered_create_keeps_stored_opt_out_and_warns_on_conflicting_enrollment() {
    check_native_create_attribution(false, Some(catalog::OnComplete::None)).await;
}

async fn check_native_create_attribution(explicit: bool, initial: Option<catalog::OnComplete>) {
    use herder::application::scoped_stop::{
        create_prompt::NoAdditionalGrant, mcp_create::ScopedCreateApplication,
    };
    use herder::mcp::transport::ApplicationPort;
    struct Submit;
    impl BoundedNativeHandoff for Submit {
        fn submit_bounded(
            &self,
            plan: DispatchPlan,
            _: &str,
            _: &RequestKey,
        ) -> Result<Admission, SubmitError> {
            Ok(Admission::from(NativeReceipt {
                target: plan.target,
                native_id: "turn-1".into(),
            }))
        }
    }
    let f = Fixture::new();
    let authority = Arc::new(f.authority());
    let app = ScopedCreateApplication::new(
        authority,
        "isolated".into(),
        grants(),
        Arc::new(Creator(address().instance.clone())),
        Arc::new(Issuer),
        Arc::new(Generation),
        Arc::new(FixtureReader {
            target: address(),
            reads: AtomicUsize::new(0),
            db: f.db.clone(),
        }),
        Arc::new(Submit),
        Arc::new(NoAdditionalGrant),
        "9999-12-31T23:59:59Z".into(),
    )
    .unwrap();
    let parent = catalog::DeliveryPeer {
        host_id: "lead-host".into(),
        harness: "openchamber".into(),
        native_session_id: "lead-session".into(),
    };
    let identity = identity().with_caller_session(Some(parent.clone()));
    let cloud = catalog::DeliveryPeer {
        host_id: "claude-web".into(),
        harness: "claude".into(),
        native_session_id: "session_01abc".into(),
    };
    let request = |sender, on_complete| catalog::Request::Create(catalog::Create::Create {
        parent: None,
        on_complete,
        sender,
        settings: None,
        instance_ref: "isolated".into(),
        project_ref: None,
        model: None,
        reasoning_effort: None,
        service_tier: None,
        prompt: "prompt".into(),
        attachments: None,
        request_key: "callback-parent".into(),
    });
    let muted = initial.is_some();
    let result = app.call(&identity, request(explicit.then(|| cloud.clone()), initial)).await.unwrap();
    assert_eq!(result.is_error, Some(false));
    let db = Connection::open(&f.db).unwrap();
    let raw: String = db.query_row(
        "SELECT value_json FROM settings WHERE scope=?1 AND setting_key=?2",
        rusqlite::params![serde_json::json!(["attribution", "issued"]).to_string(), "created_by"],
        |row| row.get(0),
    ).unwrap();
    let record: serde_json::Value = serde_json::from_str(&raw).unwrap();
    assert_eq!(record["created_by_session"], serde_json::to_value(&parent).unwrap());
    assert_eq!(record["parent_session"], serde_json::to_value(if explicit { &cloud } else { &parent }).unwrap());
    if explicit { return; }
    if muted {
        assert_eq!(record["callback_disabled"], true);
    } else {
        let callback = herder::application::completion::callback_descriptor(&db, "issued", None).unwrap();
        assert_eq!(callback["parent"], serde_json::to_value(parent).unwrap());
        assert_ne!(callback["reason"], "no_parent", "{callback}");
    }

    // Recover the same receipt with a cloud sender. The stored parent is local.
    let retry = app.call(&identity, request(Some(cloud.clone()), None)).await.unwrap();
    assert_eq!(retry.is_error, Some(false));
    let enrolled: String = db.query_row(
        "SELECT value_json FROM settings WHERE scope=?1 AND setting_key='turn-1'",
        [r#"["cloud-completion","issued"]"#],
        |row| row.get(0),
    ).unwrap();
    let callback: herder::application::claude_web_parent::CloudCompletion =
        serde_json::from_str(&enrolled).unwrap();
    assert_eq!(callback.sender, cloud);
    if muted {
        let other = catalog::DeliveryPeer { native_session_id: "session_02abc".into(), ..cloud };
        let conflict = app.call(&identity, request(Some(other), None)).await.unwrap();
        assert_eq!(conflict.is_error, Some(false));
        assert_eq!(conflict.structured_content.unwrap()["warnings"][0]["code"], "callback_enrollment_failed");
    }
}
