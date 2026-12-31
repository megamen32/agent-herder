//! Exact production owner receipt shape at the real, scoped Rust panel route.
use super::*;
use herder::{
    application::scoped_stop::{ScopedAuthority, mcp_task_server::ScopedTaskServer},
    auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
    mcp::transport::{ApplicationFuture, ApplicationPort},
};
use rmcp::model::CallToolResult;
use std::sync::{Arc, atomic::{AtomicBool, AtomicUsize, Ordering}};

fn target() -> Value { json!({"hostId":"fixture-host","harness":"fixture-queue","sessionId":"fixture-session"}) }
fn native(revision: u64, auto: bool) -> Value {
    json!({"autoDrain":auto,"baseRevision":revision,"pendingCount":2,"oldestQueueItemId":"oldest","nativeState":"completedSuccess","loaded":true,"capability":"setAutoDrain"})
}

#[derive(Default)]
struct QueueOwner { writes: AtomicUsize, queue_declared: AtomicBool }
impl ApplicationPort for QueueOwner {
    fn call<'a>(&'a self, identity: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            assert!(matches!(identity.caller(), Caller::Principal(p) if p.id.0 == "fixture-owner"));
            let result = match request {
                catalog::Request::Session(catalog::Session::Resolve { harness, native_session_id, node_ref }) => {
                    if harness != "fixture-queue" || native_session_id != "fixture-session" || node_ref.as_deref() != Some("fixture-host") {
                        return Some(CallToolResult::structured_error(json!({"code":"native_session_not_registered","effect":"none"})));
                    }
                    json!({"session_ref":"session:fixture","owner":{"instance_ref":"fixture-instance","node_ref":"fixture-host","harness":"fixture-queue","native_session_id":"fixture-session"}})
                }
                catalog::Request::Discover(catalog::Discover::Instances { node_ref }) => {
                    assert_eq!(node_ref.as_deref(), Some("fixture-host"));
                    json!({"instances":[{"instance_ref":"fixture-instance","node_ref":"fixture-host",
                        "harness":"fixture-queue","capabilities":{"controlCapabilities":{"queueProcessing":self.queue_declared.load(Ordering::SeqCst)}}}]})
                }
                catalog::Request::Session(catalog::Session::QueueGet { host_id, harness, session_id }) => {
                    assert_eq!(json!({"hostId":host_id,"harness":harness,"sessionId":session_id}), target());
                    json!({"target":target(),"state":native(7,false),"canResume":true,"humanStopHeld":false})
                }
                catalog::Request::Session(catalog::Session::QueueResume { host_id, harness, session_id, input_id, expected_revision }) => {
                    assert_eq!(json!({"hostId":host_id,"harness":harness,"sessionId":session_id}), target());
                    assert_eq!(expected_revision, 7);
                    self.writes.fetch_add(1, Ordering::SeqCst);
                    // This matches owner_zcode.rs's actual final result (outcome + nativeState, not status).
                    let mut receipt = json!({"target":target(),"inputId":input_id,"state":"queued","nonRetryable":false,"outcome":"accepted","nativeState":native(8,true)});
                    match input_id.as_str() {
                        "accepted" => (),
                        "stale" => { receipt["state"] = json!("not_attempted"); receipt["outcome"] = json!("stale-no-write"); receipt["nativeState"] = native(8,false); }
                        "refused" => receipt = json!({"target":target(),"inputId":input_id,"state":"not_attempted","nonRetryable":false,"error":"native queue unavailable"}),
                        "unknown" => receipt = json!({"target":target(),"inputId":input_id,"state":"unknown","nonRetryable":true}),
                        "wrong-target" => receipt["target"]["sessionId"] = json!("foreign"),
                        "wrong-input" => receipt["inputId"] = json!("other-command"),
                        "regressed" => receipt["nativeState"] = native(6,true),
                        "unconfirmed" => receipt["nativeState"] = native(8,false),
                        "bad-nonretryable" => receipt = json!({"target":target(),"inputId":input_id,"state":"not_attempted","outcome":"not-submitted","nonRetryable":"true"}),
                        "bad-outcome" => receipt = json!({"target":target(),"inputId":input_id,"status":"not-submitted","outcome":{},"state":native(7,false),"ok":false,"nonRetryable":false}),
                        "contradictory" => receipt = json!({"target":target(),"inputId":input_id,"status":"not-submitted","state":native(7,false),"ok":true,"nonRetryable":false}),
                        _ => panic!("unexpected input"),
                    }
                    receipt
                }
                _ => panic!("unexpected operation {request:?}"),
            };
            Some(CallToolResult::structured(result))
        })
    }
}

