//! Actual panel GET, selected owner, and read-only permission projection.
#[cfg(test)]
const FIXTURE_HARNESS: &str = "zcode";

use super::*;
use herder::{
    application::scoped_stop::{ScopedAuthority, mcp_task_server::ScopedTaskServer},
    auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
    mcp::transport::{ApplicationFuture, ApplicationPort},
};
use rmcp::model::CallToolResult;
use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};

struct PermissionOwner { resolves: AtomicUsize, calls: AtomicUsize, reply: std::sync::Mutex<Value> }
impl ApplicationPort for PermissionOwner {
    fn call<'a>(&'a self, identity: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            assert!(matches!(identity.caller(), Caller::Principal(p) if p.id.0 == "fixture-owner"));
            if let catalog::Request::Session(catalog::Session::Resolve { harness, native_session_id, node_ref }) = request {
                self.resolves.fetch_add(1, Ordering::SeqCst);
                if harness != FIXTURE_HARNESS || native_session_id != "fixture-session" || node_ref.as_deref() != Some("fixture-host") {
                    return Some(CallToolResult::structured_error(json!({"code":"native_session_not_registered","effect":"none"})));
                }
                return Some(CallToolResult::structured(json!({"session_ref":"session:fixture","owner":{"instance_ref":"fixture-instance","node_ref":"fixture-host","harness":FIXTURE_HARNESS,"native_session_id":"fixture-session"}})));
            }
            let catalog::Request::Session(catalog::Session::PermissionStateForPanel {
                session_ref, instance_ref, host_id, harness, native_session_id,
            }) = request else { panic!("unexpected non-read operation {request:?}"); };
            assert_eq!((session_ref.as_str(),instance_ref.as_str(),host_id.as_str(),harness.as_str(),native_session_id.as_str()),
                ("session:fixture","fixture-instance","fixture-host",FIXTURE_HARNESS,"fixture-session"));
            self.calls.fetch_add(1, Ordering::SeqCst);
            Some(CallToolResult::structured(self.reply.lock().unwrap().clone()))
        })
    }
}

fn native() -> Value {
    json!({"target":{"hostId":"fixture-host","harness":FIXTURE_HARNESS,"sessionId":"fixture-session"},
        "scope":"session","currentMode":"yolo","canSetMode":true,"supportedModes":["yolo"],
        "pendingRequests":[{"id":"private-id","canRespond":true,"command":"private-command","reason":"private-reason"}],
        "observedAt":"2026-12-25T00:00:00Z"})
}

fn summary() -> Value {
    use herder::adapters::ahap_contract::{Target, readonly_permission::project_native};
    let target=Target {host_id:"fixture-host".into(),harness:FIXTURE_HARNESS.into(),session_id:"fixture-session".into()};
    serde_json::to_value(project_native(native(),&target).unwrap()).unwrap()
}

#[tokio::test]
async fn exact_permission_state_get_is_read_only_and_never_exposes_pending_details() {
    let dir = tempfile::tempdir().unwrap();
    let authority = Arc::new(ScopedAuthority::new(dir.path().join("db"),dir.path().join("gate"),"fixture".into()).unwrap());
    let fixture = Arc::new(PermissionOwner { resolves: AtomicUsize::new(0), calls: AtomicUsize::new(0), reply: std::sync::Mutex::new(summary()) });
    let owner = Arc::new(ScopedTaskServer::new(ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: PrincipalId("fixture-owner".into()) }),None),vec![],authority,fixture.clone()));
    let panel = Panel { sources: crate::panel::fixed_sources(vec![crate::panel::Source::new("fixture-instance","fixture-host","zcode",owner.clone())]),server:owner.into(),harness:"zcode".into(),host:"fixture-host".into() };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}",listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener,crate::panel::routes(panel,None,false,false)).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("{base}/api/sessions/zcode/fixture-session/permissions?hostId=fixture-host");
    let read = || { let client=client.clone(); let url=url.clone(); async move {
        client.get(url).send().await.unwrap().error_for_status().unwrap().json::<Value>().await.unwrap()
    }};
    let state = read().await;
    assert_eq!(state["available"],true,"owner state must no longer be a stub: {state}");
    assert_eq!(fixture.calls.load(Ordering::SeqCst),1);
    let display=&state["permissionState"];
    assert_eq!(display["currentMode"],"yolo");
    assert_eq!(display["canSetMode"],false);
    assert_eq!(display["pendingCount"],1);
    assert!(!state.to_string().contains("private-"));
    assert!(display.get("pendingRequests").is_none());
    for bad in [json!(null), {
        let mut x=summary();x["target"]["sessionId"]=json!("foreign");x
    }, {
        let mut x=summary();x["pendingCount"]=json!("malformed");x
    }] {
        *fixture.reply.lock().unwrap()=bad;
        assert_eq!(read().await["available"],false);
    }
    assert_eq!(fixture.calls.load(Ordering::SeqCst),4);
    for (h,id,host) in [("zcode","foreign","fixture-host"),("zcode","fixture-session","wrong-host"),("opencode","fixture-session","fixture-host")] {
        let response=client.get(format!("{base}/api/sessions/{h}/{id}/permissions?hostId={host}")).send().await.unwrap();
        assert!(!response.status().is_success());
    }
    let reads_before_post=fixture.calls.load(Ordering::SeqCst);
    let resolves_before_post=fixture.resolves.load(Ordering::SeqCst);
    let mode=client.post(&url).json(&json!({"hostId":"fixture-host","inputId":"never","expectedCurrentMode":"yolo","mode":"yolo"})).send().await.unwrap();
    assert_eq!(mode.status(),reqwest::StatusCode::METHOD_NOT_ALLOWED);
    assert_eq!(fixture.resolves.load(Ordering::SeqCst),resolves_before_post);
    assert_eq!(fixture.calls.load(Ordering::SeqCst),reads_before_post);
    server.abort();
}

#[tokio::test]
async fn retired_minimax_exec_policy_methods_do_not_call_owner() {
    let dir = tempfile::tempdir().unwrap();
    let authority = Arc::new(ScopedAuthority::new(dir.path().join("db"),dir.path().join("gate"),"fixture".into()).unwrap());
    let fixture = Arc::new(PermissionOwner { resolves: AtomicUsize::new(0), calls: AtomicUsize::new(0), reply: std::sync::Mutex::new(summary()) });
    let owner = Arc::new(ScopedTaskServer::new(ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal { id: PrincipalId("fixture-owner".into()) }),None),vec![],authority,fixture.clone()));
    let panel = Panel { sources: crate::panel::fixed_sources(vec![crate::panel::Source::new("fixture-instance","fixture-host","minimax-code",owner.clone())]),server:owner.into(),harness:"minimax-code".into(),host:"fixture-host".into() };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}",listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener,crate::panel::routes(panel,None,false,false)).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!("{base}/api/sessions/minimax-code/fixture-session/herder-exec-policy");
    assert_eq!(client.get(&url).send().await.unwrap().status(),reqwest::StatusCode::NOT_FOUND);
    assert_eq!(client.put(&url).json(&json!({"hostId":"fixture-host","expectedRevision":0,"mode":"smart"})).send().await.unwrap().status(),reqwest::StatusCode::NOT_FOUND);
    assert_eq!(fixture.resolves.load(Ordering::SeqCst),0);
    assert_eq!(fixture.calls.load(Ordering::SeqCst),0);
    server.abort();
}
