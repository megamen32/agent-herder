//! Actual panel route over a synthetic owner; no legacy files or real resume.
#[cfg(test)]
const FIXTURE_HARNESS: &str = "codex";

use super::*;
use herder::{
    application::scoped_stop::{ScopedAuthority, mcp_task_server::ScopedTaskServer},
    auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
    mcp::transport::{ApplicationFuture, ApplicationPort},
};
use rmcp::model::CallToolResult;
use std::sync::{
    Arc,
    atomic::{AtomicUsize, Ordering},
};

#[derive(Default)]
struct ChoiceOwner {
    reads: AtomicUsize,
    contexts: AtomicUsize,
    variant: AtomicUsize,
}
impl ApplicationPort for ChoiceOwner {
    fn call<'a>(
        &'a self,
        identity: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            assert!(matches!(identity.caller(), Caller::Principal(p) if p.id.0 == "fixture-owner"));
            let result = match request {
                catalog::Request::Session(catalog::Session::Resolve {
                    harness,
                    native_session_id,
                    node_ref,
                }) => {
                    if harness != FIXTURE_HARNESS
                        || native_session_id != "fixture-session"
                        || node_ref.as_deref() != Some("fixture-host")
                    {
                        return Some(CallToolResult::structured_error(
                            json!({"code":"native_session_not_registered","effect":"none"}),
                        ));
                    }
                    json!({"complete":self.variant.load(Ordering::SeqCst)!=13,"session_ref":"session:fixture","owner":{"instance_ref":"fixture-instance","node_ref":"fixture-host","harness":FIXTURE_HARNESS,"native_session_id":"fixture-session"}})
                }
                catalog::Request::Automation(catalog::Automation::List {
                    session_ref,
                    cursor,
                }) => {
                    assert_eq!(session_ref.as_deref(), Some("session:fixture"));
                    assert!(cursor.is_none());
                    self.reads.fetch_add(1, Ordering::SeqCst);
                    let mut rule = json!({"rule_ref":format!("autopilot-rule:{}","a".repeat(64)),"kind":"autopilot","session_ref":"session:fixture",
                        "rule":{"kind":"autopilot","instructions":"not projected"},"phase":"choice","status":"choice","enabled":true});
                    match self.variant.load(Ordering::SeqCst) {
                        0 => json!({"complete":true,"rules":[rule]}),
                        1 => {
                            rule["session_ref"] = json!("session:foreign");
                            json!({"complete":true,"rules":[rule]})
                        }
                        2 => json!({"complete":true,"rules":[rule.clone(),rule]}),
                        3 => {
                            rule["phase"] = json!("human");
                            rule["status"] = json!("human");
                            json!({"complete":true,"rules":[rule]})
                        }
                        4 => {
                            rule["enabled"] = json!(false);
                            json!({"complete":true,"rules":[rule]})
                        }
                        5 => {
                            rule["status"] = json!("held");
                            json!({"complete":true,"rules":[rule]})
                        }
                        6 => {
                            return Some(CallToolResult::structured_error(
                                json!({"code":"session_grant_required","effect":"none"}),
                            ));
                        }
                        7 => json!({"complete":false,"rules":[rule]}),
                        8 => json!({"rules":[rule]}),
                        9..=14 => json!({"complete":true,"rules":[rule]}),
                        _ => panic!("unexpected variant"),
                    }
                }
                catalog::Request::Session(catalog::Session::Context { session_ref }) => {
                    assert_eq!(session_ref.as_deref(), Some("session:fixture"));
                    self.contexts.fetch_add(1, Ordering::SeqCst);
                    let mut context = json!({"session_ref":"session:fixture","node_ref":"fixture-host","instance_ref":"fixture-instance","address":{"native_session_id":"fixture-session","instance":{"node":"fixture-host","instance_id":"fixture-instance"}},"human_stop":{"held":false}});
                    match self.variant.load(Ordering::SeqCst) {
                        0 => (),
                        9 => context["human_stop"]["held"] = json!(true),
                        10 => context["human_stop"]["held"] = Value::Null,
                        11 => context["instance_ref"] = json!("foreign"),
                        12 => {
                            return Some(CallToolResult::structured_error(
                                json!({"code":"session_grant_required","effect":"none"}),
                            ));
                        }
                        14 => context["human_stop"]["held"] = json!("false"),
                        v => panic!("unexpected context read for {v}"),
                    }
                    context
                }
                _ => panic!("unexpected operation {request:?}"),
            };
            Some(CallToolResult::structured(result))
        })
    }
}

