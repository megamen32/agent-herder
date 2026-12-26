//! An unsupported attachment must be refused before any owner operation.
use super::*;
use herder::{
    application::scoped_stop::{ScopedAuthority, mcp_task_server::ScopedTaskServer},
    auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
    mcp::transport::{ApplicationFuture, ApplicationPort},
};
use std::sync::atomic::{AtomicUsize, Ordering};

#[derive(Default)]
struct NoDelivery(AtomicUsize);
impl ApplicationPort for NoDelivery {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, _: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            self.0.fetch_add(1, Ordering::SeqCst);
            panic!("attachment refusal must happen before any owner call")
        })
    }
}

#[tokio::test]
async fn unsupported_message_attachments_are_explicitly_refused_without_delivery() {
    let dir = tempfile::tempdir().unwrap();
    let authority = Arc::new(
        ScopedAuthority::new(
            dir.path().join("db"),
            dir.path().join("gate"),
            "fixture".into(),
        )
        .unwrap(),
    );
    let fixture = Arc::new(NoDelivery::default());
    let owner = Arc::new(ScopedTaskServer::new(
        ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal {
                id: PrincipalId("fixture-owner".into()),
            }),
            None,
        ),
        vec![],
        authority,
        fixture.clone(),
    ));
    let panel = Panel {
        sources: fixed_sources(vec![Source::new(
            "fixture-instance",
            "fixture-host",
            "codex",
            owner.clone(),
        )]),
        server: owner.into(),
        harness: "codex".into(),
        host: "fixture-host".into(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/api/sessions/codex/fixture-session/message",
        listener.local_addr().unwrap()
    );
    let server = tokio::spawn(async move {
        axum::serve(listener, routes(panel, None, false, false))
            .await
            .unwrap()
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let result = client.post(url).json(&json!({"hostId":"fixture-host","humanRequested":true,"inputId":"synthetic-id","mode":"queue","message":"draft", "attachmentIds":["a".repeat(64)]})).send().await.unwrap();
    assert_eq!(result.status(), reqwest::StatusCode::NOT_IMPLEMENTED);
    let body = result.json::<Value>().await.unwrap();
    assert_eq!(body["code"], "attachment_delivery_not_ported");
    assert_eq!(body["effect"], "none");
    assert_eq!(fixture.0.load(Ordering::SeqCst), 0);
    server.abort();
}


#[derive(Default)]
struct DeclaredOwner;
impl ApplicationPort for DeclaredOwner {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let result = match request {
                catalog::Request::Session(catalog::Session::Resolve { harness, native_session_id, node_ref }) => {
                    assert_eq!((harness.as_str(), native_session_id.as_str(), node_ref.as_deref()), ("fixture", "same-id", Some("host-a")));
                    json!({"session_ref":"session:a","owner":{"instance_ref":"instance-a","node_ref":"host-a","harness":"fixture","native_session_id":"same-id"}})
                }
                catalog::Request::Sessions(catalog::Sessions::List { .. }) => json!({"sessions":[{"session_ref":"session:a","id":"same-id","title":"fixture"}]}),
                catalog::Request::Session(catalog::Session::Messages { session_ref, .. }) => {
                    assert_eq!(session_ref, "session:a");
                    json!({"page":{"messages":[],"complete":true}})
                }
                catalog::Request::Discover(catalog::Discover::Instances { node_ref }) => {
                    assert_eq!(node_ref.as_deref(), Some("host-a"));
                    json!({"instances":[{"instance_ref":"instance-a","node_ref":"host-a","harness":"fixture","availability":"available","capabilities":{"controlCapabilities":{"imageInput":true,"fileInput":true}}}]})
                }
                _ => panic!("unexpected fixture request {request:?}"),
            };
            Some(rmcp::model::CallToolResult::structured(result))
        })
    }
}

#[tokio::test]
async fn exact_declared_owner_details_advertise_the_inline_delivery_budget() {
    let dir = tempfile::tempdir().unwrap();
    let authority = Arc::new(ScopedAuthority::new(dir.path().join("db"), dir.path().join("gate"), "fixture".into()).unwrap());
    let owner = Arc::new(ScopedTaskServer::new(ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: PrincipalId("fixture-owner".into()) }), None), vec![], authority, Arc::new(DeclaredOwner)));
    let panel = Panel { sources: fixed_sources(vec![Source::new("instance-a", "host-a", "fixture", owner.clone())]), server: owner.into(), harness: "fixture".into(), host: "host-a".into() };
    let Json(value) = details(State(panel), Path(("fixture".into(), "same-id".into())), Query(Detail { host_id: Some("host-a".into()), limit: None, cursor: None, before_message_id: None })).await.unwrap();
    assert_eq!(value["attachmentDelivery"]["available"], true);
    assert_eq!(value["attachmentDelivery"]["maxBytes"], 2 * 1024 * 1024);
    assert_eq!(value["attachmentDelivery"]["maxFiles"], 16);
}
