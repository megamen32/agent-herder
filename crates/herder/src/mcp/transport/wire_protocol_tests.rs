use super::*;
use crate::auth::identity::{PrincipalId, VerifiedPrincipal};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

/// A session that runs for two reads and then completes.
struct TurnThatEnds(AtomicUsize);
impl ApplicationPort for TurnThatEnds {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            assert!(matches!(
                request,
                catalog::Request::Session(catalog::Session::Status { .. })
            ));
            let n = self.0.fetch_add(1, Ordering::SeqCst);
            let status = if n < 2 { "running" } else { "completed" };
            Some(CallToolResult::structured(
                json!({"status": status, "assistant": "готово", "failure": null}),
            ))
        })
    }
}

#[tokio::test]
async fn await_holds_until_the_turn_ends_and_returns_the_answer() {
    let app = Arc::new(TurnThatEnds(AtomicUsize::new(0)));
    let caller = Caller::Principal(VerifiedPrincipal {
        id: PrincipalId("alice".into()),
    });
    let server = NativeServer::with_application(caller, app.clone());
    let application: Arc<dyn ApplicationPort> = app.clone();
    let target = catalog::AwaitKind::Session {
        session_ref: "session:child".into(),
    };
    let result = server
        .await_target(&application, &target, Some(60_000), std::future::pending())
        .await;
    let content = result.structured_content.unwrap();
    assert_eq!(content["status"], "ended");
    assert_eq!(content["assistant"], "готово");
    assert_eq!(app.0.load(Ordering::SeqCst), 3);
}

#[tokio::test]
async fn await_times_out_with_the_last_read() {
    struct AlwaysRunning;
    impl ApplicationPort for AlwaysRunning {
        fn call<'a>(
            &'a self,
            _: &'a ConnectionIdentity,
            _: catalog::Request,
        ) -> ApplicationFuture<'a> {
            Box::pin(async { Some(CallToolResult::structured(json!({"status":"running"}))) })
        }
    }
    let application: Arc<dyn ApplicationPort> = Arc::new(AlwaysRunning);
    let server = NativeServer::with_application(
        Caller::Principal(VerifiedPrincipal {
            id: PrincipalId("alice".into()),
        }),
        application.clone(),
    );
    let target = catalog::AwaitKind::Session {
        session_ref: "session:child".into(),
    };
    let result = server
        .await_target(&application, &target, Some(1), std::future::pending())
        .await;
    let content = result.structured_content.unwrap();
    assert_eq!(content["status"], "timeout");
    assert_eq!(content["last"]["status"], "running");
}