#[tokio::test]
async fn synchronous_owner_receipt_is_shaped_truthfully_on_the_actual_http_route() {
    let dir = tempfile::tempdir().unwrap();
    let authority = Arc::new(ScopedAuthority::new(dir.path().join("db"),dir.path().join("gate"),"fixture".into()).unwrap());
    let fixture = Arc::new(QueueOwner::default());
    fixture.queue_declared.store(true, Ordering::SeqCst);
    let owner = Arc::new(ScopedTaskServer::new(ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: PrincipalId("fixture-owner".into()) }),None),vec![],authority,fixture.clone()));
    let panel = Panel { sources: crate::panel::fixed_sources(vec![crate::panel::Source::new("fixture-instance","fixture-host","fixture-queue",owner.clone())]),server:owner.into(),harness:"fixture-queue".into(),host:"fixture-host".into() };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}",listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener,crate::panel::routes(panel,None,false,false,false)).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("{base}/api/sessions/fixture-queue/fixture-session/queue-processing?hostId=fixture-host");
    let before = client.get(&url).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap();
    assert_eq!(before["state"],native(7,false));
    let post = |input_id: &str| {
        let client = client.clone(); let url = url.clone(); let body = json!({"hostId":"fixture-host","inputId":input_id,"expectedRevision":7});
        async move { client.post(url).json(&body).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap() }
    };
    let accepted = post("accepted").await;
    assert_eq!(accepted["state"], "accepted", "the actual owner outcome must not become unknown: {accepted}");
    assert_eq!(accepted["target"],target());
    assert_eq!(accepted["inputId"],"accepted");
    assert_eq!(accepted["nativeState"],native(8,true));
    assert!(accepted.get("job").is_none(), "synchronous receipt is not a fake job");
    let stale = post("stale").await;
    assert_eq!(stale["state"],"not_attempted");
    assert_eq!(stale["outcome"],"stale-no-write");
    assert_eq!(post("refused").await["state"],"not_attempted");
    for id in ["unknown","wrong-target","wrong-input","regressed","unconfirmed","bad-nonretryable","bad-outcome","contradictory"] {
        let receipt = post(id).await;
        assert_eq!(receipt["state"],"unknown","{id}: {receipt}");
        assert_eq!(receipt["inputId"],id);
        assert_eq!(receipt["target"],target());
        assert!(receipt.get("nativeState").is_none(),"unverified readback must not be exposed: {id}");
    }
    fixture.queue_declared.store(false, Ordering::SeqCst);
    assert_eq!(client.get(&url).send().await.unwrap().status(), StatusCode::CONFLICT);
    assert_eq!(client.post(&url).json(&json!({"hostId":"fixture-host","inputId":"never","expectedRevision":7}))
        .send().await.unwrap().status(), StatusCode::CONFLICT);
    assert_eq!(fixture.writes.load(Ordering::SeqCst),11);
    // A mismatched route owner is refused before any extra native command.
    let wrong = client.post(format!("{base}/api/sessions/fixture-queue/foreign/queue-processing")).json(&json!({"hostId":"fixture-host","inputId":"never","expectedRevision":7})).send().await.unwrap();
    assert!(!wrong.status().is_success());
    fixture.queue_declared.store(false, Ordering::SeqCst);
    assert_eq!(client.get(&url).send().await.unwrap().status(), StatusCode::CONFLICT);
    assert_eq!(client.post(&url).json(&json!({"hostId":"fixture-host","inputId":"never","expectedRevision":7}))
        .send().await.unwrap().status(), StatusCode::CONFLICT);
    assert_eq!(fixture.writes.load(Ordering::SeqCst),11);
    server.abort();
}
