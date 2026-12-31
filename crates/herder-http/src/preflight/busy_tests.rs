//! More local instances than shared node slots: the page still gets every one of them.

#[cfg(test)]
const FIXTURE_HARNESS: &str = "codex";

use super::*;
use herder::{
    application::scoped_stop::{ScopedAuthority, mcp_task_server::ScopedTaskServer},
    auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
    mcp::{catalog, transport::{ApplicationFuture, ApplicationPort}},
};
use rmcp::model::CallToolResult;
use tokio::sync::Semaphore;

struct Instance(String);
impl ApplicationPort for Instance {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, request: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            Some(CallToolResult::structured(if matches!(request, catalog::Request::Sessions(_)) {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                json!({"sessions":[],"complete":true,"next_cursor":null})
            } else {
                json!({"instances":[{"node_ref":"node","instance_ref":self.0,"harness":FIXTURE_HARNESS}]})
            }))
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_full_node_queues_the_listing_instead_of_dropping_instances() {
    let dir = tempfile::tempdir().unwrap();
    let authority = Arc::new(
        ScopedAuthority::new(dir.path().join("db"), dir.path().join("gate"), "test".into()).unwrap(),
    );
    let (node, lists) = (Arc::new(Semaphore::new(2)), Arc::new(Semaphore::new(1)));
    let readers: Vec<Reader> = (0..5)
        .map(|index| {
            let id = format!("i{index}");
            let caller = Caller::Principal(VerifiedPrincipal { id: PrincipalId("test".into()) });
            let mut server = ScopedTaskServer::new(
                ConnectionIdentity::new(caller, None),
                vec![],
                authority.clone(),
                Arc::new(Instance(id.clone())),
            );
            server.set_node_slots(node.clone());
            server.set_node_list_slots(lists.clone());
            ("node".into(), id, FIXTURE_HARNESS.into(), server)
        })
        .collect();
    let (host, id, harness, main) = readers[0].clone();
    let fleet = Arc::new(Fleet {
        local_host: "node".into(),
        profile: "p".into(),
        principal: "o".into(),
        sender: None,
        // The main owner has an entry of its own, which wins over the same one below.
        peers: vec![Arc::new(cabinet_peer((host, id, harness), Arc::new(main).into()))],
        local_peers: Some(Arc::new(move || cabinet_peers(readers.clone()))),
    });
    // Other readers hold both places for a moment.
    let held = node.clone().acquire_many_owned(2).await.unwrap();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(150)).await;
        drop(held);
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/fleet/sessions", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, crate::fleet_api::cabinet(fleet)).await.unwrap() });
    let page: Value = reqwest::get(url).await.unwrap().json().await.unwrap();
    server.abort();
    assert_eq!(page["hosts"][0]["unavailableInstances"], Value::Null, "{page}");
    assert_eq!(page["complete"], true, "{page}");
}
