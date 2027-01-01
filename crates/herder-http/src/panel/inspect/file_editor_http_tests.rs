//! Exact owner-gated inspector route, real Git facts and synthetic native receipt.
use super::*;
use herder::{
    application::scoped_stop::{ScopedAuthority, mcp_task_server::ScopedTaskServer},
    auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
    mcp::transport::{ApplicationFuture, ApplicationPort},
};
use rmcp::model::CallToolResult;

struct InspectorOwner {
    cwd: String,
    messages: Value,
}
impl ApplicationPort for InspectorOwner {
    fn call<'a>(
        &'a self,
        _: &'a ConnectionIdentity,
        request: catalog::Request,
    ) -> ApplicationFuture<'a> {
        Box::pin(async move {
            let value = match request {
                catalog::Request::Session(catalog::Session::Resolve {
                    harness,
                    native_session_id,
                    node_ref,
                }) => {
                    assert_eq!(
                        (
                            harness.as_str(),
                            native_session_id.as_str(),
                            node_ref.as_deref()
                        ),
                        ("codex", "fixture-session", Some("fixture-host"))
                    );
                    json!({"session_ref":"session:fixture","owner":{"instance_ref":"fixture-instance",
                        "node_ref":"fixture-host","harness":"codex","native_session_id":"fixture-session"}})
                }
                catalog::Request::Sessions(catalog::Sessions::List { .. }) => json!({"sessions":[{
                    "session_ref":"session:fixture","id":"fixture-session","native":{"id":"fixture-session","cwd":self.cwd}
                }]}),
                catalog::Request::Session(catalog::Session::Messages { session_ref, cursor, .. }) => {
                    assert_eq!(session_ref, "session:fixture");
                    assert_eq!(cursor.as_deref(), Some(herder::application::scoped_stop::mcp_read::FILE_EDITOR_MESSAGE_CURSOR));
                    json!({"page":{"complete":true,"messages":self.messages}})
                }
                _ => panic!("unexpected inspection operation {request:?}"),
            };
            Some(CallToolResult::structured(value))
        })
    }
}

fn git(cwd: &std::path::Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args([
            "-c",
            "user.name=Fixture agent",
            "-c",
            "user.email=fixture@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[tokio::test]
async fn inspector_exact_file_editor_uses_commit_or_matching_success_and_never_guesses() {
    let temp = tempfile::tempdir().unwrap();
    let repo = temp.path().join("repo");
    std::fs::create_dir(&repo).unwrap();
    git(&repo, &["init", "--quiet"]);
    std::fs::write(repo.join("committed.txt"), "fixture").unwrap();
    git(&repo, &["add", "--", "committed.txt"]);
    git(&repo, &["commit", "--quiet", "-m", "fixture"]);
    std::fs::write(repo.join("recorded.txt"), "synthetic recording\n").unwrap();
    std::fs::write(repo.join("unknown.txt"), "unattributed change").unwrap();
    let cwd = repo.to_str().unwrap();
    let messages = json!([{"id":"write-event","role":"assistant","parts":[
        {"type":"tool_call","name":"apply_patch","call_id":"c","cwd":cwd,
         "input":"*** Begin Patch\n*** Add File: recorded.txt\n+synthetic recording\n*** End Patch"},
        {"type":"tool_result","name":"apply_patch","call_id":"c","timestamp":"2027-01-02T00:00:00Z",
         "output":"Success. Updated the following files:\nA recorded.txt"}
    ]},{"id":"read","role":"assistant","parts":[
        {"type":"tool_call","name":"shell","input":{"command":"cat unknown.txt"}}
    ]}]);
    let authority = Arc::new(
        ScopedAuthority::new(
            temp.path().join("db"),
            temp.path().join("gate"),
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
        Arc::new(InspectorOwner {
            cwd: cwd.into(),
            messages,
        }),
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
        axum::serve(
            listener,
            crate::panel::routes(panel, None, false, false, false),
        )
        .await
        .unwrap()
    });
    let client = reqwest::Client::builder().no_proxy().build().unwrap();
    for (path, expected) in [
        ("committed.txt", "commit"),
        ("recorded.txt", "session"),
        ("unknown.txt", "unknown"),
    ] {
        let response = client
            .get(format!("{base}/api/sessions/codex/fixture-session/inspect"))
            .query(&[("hostId", "fixture-host"), ("file", path)])
            .send()
            .await
            .unwrap()
            .error_for_status()
            .unwrap()
            .json::<Value>()
            .await
            .unwrap();
        assert_eq!(response["identity"]["sessionId"], "fixture-session");
        assert_eq!(response["path"], path);
        assert_eq!(response["lastEditor"]["kind"], expected, "{response}");
        if expected == "commit" {
            assert_eq!(response["lastEditor"]["author"], "Fixture agent");
        }
        assert!(!response.to_string().contains("synthetic recording"));
        assert!(!response.to_string().contains("unattributed change"));
    }
    server.abort();
}
