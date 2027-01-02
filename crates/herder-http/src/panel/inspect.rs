//! Session inspector and its neighbours in the web UI: the facts the inspector
//! shows, the visualization page, the model launch
//! verdict of the Projects page and the directory picker of a new chat.
//! Decisions are pure functions in the submodules; handlers only read, call
//! and answer.
use super::*;
use axum::{http::header, response::IntoResponse};

mod dirs;
mod facts;
mod file_editor;
mod page;
mod verdict;

pub(super) fn routes() -> Router<Panel> {
    Router::new()
        .route("/api/model-launch-verdict", get(verdict::launch_verdict))
        .route("/api/fs/dirs", get(dirs::list_dirs))
        .route("/api/sessions/{harness}/{id}/inspect", get(inspect))
        .route(
            "/api/sessions/{harness}/{id}/visualization",
            get(visualization),
        )
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostQuery {
    #[serde(alias = "runtimeHostId")]
    host_id: Option<String>,
    file: Option<String>,
}

/// What the session pages read: the session, its transcript, its children.
struct Loaded {
    session: Value,
    messages: Vec<Value>,
    complete: bool,
    children: Vec<Value>,
}

fn file_editor_message_cursor(
    instance_ref: Option<&str>,
    file_evidence: bool,
) -> Option<&'static str> {
    (file_evidence && instance_ref == Some("codex-local"))
        .then_some(herder::application::scoped_stop::mcp_read::FILE_EDITOR_MESSAGE_CURSOR)
}

/// The session of one scope, its messages, and the child sessions registered
/// under it. The same verification as the transcript route.
async fn load(panel: Panel, harness: &str, host: Option<&str>, id: &str, file_evidence: bool) -> Result<Loaded, Error> {
    let (panel, context) = panel.target(harness, host, id).await?;
    let page = panel.call("session_list", json!({})).await?;
    let rows: &[Value] = page["sessions"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    let row = rows
        .iter()
        .find(|r| r["session_ref"] == context["session_ref"])
        .ok_or_else(|| error(StatusCode::CONFLICT, "unverified session"))?;
    let session = panel.row(row)?;
    let own_key = format!(
        "{}:{}",
        session["harness"].as_str().unwrap_or(""),
        session["id"].as_str().unwrap_or("")
    );
    let children = rows
        .iter()
        .filter(|r| {
            parent_key(r, r["harness"].as_str().unwrap_or("")).as_deref() == Some(own_key.as_str())
        })
        .filter_map(|r| panel.row(r).ok())
        .collect();
    let mut arguments = json!({"session_ref": context["session_ref"]});
    if let Some(cursor) = file_editor_message_cursor(
        context
            .pointer("/owner/instance_ref")
            .and_then(Value::as_str),
        file_evidence,
    ) {
        arguments["cursor"] = json!(cursor);
    }
    let result = panel.call("session_messages", arguments).await?;
    let messages = result
        .pointer("/page/messages")
        .or_else(|| result.get("messages"))
        .and_then(Value::as_array)
        .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "invalid messages"))?;
    let messages = messages.iter().map(herder_http::history::without_keys).collect();
    let complete = result.pointer("/page/complete") == Some(&Value::Bool(true));
    Ok(Loaded {
        session,
        messages,
        complete,
        children,
    })
}

/// Files changed in the session's working directory, by git itself. Any
/// failure (not a repository, no git) answers an empty list, as before.
async fn worktree_files(cwd: &str) -> Vec<String> {
    if !facts::probe_worktree(cwd) {
        return Vec::new();
    }
    let cwd = cwd.to_owned();
    // As the old server: a slow repository answers an empty list after 4 s.
    let read = tokio::task::spawn_blocking(move || git_status(&cwd));
    match tokio::time::timeout(std::time::Duration::from_secs(4), read).await {
        Ok(Ok(files)) => files,
        _ => Vec::new(),
    }
}

