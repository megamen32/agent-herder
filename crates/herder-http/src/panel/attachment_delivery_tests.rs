//! Invalid attachment intent is refused before I/O; valid uploads are bound to the selected owner.
#[cfg(test)]
const FIXTURE_HARNESS: &str = "chatgpt";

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
struct DeclaredOwner(AtomicUsize, Option<Value>);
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
                catalog::Request::Session(catalog::Session::Context { session_ref }) => {
                    assert_eq!(session_ref.as_deref(), Some("session:a"));
                    json!({"session_ref":"session:a","node_ref":"host-a","instance_ref":"instance-a","address":{"native_session_id":"same-id","instance":{"node":"host-a","instance_id":"instance-a"}}})
                }
                catalog::Request::Discover(catalog::Discover::Instances { node_ref }) => {
                    let (host, instance) = match node_ref.as_deref() {
                        Some("host-a") => ("host-a", "instance-a"),
                        Some("host-b") => ("host-b", "instance-b"),
                        _ => panic!("unknown fixture host"),
                    };
                    let controls = self.1.clone().unwrap_or_else(|| json!({"imageInput":true,"fileInput":true}));
                    json!({"instances":[{"instance_ref":instance,"node_ref":host,"harness":"fixture","availability":"available","capabilities":{"controlCapabilities":controls}}]})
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
struct SilentDiscovery<P>(P);
impl<P: ApplicationPort> ApplicationPort for SilentDiscovery<P> {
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

/// The actual browser adapter declaration, carried through the HTTP details route.
#[tokio::test]
async fn browser_owner_attachment_controls_reach_the_chat_details() {
    use herder::adapters::browser::Provider;
    for (provider, allowed) in [(Provider::Zai, true), (Provider::DeepSeek, false), (Provider::ChatGpt, false)] {
        let dir = tempfile::tempdir().unwrap();
        let fixture = Arc::new(DeclaredOwner(AtomicUsize::new(0), Some(provider.control_capabilities())));
        let panel = two_host_panel(dir.path(), fixture.clone());
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let route = routes_with_store(panel, None, false, false, attachments::Directory(Some(dir.path().join("files"))));
        let server = tokio::spawn(async move { axum::serve(listener, route).await.unwrap() });
        let page = reqwest::Client::builder().no_proxy().build().unwrap()
            .get(format!("{base}/api/sessions/fixture/same-id/details?hostId=host-a"))
            .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
        let view = &page["attachmentDelivery"];
        assert_eq!(view["available"], allowed, "{provider:?}");
        assert_eq!(view["imageInput"], allowed, "{provider:?}");
        assert_eq!(view["fileInput"], allowed, "{provider:?}");
        assert_eq!(fixture.0.load(Ordering::SeqCst), 0);
        server.abort();
    }
}

const ORDINARY_CHAT: &str = "chatgpt::c0010000-0000-4000-8000-000000000001";
const DOT_CHAT: &str = "chatgpt::dot_0000000000000000000000000000000000000000000000000000000000000000_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
const DOT_TASK: &str = "chatgpt::dottask_bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
const MALFORMED_CHAT: &str = "chatgpt::malformed";
const LEGACY_CHAT: &str = "chatgpt::legacy";

fn fixture_declaration(allowed: bool) -> Value {
    json!({"imageInput":allowed,"fileInput":allowed,"maxFiles":16,"maxTotalBytes":2*1024*1024})
}

#[derive(Default)]
struct SessionAttachmentOwner {
    contexts: AtomicUsize,
    deliveries: AtomicUsize,
    context_mode: AtomicUsize,
}
impl ApplicationPort for SessionAttachmentOwner {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let chats = [ORDINARY_CHAT, DOT_CHAT, DOT_TASK, MALFORMED_CHAT, LEGACY_CHAT];
            let declaration = |id: &str| match id {
                ORDINARY_CHAT => Some(fixture_declaration(true)),
                DOT_CHAT | DOT_TASK => Some(fixture_declaration(false)),
                MALFORMED_CHAT => Some(json!({"imageInput":"true","fileInput":true,"maxFiles":16,"maxTotalBytes":2*1024*1024})),
                LEGACY_CHAT => None,
                _ => panic!("unknown fixture session"),
            };
            let result = match request {
                catalog::Request::Session(catalog::Session::Resolve { harness, native_session_id, node_ref }) => {
                    assert_eq!((harness.as_str(), node_ref.as_deref()), (FIXTURE_HARNESS, Some("fixture-host")));
                    assert!(chats.contains(&native_session_id.as_str()));
                    json!({"session_ref":native_session_id,"owner":{"node_ref":"fixture-host","instance_ref":"fixture-instance","harness":harness,"native_session_id":native_session_id}})
                }
                catalog::Request::Sessions(catalog::Sessions::List { .. }) => {
                    json!({"sessions":chats.map(|id| {
                        let mut row = json!({"session_ref":id,"id":id,"native":{"id":id,"meta":{}}});
                        if let Some(caps) = declaration(id) { row["native"]["meta"]["attachmentDelivery"] = caps; }
                        row
                    })})
                }
                catalog::Request::Session(catalog::Session::Messages { session_ref, .. }) => {
                    assert!(chats.contains(&session_ref.as_str()));
                    json!({"page":{"messages":[],"complete":true}})
                }
                catalog::Request::Session(catalog::Session::Context { session_ref }) => {
                    let id = session_ref.expect("exact session context");
                    assert!(chats.contains(&id.as_str()));
                    self.contexts.fetch_add(1, Ordering::SeqCst);
                    let mut result = json!({"session_ref":id,"node_ref":"fixture-host","instance_ref":"fixture-instance","address":{"instance":{"node":"fixture-host","instance_id":"fixture-instance"},"native_session_id":id}});
                    match self.context_mode.load(Ordering::SeqCst) {
                        1 => result["attachment_delivery"] = fixture_declaration(false),
                        2 => result["attachment_delivery"] = json!({"imageInput":"true","fileInput":true}),
                        3 => return Some(rmcp::model::CallToolResult::structured_error(json!({"code":"scope_unavailable","effect":"none"}))),
                        4 => {
                            result["address"]["native_session_id"] = json!(DOT_CHAT);
                            result["attachment_delivery"] = fixture_declaration(true);
                        }
                        _ => if let Some(caps) = declaration(&id) { result["attachment_delivery"] = caps; },
                    }
                    result
                }
                catalog::Request::Discover(catalog::Discover::Instances { node_ref }) => {
                    assert_eq!(node_ref.as_deref(), Some("fixture-host"));
                    // Native ChatGPT does not declare global image/file input.
                    json!({"instances":[{"instance_ref":"fixture-instance","node_ref":"fixture-host","harness":FIXTURE_HARNESS,"availability":"available","capabilities":{"controlCapabilities":{"sessionAttachmentDeliveryV1":true},"browserFeatures":{"attachments":true}}}]})
                }
                catalog::Request::Deliver(catalog::Deliver::Session { session_ref, request_key, message, attachments, .. }) => {
                    assert_eq!(session_ref, ORDINARY_CHAT);
                    self.deliveries.fetch_add(1, Ordering::SeqCst);
                    if request_key == "text-only" {
                        assert_eq!(message, "text only");
                        assert!(attachments.is_none());
                    } else {
                        assert_eq!(message, "fixture body and file");
                        let files = attachments.expect("exact synthetic attachment");
                        assert_eq!(files.len(), 1);
                        assert_eq!((files[0].name.as_str(),files[0].mime_type.as_str(),files[0].data_base64.as_str()), ("fixture.txt","text/plain","aGVsbG8="));
                    }
                    if request_key == "lost-ack" {
                        return Some(rmcp::model::CallToolResult::structured_error(json!({"code":"outcome_unknown","effect":"unknown","retry":"forbidden"})));
                    }
                    assert!(matches!(request_key.as_str(), "once" | "text-only"));
                    json!({"outcome":"confirmed"})
                }
                catalog::Request::Deliver(catalog::Deliver::Receipt { session_ref, request_key, .. }) => {
                    assert_eq!((session_ref.as_str(),request_key.as_str()),(ORDINARY_CHAT,"lost-ack"));
                    json!({"state":"unknown"})
                }
                _ => panic!("unexpected fixture request {request:?}"),
            };
            Some(rmcp::model::CallToolResult::structured(result))
        })
    }
}

