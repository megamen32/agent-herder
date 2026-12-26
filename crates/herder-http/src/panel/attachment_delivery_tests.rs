//! Invalid attachment intent is refused before I/O; valid uploads are bound to the selected owner.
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
async fn malformed_message_attachments_are_explicitly_refused_without_delivery() {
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
    let result = client.post(url).json(&json!({"hostId":"fixture-host","humanRequested":true,"inputId":"synthetic-id","mode":"queue","message":"draft", "attachmentIds":["../file"]})).send().await.unwrap();
    assert_eq!(result.status(), reqwest::StatusCode::BAD_REQUEST);
    let body = result.json::<Value>().await.unwrap();
    assert_eq!(body["code"], "attachment_invalid");
    assert_eq!(body["effect"], "none");
    assert_eq!(fixture.0.load(Ordering::SeqCst), 0);
    server.abort();
}

#[derive(Default)]
struct DeclaredOwner(AtomicUsize);
impl ApplicationPort for DeclaredOwner {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let result = match request {
                catalog::Request::Session(catalog::Session::Resolve {
                    harness,
                    native_session_id,
                    node_ref,
                }) => {
                    assert_eq!(
                        (harness.as_str(), native_session_id.as_str()),
                        ("fixture", "same-id")
                    );
                    match node_ref.as_deref() {
                        Some("host-a") => {
                            json!({"session_ref":"session:a","owner":{"instance_ref":"instance-a","node_ref":"host-a","harness":"fixture","native_session_id":"same-id"}})
                        }
                        Some("host-b") => {
                            json!({"session_ref":"session:b","owner":{"instance_ref":"instance-b","node_ref":"host-b","harness":"fixture","native_session_id":"same-id"}})
                        }
                        _ => panic!("missing explicit host"),
                    }
                }
                catalog::Request::Sessions(catalog::Sessions::List { .. }) => {
                    json!({"sessions":[{"session_ref":"session:a","id":"same-id","title":"fixture"}]})
                }
                catalog::Request::Session(catalog::Session::Messages { session_ref, .. }) => {
                    assert_eq!(session_ref, "session:a");
                    json!({"page":{"messages":[],"complete":true}})
                }
                catalog::Request::Discover(catalog::Discover::Instances { node_ref }) => {
                    let (host, instance) = match node_ref.as_deref() {
                        Some("host-a") => ("host-a", "instance-a"),
                        Some("host-b") => ("host-b", "instance-b"),
                        _ => panic!("unknown fixture host"),
                    };
                    json!({"instances":[{"instance_ref":instance,"node_ref":host,"harness":"fixture","availability":"available","capabilities":{"controlCapabilities":{"imageInput":true,"fileInput":true}}}]})
                }
                catalog::Request::Deliver(catalog::Deliver::Session {
                    session_ref,
                    message,
                    attachments,
                    request_key,
                    ..
                }) => {
                    assert_eq!(
                        (session_ref.as_str(), message.as_str(), request_key.as_str()),
                        ("session:a", "synthetic body", "once")
                    );
                    let files = attachments.expect("attachment delivery");
                    assert_eq!(files.len(), 1);
                    assert_eq!(
                        (
                            files[0].name.as_str(),
                            files[0].mime_type.as_str(),
                            files[0].data_base64.as_str()
                        ),
                        ("fixture.txt", "text/plain", "aGVsbG8=")
                    );
                    self.0.fetch_add(1, Ordering::SeqCst);
                    json!({"outcome":"confirmed"})
                }
                _ => panic!("unexpected fixture request {request:?}"),
            };
            Some(rmcp::model::CallToolResult::structured(result))
        })
    }
}

fn two_host_panel<P: ApplicationPort + 'static>(dir: &std::path::Path, fixture: Arc<P>) -> Panel {
    let authority = Arc::new(
        ScopedAuthority::new(
            dir.join("db"),
            dir.join("gate"),
            "fixture".into(),
        )
        .unwrap(),
    );
    let owner = Arc::new(ScopedTaskServer::new(
        ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal {
                id: PrincipalId("fixture-owner".into()),
            }),
            None,
        ),
        vec![],
        authority,
        fixture,
    ));
    Panel {
        sources: fixed_sources(vec![
            Source::new("instance-a", "host-a", "fixture", owner.clone()),
            Source::new("instance-b", "host-b", "fixture", owner.clone()),
        ]),
        server: owner.into(),
        harness: "fixture".into(),
        host: "host-a".into(),
    }
}