fn git(cwd: &str, args: &[&str]) -> Option<String> {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(cwd)
        .args(args)
        .output()
        .ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn git_status(cwd: &str) -> Vec<String> {
    let Some(prefix) = git(cwd, &["rev-parse", "--show-prefix"]) else {
        return Vec::new();
    };
    git(
        cwd,
        &[
            "status",
            "--porcelain=v1",
            "-z",
            "--no-renames",
            "--untracked-files=all",
            "--",
            ".",
        ],
    )
    .map(|out| facts::worktree_paths(&out, prefix.trim()))
    .unwrap_or_default()
}

async fn inspect(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    Query(query): Query<HostQuery>,
) -> Result<Json<Value>, Error> {
    let local_host = panel.host.clone();
    let file = query.file;
    let loaded = load(panel, &harness, query.host_id.as_deref(), &id, file.is_some()).await?;
    if let Some(file) = file.as_deref() {
        let mut answer = file_editor::inspect(&loaded.session, &loaded.messages, loaded.complete, &local_host, file).await;
        answer["identity"] = json!({"sessionId":loaded.session["id"],"harness":loaded.session["harness"],"hostId":loaded.session["hostId"]});
        return Ok(Json(answer));
    }
    let worktree = if loaded.session["hostId"].as_str() == Some(local_host.as_str()) {
        worktree_files(loaded.session["cwd"].as_str().unwrap_or("")).await
    } else {
        Vec::new()
    };
    Ok(Json(facts::inspect_facts(
        &loaded.session,
        &loaded.messages,
        &loaded.children,
        &worktree,
        loaded.complete,
    )))
}

async fn visualization(
    State(panel): State<Panel>,
    Path((harness, id)): Path<(String, String)>,
    Query(query): Query<HostQuery>,
) -> Result<Response, Error> {
    let loaded = load(panel, &harness, query.host_id.as_deref(), &id, false).await?;
    let html = page::visualization_page(&loaded.session, &loaded.messages);
    Ok((
        [
            (header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store"),
        ],
        html,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn retired_conversion_post_does_not_call_owner() {
        use herder::{
            application::scoped_stop::{ScopedAuthority, mcp_task_server::ScopedTaskServer},
            auth::identity::{Caller, ConnectionIdentity, PrincipalId, VerifiedPrincipal},
            mcp::transport::{ApplicationFuture, ApplicationPort},
        };
        use std::sync::{Arc, atomic::{AtomicUsize, Ordering}};
        struct NoConversionOwner(AtomicUsize);
        impl ApplicationPort for NoConversionOwner {
            fn call<'a>(&'a self, _identity: &'a ConnectionIdentity, _request: catalog::Request) -> ApplicationFuture<'a> {
                Box::pin(async move {
                    self.0.fetch_add(1, Ordering::SeqCst);
                    None
                })
            }
        }
        let dir = tempfile::tempdir().unwrap();
        let authority = Arc::new(ScopedAuthority::new(dir.path().join("db"),dir.path().join("gate"),"fixture".into()).unwrap());
        let fixture = Arc::new(NoConversionOwner(AtomicUsize::new(0)));
        let owner = Arc::new(ScopedTaskServer::new(ConnectionIdentity::new(Caller::Principal(VerifiedPrincipal {id:PrincipalId("fixture-owner".into())}),None),vec![],authority,fixture.clone()));
        let panel = Panel {sources:crate::panel::fixed_sources(vec![crate::panel::Source::new("fixture-instance","fixture-host","codex",owner.clone())]),server:owner.into(),harness:"codex".into(),host:"fixture-host".into()};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}",listener.local_addr().unwrap());
        let server = tokio::spawn(async move {axum::serve(listener,crate::panel::routes(panel,None,false,false,false)).await.unwrap()});
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response = client.post(format!("{base}/api/sessions/codex/fixture-session/convert"))
            .json(&json!({"to":"opencode"})).send().await.unwrap();
        assert_eq!(response.status(),reqwest::StatusCode::NOT_FOUND);
        assert_eq!(fixture.0.load(Ordering::SeqCst),0);
        server.abort();
    }

    #[test]
    fn file_editor_message_cursor_is_only_for_codex_local() {
        let cursor = Some(herder::application::scoped_stop::mcp_read::FILE_EDITOR_MESSAGE_CURSOR);
        assert_eq!(
            file_editor_message_cursor(Some("codex-local"), true),
            cursor
        );
        assert_eq!(
            file_editor_message_cursor(Some("opencode-noticeplace-local"), true),
            None
        );
        assert_eq!(file_editor_message_cursor(None, true), None);
        assert_eq!(file_editor_message_cursor(Some("codex-local"), false), None);
    }

    #[test]
    fn host_query_accepts_the_runtime_alias() {
        let query: HostQuery = serde_json::from_value(json!({"runtimeHostId": "h1"})).unwrap();
        assert_eq!(query.host_id.as_deref(), Some("h1"));
    }
}

#[cfg(test)]
mod file_editor_http_tests;
