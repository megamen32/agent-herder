use super::*;
use herder::{
    application::scoped_stop::ScopedAuthority,
    auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
    mcp::transport::{ApplicationFuture, ApplicationPort},
};
use rmcp::model::CallToolResult;
use tokio::sync::Semaphore;

struct Adapter(Option<Arc<Semaphore>>);

impl ApplicationPort for Adapter {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, _: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            if let Some(gate) = &self.0 {
                gate.acquire().await.ok()?.forget();
            }
            Some(CallToolResult::structured(
                json!({"sessions":[{"id":"live"}],"complete":true}),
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
            Arc::new(Adapter(gate)),
        ))
    };
    let gate = Arc::new(Semaphore::new(0));
    let primary = server(Some(gate.clone()));
    let panel = Panel {
        sources: Arc::new(vec![
            Source::new("slow", "node", "codex", primary.clone()),
            Source::new("fast", "node", "opencode", server(None)),
        ]),
        server: primary,
        harness: "codex".into(),
        host: "node".into(),
    };
    gate.add_permits(1);
    let Json(warm) = chats::list(State(panel.clone()), Query(vec![]))
        .await
        .unwrap();
    assert_eq!(warm["sessions"].as_array().unwrap().len(), 2);
    let (a, b) = tokio::join!(
        chats::list(State(panel.clone()), Query(vec![])),
        list(
            State(panel),
            Query(serde_json::from_value(json!({"harness":"opencode"})).unwrap())
        )
    );
    gate.close();
    for Json(page) in [a.unwrap(), b.unwrap()] {
        assert_eq!(page["partial"], true);
        assert_eq!(page["degraded"][0]["instance"], "slow");
        assert_eq!(page["degraded"][0]["error"], "timeout");
        assert_eq!(page["degraded"][0]["cached"], false);
        assert_eq!(page["sessions"][0]["harness"], "opencode");
    }
}
