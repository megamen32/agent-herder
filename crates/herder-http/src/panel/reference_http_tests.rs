//! The link of an alarm (30.12.2026) over the panel's real HTTP; only the owners are faked.
use super::*;
use herder::{application::scoped_stop::{ScopedAuthority, mcp_task_server::ScopedTaskServer}, auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal}, mcp::transport::{ApplicationFuture, ApplicationPort}};
use rmcp::model::CallToolResult;

struct Owner(Value);
impl ApplicationPort for Owner {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        assert!(matches!(request, catalog::Request::Sessions(_)), "{request:?}");
        Box::pin(async move { Some(CallToolResult::structured(self.0.clone())) })
    }
}

#[tokio::test]
async fn the_link_of_an_alarm_names_the_machine_and_the_native_session() {
    let dir = tempfile::tempdir().unwrap();
    let authority = Arc::new(ScopedAuthority::new(dir.path().join("db"), dir.path().join("gate"), "fixture".into()).unwrap());
    let owner = |rows: Value| {
        let who = VerifiedPrincipal { id: PrincipalId("fixture-owner".into()) };
        let page = Owner(json!({"sessions":rows,"complete":true}));
        Arc::new(ScopedTaskServer::new(ConnectionIdentity::new(Caller::Principal(who), None), vec![], authority.clone(), Arc::new(page)))
    };
    let codex = owner(json!([{"id":"0199-native","session_ref":"session:549bec"}]));
    let other = owner(json!([{"id":"ses_1","session_ref":"session:other"}]));
    let sources = vec![listing::Source::new("i1", "server-88", "opencode", other.clone()), listing::Source::new("i2", "server-100", "codex", codex)];
    let panel = Panel { sources: listing::fixed_sources(sources), server: other.into(), harness: "opencode".into(), host: "server-88".into() };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}/api/session-reference", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, routes(panel, None, false, false, false)).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for (link, status, body) in [
        ("session%3Asession%3A549bec", 200, json!({"harness":"codex","id":"0199-native","hostId":"server-100"})),
        ("session%3A549bec", 200, json!({"harness":"codex","id":"0199-native","hostId":"server-100"})),
        ("session%3Agone", 404, json!({"error":"session_reference_unknown"})),
    ] {
        let reply = client.get(format!("{base}/{link}")).send().await.unwrap();
        assert_eq!(reply.status().as_u16(), status, "{link}");
        assert_eq!(reply.json::<Value>().await.unwrap(), body, "{link}");
    }
    server.abort();
}
