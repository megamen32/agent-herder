//! Session inspector and its neighbours in the web UI: the facts the inspector
//! shows, the visualization page, the conversion answer, the model launch
//! verdict of the Projects page and the directory picker of a new chat.
//! Decisions are pure functions in the submodules; handlers only read, call
//! and answer.
use super::*;
use axum::{body::Bytes, http::header, response::IntoResponse};

mod dirs;
mod facts;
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
        .route("/api/sessions/{harness}/{id}/convert", post(convert))
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HostQuery {
    #[serde(alias = "runtimeHostId")]
    host_id: Option<String>,
}

/// What the session pages read: the session, its transcript, its children.
struct Loaded {
    session: Value,
    messages: Vec<Value>,
    complete: bool,
    children: Vec<Value>,
}

/// The session of one scope, its messages, and the child sessions registered
/// under it. The same verification as the transcript route.
async fn load(panel: Panel, harness: &str, host: Option<&str>, id: &str) -> Result<Loaded, Error> {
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
    let result = panel
        .call(
            "session_messages",
            json!({"session_ref": context["session_ref"]}),
        )
        .await?;
    let messages = result
        .pointer("/page/messages")
        .or_else(|| result.get("messages"))
        .and_then(Value::as_array)
        .ok_or_else(|| error(StatusCode::BAD_GATEWAY, "invalid messages"))?
        .clone();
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
    let loaded = load(panel, &harness, query.host_id.as_deref(), &id).await?;
    let worktree = worktree_files(loaded.session["cwd"].as_str().unwrap_or("")).await;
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
    let loaded = load(panel, &harness, query.host_id.as_deref(), &id).await?;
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

/// Why a conversion request is refused before anything is attempted: only
/// Codex sessions move, and only into OpenCode.
pub(super) fn convert_refusal(harness: &str, to: Option<&str>) -> Option<&'static str> {
    if to != Some("opencode") {
        return Some("Доступен перевод только в OpenCode.");
    }
    if harness != "codex" {
        return Some("Перевод в OpenCode доступен только для сессий Codex.");
    }
    None
}

/// Conversion has no Rust backend yet, so an allowed request answers 501 with
/// the code the UI shows, and nothing is changed.
async fn convert(Path((harness, _id)): Path<(String, String)>, body: Bytes) -> Response {
    let to = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|value| value["to"].as_str().map(str::to_owned));
    if let Some(message) = convert_refusal(&harness, to.as_deref()) {
        return error(StatusCode::BAD_REQUEST, message).into_response();
    }
    (
        StatusCode::NOT_IMPLEMENTED,
        Json(json!({"error": "conversion_not_ported"})),
    )
        .into_response()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn conversion_is_only_offered_from_codex_to_opencode() {
        assert_eq!(convert_refusal("codex", Some("opencode")), None);
        assert_eq!(
            convert_refusal("codex", Some("claude")),
            Some("Доступен перевод только в OpenCode.")
        );
        assert_eq!(
            convert_refusal("codex", None),
            Some("Доступен перевод только в OpenCode.")
        );
        assert_eq!(
            convert_refusal("claude", Some("opencode")),
            Some("Перевод в OpenCode доступен только для сессий Codex.")
        );
    }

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
        let server = tokio::spawn(async move {axum::serve(listener,crate::panel::routes(panel,None,false,false)).await.unwrap()});
        let client = reqwest::Client::builder().no_proxy().build().unwrap();
        let response = client.post(format!("{base}/api/sessions/codex/fixture-session/convert"))
            .json(&json!({"to":"opencode"})).send().await.unwrap();
        assert_eq!(response.status(),reqwest::StatusCode::NOT_FOUND);
        assert_eq!(fixture.0.load(Ordering::SeqCst),0);
        server.abort();
    }

    #[test]
    fn host_query_accepts_the_runtime_alias() {
        let query: HostQuery = serde_json::from_value(json!({"runtimeHostId": "h1"})).unwrap();
        assert_eq!(query.host_id.as_deref(), Some("h1"));
    }
}
