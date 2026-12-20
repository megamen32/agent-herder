use super::*;
use herder::{
    application::scoped_stop::ScopedAuthority,
    auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
    mcp::transport::{ApplicationFuture, ApplicationPort},
};
use rmcp::model::CallToolResult;
use tokio::sync::Semaphore;

struct Adapter(Option<Arc<Semaphore>>, std::sync::atomic::AtomicUsize);

impl ApplicationPort for Adapter {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, _: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if let Some(gate) = &self.0 {
                gate.acquire().await.ok()?.forget();
            }
            let revision = self.1.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(CallToolResult::structured(
                json!({"sessions":[{"id":"live","title":format!("revision {revision}")}],"complete":self.0.is_none(),"native_coverage_complete":self.0.is_none()}),
            ))
        })
    }
}

#[tokio::test]
async fn both_handlers_keep_the_healthy_owner_while_primary_is_held() {
    let dir = tempfile::tempdir().unwrap();
    let authority = Arc::new(
        ScopedAuthority::new(
            dir.path().join("db"),
            dir.path().join("gate"),
            "test".into(),
        )
        .unwrap(),
    );
    let server = |gate| {
        Arc::new(ScopedTaskServer::new(
            ConnectionIdentity::new(
                Caller::Principal(VerifiedPrincipal {
                    id: PrincipalId("test".into()),
                }),
                None,
            ),
            vec![],
            authority.clone(),
            Arc::new(Adapter(gate, Default::default())),
        ))
    };
    let gate = Arc::new(Semaphore::new(0));
    let primary = server(Some(gate.clone()));
    let panel = Panel {
        sources: Arc::new(vec![
            Source::new("slow", "node", "opencode", primary.clone()),
            Source::new("fast", "node", "codex", server(None)),
        ]),
        server: primary,
        harness: "opencode".into(),
        host: "node".into(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/fleet/chats", listener.local_addr().unwrap());
    let router = routes(panel.clone(), None, false, false);
    let http = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let page = || async {
        reqwest::get(&url)
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap()
    };
    gate.add_permits(1);
    let warm = page().await;
    assert_eq!(warm["sessions"].as_array().unwrap().len(), 2);
    let (a, b) = tokio::join!(
        page(),
        list(
            State(panel),
            Query(serde_json::from_value(json!({"harness":"codex"})).unwrap())
        )
    );
    gate.add_permits(1);
    let updated = page().await;
    gate.close();
    http.abort();
    assert_eq!(a["sessions"].as_array().unwrap().len(), 2, "{a}");
    assert_eq!(b.as_ref().unwrap().0["sessions"][0]["harness"], "codex");
    for page in [a, b.unwrap().0] {
        assert_eq!(page["partial"], true);
        assert_eq!(page["degraded"][0]["instance"], "slow");
        assert_eq!(page["degraded"][0]["error"], "timeout");
        assert_eq!(page["degraded"][0]["cached"], true);
        assert_eq!(page["degraded"][0]["stale"], true);
    }
    let slow = updated["sessions"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["harness"] == "opencode")
        .unwrap();
    assert_eq!(slow["title"], "revision 1");
}
