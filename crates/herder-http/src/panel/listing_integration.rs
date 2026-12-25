use super::*;
use herder::application::scoped_stop::mcp_task_server::ScopedTaskServer;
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

/// The page production owners return: only registered sessions, so native coverage is incomplete.
struct RegisteredOnly(Arc<Semaphore>);

impl ApplicationPort for RegisteredOnly {
    fn call<'a>(&'a self, _: &'a ConnectionIdentity, _: catalog::Request) -> ApplicationFuture<'a> {
        Box::pin(async move {
            self.0.acquire().await.ok()?.forget();
            Some(CallToolResult::structured(json!({
                "sessions":[{"id":"live"}],"complete":true,"native_coverage_complete":false
            })))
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
        sources: crate::panel::fixed_sources(vec![
            Source::new("slow", "node", "codex", primary.clone()),
            Source::new("fast", "node", "opencode", server(None)),
        ]),
        server: primary.into(),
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
    let Json(page) = a.unwrap();
    assert_eq!(page["partial"], true);
    assert_eq!(page["degraded"][0]["instance"], "slow");
    assert_eq!(page["degraded"][0]["error"], "timeout");
    assert_eq!(page["degraded"][0]["cached"], true);
    assert_eq!(page["sessions"].as_array().unwrap().len(), 2);
    let Json(page) = b.unwrap();
    assert_eq!(page["partial"], true);
    assert_eq!(page["degraded"][0]["instance"], "slow");
    assert_eq!(page["degraded"][0]["cached"], true);
    assert_eq!(page["sessions"][0]["harness"], "opencode");
}

fn server_with(
    authority: &Arc<ScopedAuthority>,
    gate: Option<Arc<Semaphore>>,
) -> Arc<ScopedTaskServer> {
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
}

#[tokio::test]
async fn a_source_that_stalls_after_a_good_read_keeps_its_rows_for_every_harness() {
    let dir = tempfile::tempdir().unwrap();
    let authority = Arc::new(
        ScopedAuthority::new(
            dir.path().join("db"),
            dir.path().join("gate"),
            "test".into(),
        )
        .unwrap(),
    );
    // One permit: the first read answers, every later read stalls past the 2 s deadline.
    let codex_gate = Arc::new(Semaphore::new(1));
    let opencode_gate = Arc::new(Semaphore::new(1));
    let strict_gate = Arc::new(Semaphore::new(1));
    let codex = server_with(&authority, Some(codex_gate.clone()));
    let panel = Panel {
        sources: crate::panel::fixed_sources(vec![
            Source::new("codex-1", "node", "codex", codex.clone()),
            Source::new(
                "opencode-1",
                "node",
                "opencode",
                server_with(&authority, Some(opencode_gate.clone())),
            ),
            // A source that opted out of the stale fallback disappears instead.
            Source::new(
                "strict-1",
                "node",
                "zcode",
                server_with(&authority, Some(strict_gate.clone())),
            )
            .with_cache_on_failure(false),
        ]),
        server: codex.into(),
        harness: "codex".into(),
        host: "node".into(),
    };
    let Json(warm) = chats::list(State(panel.clone()), Query(vec![]))
        .await
        .unwrap();
    assert_eq!(warm["sessions"].as_array().unwrap().len(), 3, "{warm}");
    let Json(page) = chats::list(State(panel), Query(vec![])).await.unwrap();
    codex_gate.close();
    opencode_gate.close();
    strict_gate.close();
    assert_eq!(page["sessions"].as_array().unwrap().len(), 2, "{page}");
    for instance in ["codex-1", "opencode-1"] {
        let entry = page["degraded"]
            .as_array()
            .unwrap()
            .iter()
            .find(|d| d["instance"] == instance)
            .unwrap_or_else(|| panic!("no degraded entry for {instance}: {page}"));
        assert_eq!(entry["error"], "timeout");
        assert_eq!(entry["cached"], true);
        assert!(entry["stale_ms"].as_u64().is_some(), "{entry}");
    }
    let strict = page["degraded"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["instance"] == "strict-1")
        .unwrap_or_else(|| panic!("no degraded entry for strict-1: {page}"));
    assert_eq!(strict["cached"], false, "{strict}");
}

#[tokio::test]
async fn a_partial_page_is_kept_when_the_next_read_stalls() {
    let dir = tempfile::tempdir().unwrap();
    let authority = Arc::new(
        ScopedAuthority::new(
            dir.path().join("db"),
            dir.path().join("gate"),
            "test".into(),
        )
        .unwrap(),
    );
    let gate = Arc::new(Semaphore::new(1));
    let server = Arc::new(ScopedTaskServer::new(
        ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal {
                id: PrincipalId("test".into()),
            }),
            None,
        ),
        vec![],
        authority.clone(),
        Arc::new(RegisteredOnly(gate.clone())),
    ));
    let panel = Panel {
        sources: crate::panel::fixed_sources(vec![Source::new("opencode-1", "node", "opencode", server.clone())]),
        server: server.into(),
        harness: "opencode".into(),
        host: "node".into(),
    };
    let Json(warm) = chats::list(State(panel.clone()), Query(vec![]))
        .await
        .unwrap();
    assert_eq!(warm["sessions"].as_array().unwrap().len(), 1, "{warm}");
    let Json(page) = chats::list(State(panel), Query(vec![])).await.unwrap();
    gate.close();
    assert_eq!(page["sessions"].as_array().unwrap().len(), 1, "{page}");
    let entry = &page["degraded"][0];
    assert_eq!(entry["error"], "timeout", "{page}");
    assert_eq!(entry["cached"], true, "{page}");
}
