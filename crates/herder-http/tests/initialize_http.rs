//! Standard `initialize` clients enter the same Streamable HTTP door as
//! 2026-07-28 discover clients. This mirrors the `/mcp` composition of
//! `crates/herder-http/src/main.rs`: sessionless, JSON responses.
use herder::{
    auth::identity::{Caller, ConnectionIdentity},
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort, NativeServer},
    },
};
use rmcp::{
    model::CallToolResult,
    transport::streamable_http_server::{
        StreamableHttpServerConfig, StreamableHttpService, session::local::LocalSessionManager,
    },
};
use serde_json::{Value, json};
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

struct FakeApp(AtomicUsize);
impl ApplicationPort for FakeApp {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            assert!(matches!(
                request,
                catalog::Request::Discover(catalog::Discover::Instances { .. })
            ));
            self.0.fetch_add(1, Ordering::SeqCst);
            Some(CallToolResult::structured(json!({"fake": "read"})))
        })
    }
}

struct Door {
    url: String,
    app: Arc<FakeApp>,
    task: tokio::task::JoinHandle<()>,
}
impl Drop for Door {
    fn drop(&mut self) {
        self.task.abort();
    }
}

async fn door() -> Door {
    let app = Arc::new(FakeApp(AtomicUsize::new(0)));
    let server = Arc::new(NativeServer::with_application(Caller::Unknown, app.clone()));
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        axum::serve(listener, axum::Router::new().nest_service("/mcp", service))
            .await
            .unwrap();
    });
    Door { url, app, task }
}

async fn post(
    client: &reqwest::Client,
    url: &str,
    headers: &[(&str, &str)],
    body: Value,
) -> (reqwest::StatusCode, Value) {
    let mut request = client
        .post(url)
        .header("accept", "application/json, text/event-stream");
    for (name, value) in headers {
        request = request.header(*name, *value);
    }
    let response = request.json(&body).send().await.unwrap();
    let status = response.status();
    let text = response.text().await.unwrap();
    let reply = if text.trim_start().starts_with('{') {
        serde_json::from_str(&text).unwrap()
    } else {
        Value::Null
    };
    (status, reply)
}

fn rpc(method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":1,"method":method,"params":params})
}

fn initialize(version: &str) -> Value {
    rpc(
        "initialize",
        json!({"protocolVersion":version,"capabilities":{},"clientInfo":{"name":"standard-client","version":"1"}}),
    )
}

fn meta(version: &str) -> Value {
    json!({"io.modelcontextprotocol/protocolVersion":version,"io.modelcontextprotocol/clientCapabilities":{}})
}

fn tool_names(listing: &Value) -> Vec<&str> {
    listing["result"]["tools"]
        .as_array()
        .map(|tools| {
            tools
                .iter()
                .filter_map(|tool| tool["name"].as_str())
                .collect()
        })
        .unwrap_or_default()
}