#[tokio::test]
async fn a_chat_that_declares_its_attachments_is_believed_while_its_machine_is_slow() {
    let dir = tempfile::tempdir().unwrap();
    let owner = SilentDiscovery(SessionAttachmentOwner::default());
    let mut panel = two_host_panel(dir.path(), Arc::new(owner));
    panel.sources = fixed_sources(vec![Source::new("fixture-instance", "fixture-host", "chatgpt", panel.server.now())]);
    panel.harness = "chatgpt".into();
    panel.host = "fixture-host".into();
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, routes(panel, None, false, false)).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for (id, allowed) in [(ORDINARY_CHAT, true), (DOT_CHAT, false)] {
        let url = format!("{base}/api/sessions/chatgpt/{id}/details?hostId=fixture-host");
        let page = client.get(url).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
        assert_eq!(page["attachmentDelivery"]["available"], allowed, "{id}");
    }
    server.abort();
}

#[tokio::test]
async fn attachment_details_and_upload_use_exact_session_declarations_without_opening_more_chats() {
    let dir = tempfile::tempdir().unwrap();
    let fixture = Arc::new(SessionAttachmentOwner::default());
    let authority = Arc::new(ScopedAuthority::new(dir.path().join("db"), dir.path().join("gate"), "fixture".into()).unwrap());
    let owner = Arc::new(ScopedTaskServer::new(
        ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: PrincipalId("fixture-owner".into()) }), None),
        vec![], authority, fixture.clone(),
    ));
    let panel = Panel {
        sources: fixed_sources(vec![Source::new("fixture-instance","fixture-host","chatgpt",owner.clone())]),
        server: owner.into(), harness: "chatgpt".into(), host: "fixture-host".into(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let store = dir.path().join("attachments");
    let routes = routes_with_store(panel, None, false, false, attachments::Directory(Some(store.clone())));
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for (id, allowed) in [(ORDINARY_CHAT,true),(DOT_CHAT,false),(DOT_TASK,false),(MALFORMED_CHAT,false),(LEGACY_CHAT,false)] {
        let page = client.get(format!("{base}/api/sessions/chatgpt/{id}/details?hostId=fixture-host"))
            .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
        assert_eq!(page["messages"], json!([]), "{id} history must stay readable");
        assert_eq!(page["attachmentDelivery"]["available"], allowed, "{id}");
        assert_eq!(page["attachmentDelivery"]["imageInput"], allowed, "{id}");
        assert_eq!(page["attachmentDelivery"]["fileInput"], allowed, "{id}");
        if allowed {
            assert_eq!(page["attachmentDelivery"]["maxFiles"], 16);
            assert_eq!(page["attachmentDelivery"]["maxBytes"], 2*1024*1024);
        }
    }
    assert_eq!(fixture.contexts.load(Ordering::SeqCst), 0, "the ordinary existing session row is sufficient for opening a chat");
    let upload = |id: &str| client.post(format!("{base}/api/session-files")).json(&json!({
        "hostId":"fixture-host","instanceRef":"fixture-instance","sessionRef":id,
        "harness":"chatgpt","sessionId":id,"fileName":"fixture.txt","mimeType":"text/plain","dataBase64":"aGVsbG8="
    }));
    for mode in 1..=4 {
        fixture.context_mode.store(mode, Ordering::SeqCst);
        let refused = upload(ORDINARY_CHAT).send().await.unwrap();
        assert_eq!(refused.status(), reqwest::StatusCode::BAD_REQUEST, "mode {mode}");
        assert_eq!(refused.json::<Value>().await.unwrap()["code"], "attachment_unavailable");
        assert_eq!(fixture.contexts.load(Ordering::SeqCst), mode, "upload rechecks the selected current session");
        assert!(!store.exists(), "stale, malformed, failed or foreign declaration must not stage bytes");
    }
    fixture.context_mode.store(0, Ordering::SeqCst);
    for id in [DOT_CHAT, DOT_TASK, MALFORMED_CHAT] {
        assert_eq!(upload(id).send().await.unwrap().status(), reqwest::StatusCode::BAD_REQUEST, "{id}");
        assert!(!store.exists(), "unsupported session must not stage bytes");
    }
    let good = upload(ORDINARY_CHAT).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    assert_eq!(good["fileName"], "fixture.txt");
    assert_eq!(good["bytes"], 5);
    assert_eq!(fixture.contexts.load(Ordering::SeqCst), 8);
    let message = |key: &str, with_file: bool| {
        let mut body = json!({"hostId":"fixture-host","humanRequested":true,"inputId":key,"mode":"queue","message":if with_file {"fixture body and file"} else {"text only"}});
        if with_file { body["attachmentIds"] = json!([good["id"]]); }
        client.post(format!("{base}/api/sessions/chatgpt/{ORDINARY_CHAT}/message")).json(&body)
    };
    fixture.context_mode.store(3, Ordering::SeqCst);
    let refused = message("once", true).send().await.unwrap();
    assert_eq!(refused.status(), reqwest::StatusCode::BAD_REQUEST);
    assert_eq!(refused.json::<Value>().await.unwrap()["code"], "attachment_unavailable");
    assert_eq!(fixture.contexts.load(Ordering::SeqCst), 9);
    assert_eq!(fixture.deliveries.load(Ordering::SeqCst), 0);
    fixture.context_mode.store(0, Ordering::SeqCst);
    let confirmed = message("once", true).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    assert_eq!(confirmed["admitted"], true);
    assert_eq!(fixture.contexts.load(Ordering::SeqCst), 10);
    let text = message("text-only", false).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    assert_eq!(text["admitted"], true);
    assert_eq!(fixture.contexts.load(Ordering::SeqCst), 10, "text-only send must not read attachment capabilities");
    let unknown = message("lost-ack", true).send().await.unwrap();
    assert_eq!(unknown.status(), reqwest::StatusCode::CONFLICT);
    assert_eq!(unknown.json::<Value>().await.unwrap()["admissionUnknown"], true);
    let checked = client.get(format!("{base}/api/sessions/chatgpt/{ORDINARY_CHAT}/message-status?hostId=fixture-host&inputId=lost-ack"))
        .send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    assert_eq!(checked["admissionUnknown"], true);
    assert_eq!(fixture.contexts.load(Ordering::SeqCst), 11);
    assert_eq!(fixture.deliveries.load(Ordering::SeqCst), 3, "status read does not issue another delivery");
    server.abort();
}