#[tokio::test]
async fn selected_modern_choice_status_is_exact_and_read_only() {
    let dir = tempfile::tempdir().unwrap();
    let authority = Arc::new(
        ScopedAuthority::new(
            dir.path().join("db"),
            dir.path().join("gate"),
            "fixture".into(),
        )
        .unwrap(),
    );
    let fixture = Arc::new(ChoiceOwner::default());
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
        sources: crate::panel::fixed_sources(vec![crate::panel::Source::new(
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
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        axum::serve(listener, crate::panel::routes(panel, None, false, false))
            .await
            .unwrap()
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    let url = format!(
        "{base}/api/autopilot/sessions/codex/fixture-session/choice-status?hostId=fixture-host"
    );
    let response = client
        .get(&url)
        .send()
        .await
        .unwrap()
        .error_for_status()
        .unwrap()
        .json::<Value>()
        .await
        .unwrap();
    assert_eq!(
        response,
        json!({"target":{"hostId":"fixture-host","harness":"codex","sessionId":"fixture-session","instanceRef":"fixture-instance"},
        "message":"Автопилот ждёт вашего выбора. Ответьте в этом чате, и он продолжит."})
    );
    // The retired GET was formerly rejected before any file access for this
    // query; the old POST was an unported tombstone. Neither may route now.
    let before = (fixture.reads.load(Ordering::SeqCst), fixture.contexts.load(Ordering::SeqCst));
    let retired_get = client.get(format!("{base}/api/autopilot/choices?status=retired"))
        .send().await.unwrap().status();
    let retired_post = client.post(format!("{base}/api/autopilot/choices/select"))
        .json(&json!({"request_id":"6f1d2c9e-6f1d-4c9e-8f1d-2c9e6f1d2c9e","choice_id":"fixture"}))
        .send().await.unwrap().status();
    assert_eq!((retired_get, retired_post), (reqwest::StatusCode::NOT_FOUND, reqwest::StatusCode::NOT_FOUND));
    assert_eq!((fixture.reads.load(Ordering::SeqCst), fixture.contexts.load(Ordering::SeqCst)), before);
    // Retired goals were static unavailable responses, with no owner or store I/O.
    let before = (fixture.reads.load(Ordering::SeqCst), fixture.contexts.load(Ordering::SeqCst));
    let goal = format!("{base}/api/autopilot/goals/codex/fixture-session");
    let goal_get = client.get(&goal).send().await.unwrap().status();
    let goal_put = client.put(&goal).json(&json!({})).send().await.unwrap().status();
    let activity_goals = client.get(format!("{base}/api/sessions/activity/goals"))
        .send().await.unwrap().status();
    assert_eq!((fixture.reads.load(Ordering::SeqCst), fixture.contexts.load(Ordering::SeqCst)), before);
    assert_eq!((goal_get, goal_put, activity_goals),
        (reqwest::StatusCode::NOT_FOUND, reqwest::StatusCode::NOT_FOUND, reqwest::StatusCode::NOT_FOUND));
    for variant in 1..=14 {
        fixture.variant.store(variant, Ordering::SeqCst);
        let reply = client.get(&url).send().await.unwrap();
        let body = reply.json::<Value>().await.unwrap();
        assert!(body["message"].is_null(), "{variant}: {body}");
    }
    assert_eq!(
        fixture.contexts.load(Ordering::SeqCst),
        6,
        "only exact verified choices require the fresh stop read"
    );
    let reads = fixture.reads.load(Ordering::SeqCst);
    for suffix in ["?hostId=wrong-host", ""] {
        let response = client
            .get(format!(
                "{base}/api/autopilot/sessions/codex/fixture-session/choice-status{suffix}"
            ))
            .send()
            .await
            .unwrap();
        assert!(!response.status().is_success());
    }
    assert_eq!(fixture.reads.load(Ordering::SeqCst), reads);
    server.abort();
}