#[tokio::test]
async fn configured_nodes_require_verified_principal_and_exact_read_grant() {
    let config = Config::from_json(r#"{"local_node_id":"one","nodes":[{"id":"one","endpoint":"https://one.invalid","authority":{"principal":"one","secret_ref":null},"instances":[]},{"id":"two","endpoint":"https://two.invalid","authority":{"principal":"two","secret_ref":null},"instances":[]}]}"#).unwrap();
    let alice = Caller::Principal(VerifiedPrincipal {
        id: PrincipalId("alice".into()),
    });
    let bob = Caller::Principal(VerifiedPrincipal {
        id: PrincipalId("bob".into()),
    });
    let grant = Grant {
        principal: PrincipalId("alice".into()),
        resource: PrivateResource::Resource(NODE_DISCOVERY_RESOURCE.into()),
        action: Action::Read,
    };
    let app = ConfigApplication::new(config.clone(), vec![grant.clone()]);
    for caller in [&Caller::Unknown, &Caller::NodeCredential, &bob] {
        let result = app
            .call(
                &ConnectionIdentity::new(caller.clone(), None),
                catalog::Request::Discover(catalog::Discover::Nodes {}),
            )
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true));
        assert!(
            !serde_json::to_string(&result)
                .unwrap()
                .contains("one.invalid")
        );
    }
    let no_grant = ConfigApplication::new(config.clone(), vec![]);
    let denied = no_grant
        .call(
            &ConnectionIdentity::new(alice.clone(), None),
            catalog::Request::Discover(catalog::Discover::Nodes {}),
        )
        .await
        .unwrap();
    assert_eq!(denied.is_error, Some(true));
    for wrong in [
        Grant {
            action: Action::Write,
            ..grant.clone()
        },
        Grant {
            resource: PrivateResource::Resource("other".into()),
            ..grant.clone()
        },
    ] {
        let denied = ConfigApplication::new(config.clone(), vec![wrong])
            .call(
                &ConnectionIdentity::new(alice.clone(), None),
                catalog::Request::Discover(catalog::Discover::Nodes {}),
            )
            .await
            .unwrap();
        assert_eq!(denied.is_error, Some(true));
    }

    let server = NativeServer::with_application(alice, Arc::new(app));
    let (client, io) = tokio::io::duplex(65536);
    let task =
        tokio::spawn(async move { server.serve(io).await.unwrap().waiting().await.unwrap() });
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28", "io.modelcontextprotocol/clientCapabilities":{}, "caller":"bob"});
    let request = json!({"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"_meta":meta,"name":"discover_nodes","arguments":{}}});
    write
        .write_all(format!("{request}\n").as_bytes())
        .await
        .unwrap();
    let response: Value =
        serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(
        response["result"]["structuredContent"]["nodes"],
        json!([{"id":"one","endpoint":"https://one.invalid"},{"id":"two","endpoint":"https://two.invalid"}])
    );
    drop(write);
    drop(lines);
    task.await.unwrap();
}

struct FakeApp(AtomicUsize);
impl ApplicationPort for FakeApp {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            assert_eq!(*identity.caller(), Caller::Unknown);
            if matches!(
                request,
                catalog::Request::Discover(catalog::Discover::Instances { .. })
                    | catalog::Request::Resource(catalog::Resource::Status { .. })
            ) {
                return None;
            }
            assert!(matches!(
                request,
                catalog::Request::Discover(catalog::Discover::Nodes {})
            ));
            self.0.fetch_add(1, Ordering::SeqCst);
            Some(CallToolResult::structured(json!({"fake": "read"})))
        })
    }
}

#[tokio::test]
async fn wire_injected_app_rejects_before_effect() {
    let app = Arc::new(FakeApp(AtomicUsize::new(0)));
    let server = NativeServer::with_application(Caller::Unknown, app.clone());
    let (client, io) = tokio::io::duplex(65536);
    let task =
        tokio::spawn(async move { server.serve(io).await.unwrap().waiting().await.unwrap() });
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28", "io.modelcontextprotocol/clientCapabilities":{}, "io.modelcontextprotocol/clientInfo":{"name":"admin", "version":"1"}});
    let mut requests = vec![
        json!({"jsonrpc":"2.0","id":1,"method":"server/discover","params":{"_meta":meta}}),
        json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"_meta":meta,"name":"discover_nodes","arguments":{}}}),
        json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"_meta":meta,"name":"discover_nodes","arguments":{"extra":true}}}),
        json!({"jsonrpc":"2.0","id":4,"method":"tools/call","params":{"_meta":meta,"name":"deliver_message","arguments":{"session_ref":"s","message":"m","mode":"current","request_key":"k"}}}),
    ];
    let mut old = meta.clone();
    old["io.modelcontextprotocol/protocolVersion"] = json!("2025-06-18");
    requests.push(json!({"jsonrpc":"2.0","id":5,"method":"tools/call","params":{"_meta":old,"name":"discover_nodes","arguments":{}}}));
    requests.push(json!({"jsonrpc":"2.0","id":6,"method":"tools/call","params":{"_meta":meta,"name":"discover_instances","arguments":{}}}));
    // An unconnected owner resource registry is not an empty/healthy resource
    // list and must not manufacture a claim or a successful observation.
    requests.push(json!({"jsonrpc":"2.0","id":7,"method":"tools/call","params":{"_meta":meta,"name":"resource_status","arguments":{}}}));
    for (index, request) in requests.iter().enumerate() {
        write
            .write_all(format!("{request}\n").as_bytes())
            .await
            .unwrap();
        let response: Value =
            serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
        match index {
            0 => assert!(response.get("result").is_some(), "{response}"),
            1 => assert_eq!(response["result"]["structuredContent"]["fake"], "read"),
            2 => {
                assert_eq!(response["result"]["isError"], true, "{response}");
                assert_eq!(
                    response["result"]["structuredContent"]["code"],
                    "invalid_arguments"
                );
                assert_eq!(response["result"]["structuredContent"]["effect"], "none");
            }
            4 => assert!(response.get("error").is_some(), "{response}"),
            3 => {
                assert_eq!(response["result"]["isError"], true);
                assert_eq!(response["result"]["structuredContent"]["effect"], "none");
            }
            5 | 6 => {
                assert_eq!(response["result"]["isError"], true);
                assert_eq!(
                    response["result"]["structuredContent"]["code"],
                    "unsupported"
                );
                assert_eq!(response["result"]["structuredContent"]["effect"], "none");
            }
            _ => unreachable!(),
        }
    }
    assert_eq!(app.0.load(Ordering::SeqCst), 1);
    drop(write);
    drop(lines);
    task.await.unwrap();
}

