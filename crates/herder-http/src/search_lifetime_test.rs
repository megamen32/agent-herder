use axum::{body::Body, http::Request};
use herder::{
    auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort, NativeServer},
    },
};
use rmcp::{
    model::CallToolResult,
    transport::streamable_http_server::{
        session::local::LocalSessionManager, StreamableHttpServerConfig, StreamableHttpService,
    },
};
use serde_json::json;
use std::{sync::Arc, time::Duration};
use tokio::sync::{Notify, Semaphore};

#[derive(Default)]
struct SearchProbe {
    entered: Notify,
    exited: Notify,
    release: Notify,
}

struct OnExit<'a>(&'a Notify);

impl Drop for OnExit<'_> {
    fn drop(&mut self) {
        self.0.notify_one();
    }
}

impl ApplicationPort for SearchProbe {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            assert!(matches!(
                request,
                catalog::Request::Search(catalog::Search::Search { .. })
            ));
            let _exited = OnExit(&self.exited);
            self.entered.notify_one();
            self.release.notified().await;
            Some(CallToolResult::structured(json!({"hits":[]})))
        })
    }
}

#[tokio::test]
async fn abandoned_search_stops_and_returns_its_node_slot() {
    let app = Arc::new(SearchProbe::default());
    let caller = Caller::Principal(VerifiedPrincipal {
        id: PrincipalId("fixture".into()),
    });
    let mut server = NativeServer::with_application(caller, app.clone()).with_owner_isolation();
    let node = Arc::new(Semaphore::new(1));
    server.set_node_slots(node.clone());
    let service = StreamableHttpService::new(
        move || Ok(server.clone()),
        Arc::new(LocalSessionManager::default()),
        StreamableHttpServerConfig::default()
            .with_legacy_session_mode(false)
            .with_json_response(true)
            .with_allowed_hosts(["fixture.test"]),
    );
    let request = Request::post("/mcp")
        .header("host", "fixture.test")
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", "tools/call")
        .header("mcp-name", "search_sessions")
        .body(Body::from(json!({
            "jsonrpc":"2.0","id":1,"method":"tools/call",
            "params":{
                "_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}},
                "name":"search_sessions","arguments":{"query":"fixture"}
            }
        }).to_string())).unwrap();
    let mut response = Box::pin(service.handle(request));
    let entered = tokio::select! {
        entered = tokio::time::timeout(Duration::from_secs(2), app.entered.notified()) => entered,
        response = &mut response => panic!("search returned before the caller left: {}", response.status()),
    };
    let slots_while_searching = node.available_permits();
    drop(response); // Same drop boundary as a disconnected stateless HTTP client.
    let stopped = tokio::time::timeout(Duration::from_secs(2), async {
        app.exited.notified().await;
        node.acquire().await.unwrap()
    })
    .await;
    app.release.notify_one(); // Also unblock the fixture against the old server.
    entered.expect("HTTP search must reach the application");
    assert_eq!(slots_while_searching, 0, "search must occupy the slot");
    assert!(
        stopped.is_ok(),
        "an abandoned search must end and free the slot within seconds"
    );
}