#[tokio::test]
async fn hand_out_guide_is_discoverable_and_readable_over_http() {
    let door = door().await;
    let client = reqwest::Client::new();
    let (_, reply) = post(&client, &door.url, &[], initialize("2025-11-25")).await;
    let instructions = reply["result"]["instructions"].as_str().unwrap();
    let uri = "skill://via-herder/SKILL.md";
    assert!((2..=3).contains(&instructions.lines().count()));
    assert!(instructions.len() <= 580, "startup instructions grew: {instructions}");
    for hint in ["Authorized project work", "goal_list", "goal_set", "own me", "after", "human_request_create", "remind true",
        "Guide grants no permissions", "Read shared memory with project_memory_read.", uri] {
        assert!(instructions.contains(hint), "{instructions}");
    }
    let headers = [("mcp-protocol-version", "2025-11-25")];
    let guide = include_str!("../../../docs/system/via-herder/SKILL.md");
    for phrase in ["веди план через пастуха", "создай глобальный план через пастуха", "работай через пастуха"] {
        assert!(guide.contains(phrase), "missing owner phrase {phrase}: {guide}");
    }
    for hint in ["owner-authorized", "stable `me`", "32 dependencies", "wake.on",
        "not secrets", "no permissions"] {
        assert!(guide.contains(hint), "{guide}");
    }
    let mut metadata = meta("2026-07-28");
    metadata["io.modelcontextprotocol/clientCapabilities"] =
        json!({"extensions":{"io.modelcontextprotocol/skills":{}}});
    let (status, skills) = post(
        &client,
        &door.url,
        &[("mcp-protocol-version", "2026-07-28"), ("mcp-method", "skills/list")],
        rpc("skills/list", json!({"_meta":metadata})),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::OK, "{skills}");
    assert_eq!(skills["result"]["skills"][0]["uri"], uri, "{skills}");
    for (method, params, pointer, expected) in [
        ("resources/list", json!({}), "/resources/0/uri", uri),
        ("resources/read", json!({"uri":uri}), "/contents/0/text", guide),
        ("prompts/list", json!({}), "/prompts/0/name", "via-herder"),
        ("prompts/get", json!({"name":"via-herder"}), "/messages/0/content/text", guide),
    ] {
        let (status, reply) = post(&client, &door.url, &headers, rpc(method, params)).await;
        assert_eq!(status, reqwest::StatusCode::OK, "{reply}");
        assert_eq!(reply["result"].pointer(pointer), Some(&json!(expected)), "{reply}");
        if matches!(method, "resources/read" | "prompts/get") {
            let served = reply["result"].pointer(pointer).unwrap().as_str().unwrap();
            let command = |label: &str| -> Value {
                let prefix = format!("{label}: `goal_set ");
                let raw = served.lines().find_map(|line| line.strip_prefix(&prefix))
                    .and_then(|line| line.strip_suffix('`'))
                    .unwrap_or_else(|| panic!("served guide lacks {label}"));
                serde_json::from_str(raw).expect("served command is valid JSON")
            };
            let plan = command("Plan command");
            let direction = command("Direction command");
            let work = command("Work command");
            for example in [&plan, &direction, &work] {
                assert_eq!(example["gain"], "owner");
            }
            assert!(served.contains("Only use `gain: owner` for work the owner requested."));
            assert_eq!(plan["level"], "goal");
            assert_eq!(plan["lead"], plan["me"]);
            assert!(plan.get("size").is_none());
            assert_eq!(direction["level"], "direction");
            assert_eq!(direction["parent"], plan["id"]);
            assert!(direction.get("lead").is_none());
            assert!(direction.get("size").is_none());
            assert_eq!(work["state"], "open");
            assert_eq!(work["parent"], direction["id"]);
            assert_eq!(work["size"], "M");
            assert!(work.get("level").is_none() && work.get("lead").is_none());
            assert!(served.contains("Only for the micro-goal, stop after filing."));
            assert!(served.contains("For the global plan, remain its lead and keep deciding branches."));
        }
    }
}

/// MCP Apps (`io.modelcontextprotocol/ui`): the tool names a page, the client
/// reads it and shows it in the chat. The page asks for the data itself.
#[tokio::test]
async fn the_progress_window_is_offered_read_and_opened_over_http() {
    let door = door().await;
    let client = reqwest::Client::new();
    let headers = [("mcp-protocol-version", "2025-11-25")];
    let (_, reply) = post(&client, &door.url, &headers, rpc("tools/list", json!({}))).await;
    let tools = reply["result"]["tools"].as_array().unwrap();
    let tool = tools.iter().find(|tool| tool["name"] == "progress_show").expect("progress_show is listed");
    assert_eq!(tool["annotations"]["readOnlyHint"], true, "{tool}");
    let uri = tool["_meta"]["ui"]["resourceUri"].as_str().expect("the tool names its window");
    assert!(uri.starts_with("ui://"), "{uri}");
    let windows = tools.iter().filter(|tool| tool["_meta"]["ui"].is_object()).count();
    assert_eq!(windows, 1, "no other tool opens a window");

    let (_, reply) = post(&client, &door.url, &headers, rpc("resources/list", json!({}))).await;
    let listed = reply["result"]["resources"].as_array().unwrap();
    assert!(listed.iter().any(|item| item["uri"] == uri && item["mimeType"] == "text/html;profile=mcp-app"), "{reply}");
    let (_, reply) = post(&client, &door.url, &headers, rpc("resources/read", json!({"uri":uri}))).await;
    let page = &reply["result"]["contents"][0];
    assert_eq!((&page["uri"], &page["mimeType"]), (&json!(uri), &json!("text/html;profile=mcp-app")), "{reply}");
    let html = page["text"].as_str().unwrap();
    assert!(html.starts_with("<!DOCTYPE html>"));
    // The page may call only tools that exist, and loads nothing from outside.
    for name in ["goal_list", "workflow_runs", "goal_set"] {
        assert!(html.contains(name) && tools.iter().any(|tool| tool["name"] == name), "{name}");
    }
    assert!(!html.contains("src=\"http") && !html.contains("rel=\"stylesheet\""));

    let open = rpc("tools/call", json!({"name":"progress_show","arguments":{"topic":"agent-herder"}}));
    let (_, reply) = post(&client, &door.url, &headers, open).await;
    let result = &reply["result"];
    assert_ne!(result["isError"], true, "{reply}");
    assert!(result.to_string().len() < 400, "the answer costs the model almost nothing: {result}");
    assert_eq!(door.app.0.load(Ordering::SeqCst), 0, "opening the window reads nothing");
}

