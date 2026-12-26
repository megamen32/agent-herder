use super::*;

#[tokio::test]
async fn native_create_reports_callback_enrollment_conflict() {
    callback_case(true, true, false).await;
}

#[tokio::test]
async fn native_create_successful_callback_has_no_warning() {
    callback_case(false, true, false).await;
}

#[tokio::test]
async fn native_create_opted_out_has_no_callback_warning() {
    callback_case(true, false, false).await;
}

#[tokio::test]
async fn native_create_preserves_model_warning_with_callback_failure() {
    callback_case(true, true, true).await;
}

async fn callback_case(reject: bool, notify: bool, model_warning: bool) {
    use herder::application::scoped_stop::{
        create_prompt::NoAdditionalGrant, mcp_create::ScopedCreateApplication,
    };
    use herder::application::scoped_stop::mcp_task_server::ScopedTaskServer;
    use rmcp::ServiceExt;
    use serde_json::{Value, json};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
    async fn request(
        w: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
        lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
        v: Value,
    ) -> Value {
        w.write_all(format!("{v}\n").as_bytes()).await.unwrap();
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap()
    }

    struct CountingCreator(InstanceRef, AtomicUsize);
    impl BoundedFreshRootCreate for CountingCreator {
        fn instance(&self) -> &InstanceRef { &self.0 }
        fn create_root_bounded(&self, _: &str, _: &str) -> Result<SessionAddress, SubmitError> {
            self.1.fetch_add(1, Ordering::SeqCst);
            Ok(address())
        }
    }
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
    let creator = Arc::new(CountingCreator(address().instance.clone(), AtomicUsize::new(0)));
    let app = ScopedCreateApplication::new(
        authority.clone(),
        "isolated".into(),
        grants(),
        creator.clone(),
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
    let db = Connection::open(&f.db).unwrap();
    if reject {
        db.execute_batch("CREATE TRIGGER reject_cloud_completion BEFORE INSERT ON settings WHEN NEW.scope LIKE '%cloud-completion%' BEGIN SELECT RAISE(ABORT, 'fixture callback failure'); END;").unwrap();
    }
    let app = Arc::new(app);
    let server = ScopedTaskServer::new(identity, grants(), authority, app.clone())
        .with_create_queue(app);
    let (client, io) = tokio::io::duplex(65536);
    let job = tokio::spawn(async move { server.serve(io).await.unwrap().waiting().await.unwrap() });
    let (r, mut w) = tokio::io::split(client);
    let mut lines = BufReader::new(r).lines();
    let reply = request(&mut w, &mut lines, json!({
        "jsonrpc":"2.0", "id":1, "method":"tools/call",
        "params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"}},"name":"session_create", "arguments":{
            "instance_ref":"isolated", "prompt":"prompt", "request_key":"callback-parent",
            "model":if model_warning { Some("unsupported-fixture-model") } else { None },
            "on_complete":if notify { "notify_parent" } else { "none" }, "sender":cloud
        }}
    })).await;
    let data = &reply["result"]["structuredContent"];
    assert_eq!(data["create"]["session_ref"], "issued", "{reply}");
    assert_ne!(reply["result"]["isError"], true, "{reply}");
    assert_eq!(creator.1.load(Ordering::SeqCst), 1);
    job.abort();
    if !reject || !notify {
        assert!(data.get("warnings").is_none(), "{data}");
        let count: i64 = db.query_row(
            "SELECT count(*) FROM settings WHERE scope LIKE '%cloud-completion%'",
            [], |row| row.get(0),
        ).unwrap();
        assert_eq!(count, if notify { 1 } else { 0 });
        return;
    }
    let warnings = data["warnings"].as_array().expect("callback enrollment failure must warn caller");
    if model_warning {
        assert!(warnings.iter().any(|w| w["model"] == "unsupported-fixture-model" && w["effect"] == "default_model"), "{data}");
    }
    assert!(warnings.iter().any(|w| {
        let message = w["message"].as_str().unwrap_or_default().to_lowercase();
        message.contains("callback") && message.contains("not enrolled") && message.contains("session") && (message.contains("yourself") || message.contains("manually"))
    }), "{data}");
}
