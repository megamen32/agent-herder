#[cfg(test)]
const FIXTURE_HARNESS: &str = "codex";

use super::*;
use herder::application::scoped_stop::mcp_task_server::ScopedTaskServer;
use herder::{
    application::scoped_stop::ScopedAuthority,
    auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
    mcp::transport::{ApplicationFuture, ApplicationPort},
};
use rmcp::model::CallToolResult;
use std::time::{Duration, Instant};
use tokio::sync::Semaphore;

struct Workload {
    started: Arc<Semaphore>,
    release: Arc<Semaphore>,
}
impl ApplicationPort for Workload {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if matches!(
                request,
                catalog::Request::Sessions(catalog::Sessions::List { .. })
            ) {
                self.started.add_permits(1);
                self.release.acquire().await.ok()?.forget();
                return Some(CallToolResult::structured(
                    json!({"sessions":[],"complete":true}),
                ));
            }
            Some(CallToolResult::structured(json!({"projects":[]})))
        })
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn panel_list_does_not_exhaust_node_for_unrelated_reads() {
    let dir = tempfile::tempdir().unwrap();
    let authority = Arc::new(
        ScopedAuthority::new(
            dir.path().join("db"),
            dir.path().join("gate"),
            "test".into(),
        )
        .unwrap(),
    );
    let node = Arc::new(Semaphore::new(8));
    let list_slots = Arc::new(Semaphore::new(4));
    let started = Arc::new(Semaphore::new(0));
    let release = Arc::new(Semaphore::new(0));
    let mut sources = Vec::new();
    let make_server = || {
        let mut server = ScopedTaskServer::new(
            ConnectionIdentity::new(
                Caller::Principal(VerifiedPrincipal {
                    id: PrincipalId("test".into()),
                }),
                None,
            ),
            vec![],
            authority.clone(),
            Arc::new(Workload {
                started: started.clone(),
                release: release.clone(),
            }),
        );
        server.set_node_slots(node.clone());
        server.set_node_list_slots(list_slots.clone());
        Arc::new(server)
    };
    for i in 0..8 {
        sources.push(Source::new(
            &format!("owner{i}"),
            "node",
            FIXTURE_HARNESS,
            make_server(),
        ));
    }
    let ordinary = make_server();
    let panel = Panel {
        sources: crate::panel::fixed_sources(sources),
        server: ordinary.into(),
        harness: FIXTURE_HARNESS.into(),
        host: "node".into(),
    };
    let router = Router::new()
        .route("/api/fleet/chats", get(chats::list))
        .route(
            "/ordinary",
            get(|State(panel): State<Panel>| async move {
                match panel.call("discover_instances", json!({"kind":"projects"})).await {
                    Ok(v) => (StatusCode::OK, Json(v)),
                    Err(e) => e,
                }
            }),
        )
        .with_state(panel);
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::new();
    let measure = |client: reqwest::Client, url: String| async move {
        let start = Instant::now();
        let mut errors = 0;
        let mut max = Duration::ZERO;
        let mut code = String::new();
        for _ in 0..10 {
            let at = Instant::now();
            let response = client.get(&url).send().await.unwrap();
            max = max.max(at.elapsed());
            if !response.status().is_success() {
                errors += 1;
                code = response.json::<Value>().await.unwrap()["error"]
                    .as_str()
                    .unwrap_or("unknown")
                    .to_owned();
            }
        }
        (errors, start.elapsed(), max, code)
    };
    let baseline = measure(client.clone(), format!("{base}/ordinary")).await;
    let list_client = client.clone();
    let list_url = format!("{base}/api/fleet/chats");
    let list = tokio::spawn(async move { list_client.get(list_url).send().await.unwrap() });
    started.acquire_many(4).await.unwrap().forget();
    for _ in 0..100 {
        tokio::task::yield_now().await;
    }
    let load = measure(client, format!("{base}/ordinary")).await;
    herder::qlog!(
        "ordinary 10 reads: baseline errors={} total={:?} max={:?}; concurrent errors={} total={:?} max={:?} code={}",
        baseline.0, baseline.1, baseline.2, load.0, load.1, load.2, load.3
    );
    release.add_permits(8);
    assert!(list.await.unwrap().status().is_success());
    server.abort();
    assert_eq!(baseline.0, 0);
    assert_eq!(
        load.0, 0,
        "ordinary reads failed while list occupied node capacity"
    );
}