#[tokio::test]
async fn standard_initialize_clients_enter_the_sessionless_door() {
    let door = door().await;
    let client = reqwest::Client::new();
    // A standard client's handshake: no Mcp-Method, no version header.
    for version in ["2025-06-18", "2025-11-25", "2025-03-26", "2024-11-05"] {
        let (status, reply) = post(&client, &door.url, &[], initialize(version)).await;
        assert_eq!(status, reqwest::StatusCode::OK, "{version}: {reply}");
        assert_eq!(reply["result"]["protocolVersion"], version, "{reply}");
        assert!(
            reply["result"]["capabilities"]["tools"].is_object(),
            "{reply}"
        );
    }
    // A revision without a handshake is answered with the newest one that has it.
    let (status, reply) = post(&client, &door.url, &[], initialize("2026-07-28")).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{reply}");
    assert_eq!(reply["result"]["protocolVersion"], "2025-11-25", "{reply}");
    // The version header may accompany the handshake and then names the body version.
    let (status, reply) = post(
        &client,
        &door.url,
        &[("mcp-protocol-version", "2025-06-18")],
        initialize("2025-06-18"),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::OK, "{reply}");
    assert_eq!(reply["result"]["protocolVersion"], "2025-06-18", "{reply}");
    let (status, _) = post(
        &client,
        &door.url,
        &[("mcp-protocol-version", "2025-11-25")],
        initialize("2025-06-18"),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST);
    // Requests on the negotiated revision name it in the header and carry no inline _meta.
    let legacy = [("mcp-protocol-version", "2025-06-18")];
    let (status, _) = post(
        &client,
        &door.url,
        &legacy,
        json!({"jsonrpc":"2.0","method":"notifications/initialized"}),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::ACCEPTED);
    let (status, listing) = post(&client, &door.url, &legacy, rpc("tools/list", json!({}))).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{listing}");
    let names = tool_names(&listing);
    assert_eq!(names.len(), catalog::discovery().len(), "{listing}");
    assert!(
        [
            "discover_instances",
            "session_list",
            "session_create",
            "deliver_message"
        ]
        .iter()
        .all(|name| names.contains(name)),
        "{listing}"
    );
    let call = rpc(
        "tools/call",
        json!({"name":"discover_instances","arguments":{}}),
    );
    let (status, reply) = post(&client, &door.url, &legacy, call).await;
    assert_eq!(status, reqwest::StatusCode::OK, "{reply}");
    assert_eq!(
        reply["result"]["structuredContent"]["fake"], "read",
        "{reply}"
    );
    assert_eq!(door.app.0.load(Ordering::SeqCst), 1);
    // The inline contract exists for 2026-07-28 only.
    let (_, reply) = post(
        &client,
        &door.url,
        &legacy,
        rpc("tools/list", json!({"_meta": meta("2025-06-18")})),
    )
    .await;
    assert_eq!(reply["error"]["code"], -32602, "{reply}");
    assert!(reply.get("result").is_none(), "{reply}");
}

#[tokio::test]
async fn discover_2026_07_28_wire_is_unchanged() {
    let door = door().await;
    let client = reqwest::Client::new();
    let (status, reply) = post(
        &client,
        &door.url,
        &[
            ("mcp-protocol-version", "2026-07-28"),
            ("mcp-method", "server/discover"),
        ],
        rpc("server/discover", json!({"_meta": meta("2026-07-28")})),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::OK, "{reply}");
    let versions: Vec<&str> = reply["result"]["supportedVersions"]
        .as_array()
        .map(|versions| versions.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    assert_eq!(
        versions,
        [
            "2024-11-05",
            "2025-03-26",
            "2025-06-18",
            "2025-11-25",
            "2026-07-28"
        ],
        "{reply}"
    );
    let listing = [
        ("mcp-protocol-version", "2026-07-28"),
        ("mcp-method", "tools/list"),
    ];
    let (status, reply) = post(
        &client,
        &door.url,
        &listing,
        rpc("tools/list", json!({"_meta": meta("2026-07-28")})),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::OK, "{reply}");
    assert_eq!(
        tool_names(&reply).len(),
        catalog::discovery().len(),
        "{reply}"
    );
    // A 2026-07-28 request still needs Mcp-Method and the inline metadata.
    let (status, reply) = post(
        &client,
        &door.url,
        &[("mcp-protocol-version", "2026-07-28")],
        rpc("tools/list", json!({"_meta": meta("2026-07-28")})),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{reply}");
    assert_eq!(reply["error"]["code"], -32020, "{reply}");
    let (status, reply) = post(&client, &door.url, &listing, rpc("tools/list", json!({}))).await;
    assert_eq!(status, reqwest::StatusCode::BAD_REQUEST, "{reply}");
    assert_eq!(reply["error"]["code"], -32602, "{reply}");
}