async fn wire_exchange(
    write: &mut tokio::io::WriteHalf<tokio::io::DuplexStream>,
    lines: &mut tokio::io::Lines<BufReader<tokio::io::ReadHalf<tokio::io::DuplexStream>>>,
    message: &Value,
) -> Value {
    write
        .write_all(format!("{message}\n").as_bytes())
        .await
        .unwrap();
    serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap()
}

#[tokio::test]
async fn legacy_initialize_handshake_negotiates_a_revision_and_serves_without_inline_metadata()
{
    let app = Arc::new(FakeApp(AtomicUsize::new(0)));
    let server = NativeServer::with_application(Caller::Unknown, app.clone());
    let (client, io) = tokio::io::duplex(65536);
    let task =
        tokio::spawn(async move { server.serve(io).await.unwrap().waiting().await.unwrap() });
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let initialize = json!({"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"legacy-client","version":"1"}}});
    let response = wire_exchange(&mut write, &mut lines, &initialize).await;
    assert_eq!(
        response["result"]["protocolVersion"], "2025-06-18",
        "{response}"
    );
    assert!(
        response["result"]["capabilities"]["tools"].is_object(),
        "{response}"
    );
    write
        .write_all(b"{\"jsonrpc\":\"2.0\",\"method\":\"notifications/initialized\"}\n")
        .await
        .unwrap();
    let listing = wire_exchange(
        &mut write,
        &mut lines,
        &json!({"jsonrpc":"2.0","id":2,"method":"tools/list","params":{}}),
    )
    .await;
    let names: Vec<&str> = listing["result"]["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["name"].as_str())
                .collect()
        })
        .unwrap_or_default();
    assert!(
        [
            "discover_nodes",
            "session_list",
            "session_create",
            "deliver_message"
        ]
        .iter()
        .all(|name| names.contains(name)),
        "{listing}"
    );
    let hints = |name: &str| {
        let tools = listing["result"]["tools"].as_array().unwrap();
        tools.iter().find(|tool| tool["name"] == name).unwrap()["annotations"].clone()
    };
    // Codex that cannot ask for approval refuses a write without these hints.
    assert_eq!(
        hints("mailbox_post"),
        json!({"readOnlyHint":false,"destructiveHint":false,"openWorldHint":false})
    );
    assert_eq!(hints("deliver_message"), json!({"readOnlyHint":false}));
    let call = json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":"discover_nodes","arguments":{}}});
    let response = wire_exchange(&mut write, &mut lines, &call).await;
    assert_eq!(
        response["result"]["structuredContent"]["fake"], "read",
        "{response}"
    );
    assert_eq!(app.0.load(Ordering::SeqCst), 1);
    // The inline contract exists for 2026-07-28 only: an older revision
    // declared in _meta is not a lifecycle this server answers.
    let inline = json!({"jsonrpc":"2.0","id":4,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2025-06-18","io.modelcontextprotocol/clientCapabilities":{}}}});
    let response = wire_exchange(&mut write, &mut lines, &inline).await;
    assert_eq!(response["error"]["code"], -32602, "{response}");
    drop(write);
    drop(lines);
    task.await.unwrap();
}

#[tokio::test]
async fn session_messages_last_keeps_only_the_newest_rows_at_the_wire_boundary() {
    struct HistoryPage { page: Value, calls: std::sync::Mutex<Vec<Option<usize>>> }
    impl ApplicationPort for HistoryPage {
        fn call<'a>(&'a self, _: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
            Box::pin(async move {
                let catalog::Request::Session(catalog::Session::Messages { last, .. }) = request else { panic!("expected message read") };
                self.calls.lock().unwrap().push(last);
                Some(CallToolResult::structured(self.page.clone()))
            })
        }
    }
    let rows: Vec<_> = (1..=200).map(|id| json!({"id":id,"role":"user","text":format!("synthetic message {id}")})).collect();
    let page = json!({"session_ref":"fixture","page":{"messages":rows,"complete":true,"next_cursor":null,"limitations":["Existing adapter limitation"]}});
    let app = Arc::new(HistoryPage {page:page.clone(),calls:std::sync::Mutex::new(Vec::new())});
    let caller = Caller::Principal(VerifiedPrincipal { id: PrincipalId("alice".into()) });
    let server = NativeServer::with_application(caller, app.clone());
    let (client, io) = tokio::io::duplex(65536);
    let task = tokio::spawn(async move { server.serve(io).await.unwrap().waiting().await.unwrap() });
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"}});
    for (id, last) in [(1,None),(2,Some(20)),(3,Some(200)),(4,Some(1)),(5,Some(0)),(6,Some(201))] {
        let mut args = json!({"session_ref":"fixture"});
        if let Some(n) = last { args["last"] = json!(n); }
        let response = wire_exchange(&mut write, &mut lines, &json!({"jsonrpc":"2.0","id":id,"method":"tools/call","params":{"_meta":meta,"name":"session_messages","arguments":args}})).await;
        let result = &response["result"];
        if matches!(last, Some(0 | 201)) {
            assert_eq!(result["structuredContent"]["code"], "invalid_arguments", "{response}");
            continue;
        }
        let content = &result["structuredContent"];
        if matches!(last,None|Some(200)) { assert_eq!(content, &page); }
        else {
            let n = last.unwrap() as usize;
            assert_eq!(content["page"]["messages"], json!(&rows[200-n..]), "newest rows must preserve adapter order");
            assert_eq!(content["page"]["complete"], false);
            let limits = content["page"]["limitations"].as_array().unwrap();
            assert!(limits.contains(&json!("Existing adapter limitation")) && limits.len() > 1, "must report the cut without losing prior limitations");
        }
        // MCP duplicates structured content in text; neither representation may retain the dropped history.
        let returned_text: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(&returned_text, content);
    }
    assert_eq!(*app.calls.lock().unwrap(), [None, Some(20), Some(200), Some(1)], "last reaches the adapter; invalid requests never do");
    drop(write); drop(lines); task.await.unwrap();
}

#[cfg(unix)]
#[tokio::test]
async fn coordination_write_receipts_are_short_at_the_wire_boundary() {
    use crate::application::coordination::{channel_store::ChannelStore, mailbox};

    struct CoordinationFixture {
        store: ChannelStore,
        next: AtomicUsize,
    }
    impl ApplicationPort for CoordinationFixture {
        fn call<'a>(&'a self, _: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
            Box::pin(async move {
                let catalog::Request::Coordination { name, arguments } = request else { panic!("expected coordination") };
                let i = self.next.fetch_add(1, Ordering::SeqCst);
                let ctx = mailbox::Context {
                    now_ms: 1000, at: "2026-12-26T00:00:00Z".into(), new_id: format!("m-{i}"),
                    new_key: format!("fixture-key-{i}"), via: "test".into(), session: Some("codex:fixture".into()),
                    mark: None, public_base: "https://fixture.invalid/".into(), harnesses: Default::default,
                };
                Some(match mailbox::call(&self.store, name, arguments, &ctx) {
                    Ok(value) => CallToolResult::structured(value),
                    Err(code) => CallToolResult::structured_error(json!({"code":code})),
                })
            })
        }
    }
    let root = tempfile::tempdir().unwrap();
    let app = Arc::new(CoordinationFixture { store: ChannelStore::new(root.path()), next: AtomicUsize::new(0) });
    let caller = Caller::Principal(VerifiedPrincipal { id: PrincipalId("alice".into()) });
    let server = NativeServer::with_application(caller, app);
    let (client, io) = tokio::io::duplex(65536);
    let task = tokio::spawn(async move { server.serve(io).await.unwrap().waiting().await.unwrap() });
    let (read, mut write) = tokio::io::split(client);
    let mut lines = BufReader::new(read).lines();
    let meta = json!({"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{},"io.modelcontextprotocol/clientInfo":{"name":"fixture","version":"1"}});
    let long = "x".repeat(4096);
    let todo = "y".repeat(1024); // The real store bounds each todo at 2 KiB.
    let calls = [
        ("goal_set", json!({"topic":"fixture","me":"author","id":"free-item","state":"open","text":long,"check":"synthetic check"})),
        ("mailbox_post", json!({"topic":"fixture","me":"alice","text":long,"nonce":"same","tag":"report"})),
        ("mailbox_post", json!({"topic":"fixture","me":"alice","text":long,"nonce":"same","tag":"report"})),
        ("goal_set", json!({"topic":"fixture","me":"alice","text":long,"check":long,"todos":[{"text":todo,"state":"pending"}]})),
        ("goal_list", json!({"topic":"fixture"})),
        ("mailbox_read", json!({"topic":"fixture","all":true})),
    ];
    let mut first = None;
    let mut receipts = Vec::new();
    for (i, (name, args)) in calls.into_iter().enumerate() {
        let reply = wire_exchange(&mut write, &mut lines, &json!({"jsonrpc":"2.0","id":i+1,"method":"tools/call","params":{"_meta":meta,"name":name,"arguments":args}})).await;
        let result = &reply["result"];
        assert_ne!(result["isError"], true, "{reply}");
        let receipt = &result["structuredContent"];
        if i == 4 {
            assert!(receipt["goals"].as_array().unwrap().iter().any(|goal| goal["text"] == long && goal["check"] == long && goal["todos"][0]["text"] == todo), "read keeps the full saved goal");
            continue;
        }
        if i == 5 {
            assert!(receipt["posts"].as_array().unwrap().iter().any(|post| post["text"] == long), "read retains the full saved letter");
            continue;
        }
        let text_mirror: Value = serde_json::from_str(result["content"][0]["text"].as_str().unwrap()).unwrap();
        assert_eq!(&text_mirror, receipt);
        let bytes = serde_json::to_vec(result).unwrap().len();
        let returned = serde_json::to_string(receipt).unwrap();
        receipts.push((name, bytes, returned.contains(&long) || returned.contains(&todo)));
        if i == 0 { assert_eq!(receipt["task"]["id"], "free-item"); }
        if i == 1 {
            assert!(receipt["post"]["seq"].is_u64() && receipt["post"]["id"].is_string());
            assert!(receipt["wakes"].is_array());
            assert_eq!(receipt["duplicate"], false);
            assert_eq!(receipt["freeWork"]["total"], 1);
            assert_eq!(receipt["freeWork"]["ids"], json!(["free-item"]));
            first = Some(receipt["post"]["seq"].clone());
        }
        if i == 2 {
            assert_eq!(receipt["duplicate"], true);
            assert_eq!(Some(receipt["post"]["seq"].clone()), first);
        }
        if i == 3 { assert_eq!(receipt["goal"]["state"], "active"); }
    }
    assert!(receipts.iter().all(|(_, bytes, echoed)| *bytes < 1024 && !echoed), "write receipt sizes: {receipts:?}");
    drop(write); drop(lines); task.await.unwrap();
}
