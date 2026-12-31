//! Real HTTP route, synthetic owner registry and context only.
#[cfg(test)]
const FIXTURE_HARNESS: &str = "codex";

use super::*;
use crate::panel::{Panel, SessionStopRead, Source, fixed_sources};
use herder::{
    application::scoped_stop::{ScopedAuthority, mcp_task_server::ScopedTaskServer},
    auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
    mcp::{
        catalog,
        transport::{ApplicationFuture, ApplicationPort},
    },
};
use rmcp::model::CallToolResult;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Default)]
struct Counts {
    resolves: AtomicUsize,
    contexts: AtomicUsize,
}
struct Owner {
    host: &'static str,
    counts: Arc<Counts>,
}
impl ApplicationPort for Owner {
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
                    self.counts.resolves.fetch_add(1, Ordering::SeqCst);
                    let Some(host @ ("a" | "b")) = node_ref.as_deref() else {
                        return Some(CallToolResult::structured_error(
                            json!({"code":"unverified_owner"}),
                        ));
                    };
                    let id = native_session_id;
                    if harness != FIXTURE_HARNESS || id == "denied" {
                        return Some(CallToolResult::structured_error(
                            json!({"code":"unauthorized"}),
                        ));
                    }
                    if id == "ambiguous" {
                        return Some(CallToolResult::structured_error(
                            json!({"code":"ambiguous_native_session"}),
                        ));
                    }
                    json!({"complete":id!="incomplete","session_ref":format!("ref-{host}-{id}"),"owner":{
                        "node_ref":host,"instance_ref":format!("instance-{host}"),"harness":harness,"native_session_id":id}})
                }
                catalog::Request::Session(catalog::Session::Context {
                    session_ref: Some(reference),
                }) => {
                    self.counts.contexts.fetch_add(1, Ordering::SeqCst);
                    let (host, id) = reference
                        .strip_prefix("ref-")
                        .unwrap()
                        .split_once('-')
                        .unwrap();
                    assert_eq!(
                        self.host, host,
                        "context must go to selected owner, not primary"
                    );
                    if id == "failed" {
                        return Some(CallToolResult::structured_error(
                            json!({"code":"scope_unavailable","human_stop":{"held":false}}),
                        ));
                    }
                    let held = if id == "malformed" {
                        json!("false")
                    } else {
                        json!(host == "a")
                    };
                    json!({"session_ref":reference,"node_ref":if id=="mismatch" {"other"} else {host},
                        "instance_ref":format!("instance-{host}"),
                        "address":{"instance":{"node":host,"instance_id":format!("instance-{host}")},"native_session_id":id},
                        "human_stop":{"held":held},"principal_ref":"NEVER_EXPOSE_PRINCIPAL","workspace":"NEVER_EXPOSE_WORKSPACE"})
                }
                _ => panic!("unexpected operation {request:?}"),
            };
            Some(CallToolResult::structured(result))
        })
    }
}
#[tokio::test]
async fn named_stop_reads_exact_host_and_rejects_unknown_or_foreign_context() {
    let temp = tempfile::tempdir().unwrap();
    let authority = Arc::new(
        ScopedAuthority::new(
            temp.path().join("db"),
            temp.path().join("gate"),
            "fixture".into(),
        )
        .unwrap(),
    );
    let fake = Arc::new(Counts::default());
    let make_owner = |host| {
        Arc::new(ScopedTaskServer::new(
            ConnectionIdentity::new(
                Caller::Principal(VerifiedPrincipal {
                    id: PrincipalId("synthetic".into()),
                }),
                None,
            ),
            vec![],
            authority.clone(),
            Arc::new(Owner {
                host,
                counts: fake.clone(),
            }),
        ))
    };
    let server = make_owner("a");
    let peer = make_owner("b");
    let panel = Panel {
        sources: fixed_sources(vec![
            Source::new("instance-a", "a", "codex", server.clone()),
            Source::new("instance-b", "b", "codex", peer),
        ]),
        server: server.clone().into(),
        host: "a".into(),
        harness: "codex".into(),
    };
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!(
        "http://{}/api/state-separation",
        listener.local_addr().unwrap()
    );
    let router =
        super::super::routes(temp.path().to_owned(), "a".into(), server.clone().into()).layer(
            axum::Extension(SessionStopRead::new(panel.clone(), false, None)),
        );
    let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for (suffix, expected, resolves, contexts) in [
        ("", "unknown", 0, 0),
        ("?harness=codex&sessionId=same", "unknown", 0, 0),
        ("?hostId=a&harness=codex&sessionId=same", "active", 1, 1),
        ("?hostId=b&harness=codex&sessionId=same", "inactive", 2, 2),
        (
            "?hostId=b&harness=codex&sessionId=mismatch",
            "unknown",
            3,
            3,
        ),
        (
            "?hostId=b&harness=codex&sessionId=malformed",
            "unknown",
            4,
            4,
        ),
        ("?hostId=b&harness=codex&sessionId=failed", "unknown", 5, 5),
        ("?hostId=b&harness=codex&sessionId=denied", "unknown", 6, 5),
        (
            "?hostId=foreign&harness=codex&sessionId=same",
            "unknown",
            7,
            5,
        ),
        (
            "?hostId=b&harness=codex&sessionId=ambiguous",
            "unknown",
            8,
            5,
        ),
        (
            "?hostId=b&harness=codex&sessionId=incomplete",
            "unknown",
            9,
            5,
        ),
        ("?hostId=%20b&harness=codex&sessionId=same", "unknown", 9, 5),
    ] {
        let body: Value = client
            .get(format!("{url}{suffix}"))
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(body["dimensions"].as_array().unwrap().len(), 5);
        let row = &body["dimensions"][0];
        assert_eq!(row["state"], expected, "{suffix}");
        assert_eq!(row["known"], expected != "unknown");
        assert_eq!(row["active"], expected == "active");
        assert_eq!(fake.resolves.load(Ordering::SeqCst), resolves);
        assert_eq!(fake.contexts.load(Ordering::SeqCst), contexts);
        assert!(!body.to_string().contains("NEVER_EXPOSE"));
    }
    task.abort();
    // The ordinary operator cabinet has no session guard of its own; a
    // named read must not bypass the owner-cookie gate used by session pages.
    let auth = Arc::new(crate::oauth::OAuthService::new(
        temp.path().join("oauth.json"),
        "https://agent.example".into(),
        "https://agent.example/mcp".into(),
    ));
    for service in [Some(auth), None] {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!(
            "http://{}/api/state-separation",
            listener.local_addr().unwrap()
        );
        let router =
            super::super::routes(temp.path().to_owned(), "a".into(), server.clone().into()).layer(
                axum::Extension(SessionStopRead::new(panel.clone(), true, service)),
            );
        let task = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        for suffix in ["", "?hostId=a&harness=codex&sessionId=same"] {
            let body: Value = client
                .get(format!("{url}{suffix}"))
                .send()
                .await
                .unwrap()
                .error_for_status()
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(
                body["dimensions"][0]["state"], "unknown",
                "anonymous named read"
            );
            assert_eq!(fake.resolves.load(Ordering::SeqCst), 9);
            assert_eq!(fake.contexts.load(Ordering::SeqCst), 5);
        }
        task.abort();
    }
}
