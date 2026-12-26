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