/// Owner whose capability lookup never answers; everything else works.
struct SilentDiscovery(DeclaredOwner);
impl ApplicationPort for SilentDiscovery {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        if matches!(request, catalog::Request::Discover(_)) {
            return Box::pin(std::future::pending());
        }
        self.0.call(identity, request)
    }
}

#[tokio::test]
async fn an_unanswered_capability_lookup_holds_neither_the_chat_nor_the_attachment() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Arc::new(SilentDiscovery(DeclaredOwner::default()));
    let panel = two_host_panel(dir.path(), fixture.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let store = attachments::Directory(Some(dir.path().join("attachments")));
    let route = routes_with_store(panel, None, false, false, store);
    let server = tokio::spawn(async move { axum::serve(listener, route).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let page = client
        .get(format!("{base}/api/sessions/fixture/same-id/details?hostId=host-a"))
        .timeout(std::time::Duration::from_secs(6))
        .send()
        .await
        .expect("the chat opens without the capability answer")
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(page["messages"], json!([]));
    assert_eq!(page["attachmentDelivery"]["available"], true);
    assert_eq!(page["attachmentDelivery"]["reason"], "attachment_capabilities_unknown");
    let send = async |path: &str, body: Value| {
        let request = client.post(format!("{base}{path}")).json(&body);
        let answer = request.timeout(std::time::Duration::from_secs(6)).send().await;
        let answer = answer.expect("an upload or send does not hang either");
        answer.error_for_status().unwrap().json::<Value>().await.unwrap()
    };
    let file = send("/api/session-files", json!({"hostId":"host-a","instanceRef":"instance-a","sessionRef":"session:a","harness":"fixture","sessionId":"same-id","fileName":"fixture.txt","mimeType":"text/plain","dataBase64":"aGVsbG8="})).await;
    send("/api/sessions/fixture/same-id/message", json!({"hostId":"host-a","humanRequested":true,"inputId":"once","mode":"queue","message":"synthetic body","attachmentIds":[file["id"]]})).await;
    assert_eq!(fixture.0.0.load(Ordering::SeqCst), 1);
    server.abort();
}

#[tokio::test]
async fn exact_declared_owner_details_advertise_the_inline_delivery_budget() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Arc::new(DeclaredOwner::default());
    let panel = two_host_panel(dir.path(), fixture.clone());
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let store = dir.path().join("attachments");
    let route = routes_with_store(
        panel,
        None,
        false,
        false,
        attachments::Directory(Some(store.clone())),
    );
    let server = tokio::spawn(async move { axum::serve(listener, route).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let details_url = format!("{base}/api/sessions/fixture/same-id/details?hostId=host-a");
    let page = client
        .get(&details_url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(page["attachmentDelivery"]["available"], true);
    assert_eq!(page["attachmentDelivery"]["maxBytes"], 2 * 1024 * 1024);
    assert_eq!(page["attachmentDelivery"]["maxFiles"], 16);
    let mut upload = json!({"hostId":"host-a","instanceRef":"instance-a","sessionRef":"session:a","harness":"fixture","sessionId":"same-id","fileName":"fixture.txt","mimeType":"text/plain","dataBase64":"aGVsbG8="});
    let file = client
        .post(format!("{base}/api/session-files"))
        .json(&upload)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    let refreshed = client
        .get(&details_url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(page["attachmentDelivery"], refreshed["attachmentDelivery"]);
    let message_url = format!("{base}/api/sessions/fixture/same-id/message");
    let mut message = json!({"hostId":"host-b","humanRequested":true,"inputId":"once","mode":"queue","message":"synthetic body","attachmentIds":[file["id"]]});
    let wrong = client
        .post(&message_url)
        .json(&message)
        .send()
        .await
        .unwrap();
    assert_eq!(wrong.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(
        wrong.json::<Value>().await.unwrap()["code"],
        "attachment_reattach"
    );
    upload["hostId"] = json!("host-b"); // stale instance and session declaration
    assert_eq!(
        client
            .post(format!("{base}/api/session-files"))
            .json(&upload)
            .send()
            .await
            .unwrap()
            .status(),
        reqwest::StatusCode::BAD_REQUEST
    );
    assert_eq!(fixture.0.load(Ordering::SeqCst), 0);
    message["hostId"] = json!("host-a");
    let result = client
        .post(&message_url)
        .json(&message)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(result["admitted"], true);
    assert_eq!(fixture.0.load(Ordering::SeqCst), 1);
    server.abort();
}
