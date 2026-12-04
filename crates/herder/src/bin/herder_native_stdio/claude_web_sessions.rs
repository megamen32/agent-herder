//! Read-only Claude Web session inventory and project/thread lineage.
//!
//! Authentication is deliberately loaded inside this owner boundary. The
//! token is never included in an error or returned value.
use reqwest::Client;
use serde_json::{Value, json};
use std::path::Path;

const API: &str = "https://api.anthropic.com/v1/sessions";

fn access_token(config_dir: &Path) -> Result<String, &'static str> {
    let bytes = std::fs::read(config_dir.join(".credentials.json"))
        .map_err(|_| "cloud_credentials_unavailable")?;
    let value: Value = serde_json::from_slice(&bytes).map_err(|_| "cloud_credentials_invalid")?;
    value["claudeAiOauth"]["accessToken"]
        .as_str()
        .filter(|token| !token.is_empty())
        .map(str::to_owned)
        .ok_or("cloud_credentials_missing")
}

fn config_dir() -> std::path::PathBuf {
    std::env::var_os("HERDER_CLAUDE_WEB_CONFIG_DIR")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| "/home/roomhacker/.claude-web".into())
}

fn project_root(row: &Value) -> bool {
    row["parent_session_id"].is_null()
        && (row["project_id"].as_str().is_some_and(|id| !id.is_empty())
            || row["origin"] == "claude-in-hearth"
            || row["title"]
                .as_str()
                .is_some_and(|title| title.starts_with("Project coordinator (")))
}

fn project_name(row: &Value) -> Option<&str> {
    row["project_name"]
        .as_str()
        .or_else(|| row["project"]["name"].as_str())
}

fn normalize(row: Value) -> Value {
    let id = row["id"]
        .as_str()
        .or_else(|| row["session_id"].as_str())
        .unwrap_or_default();
    let parent = row["parent_session_id"].as_str();
    let coordinator = project_root(&row);
    let mut result = json!({
        "id": id,
        "nativeSessionId": id,
        "hostId": "claude-web",
        "harness": "claude",
        "origin": row["origin"].as_str().unwrap_or("claude-in-hearth"),
        "parentSessionId": parent,
        "projectId": row["project_id"],
        "title": row["title"].as_str().or_else(|| row["name"].as_str()),
        "status": row["status"],
        "updatedAt": row["updated_at"].as_str().or_else(|| row["updatedAt"].as_str()),
        "kind": if coordinator { "project_coordinator" } else if parent.is_some() { "project_thread" } else { "session" },
    });
    if coordinator {
        if let Some(name) = project_name(&row) {
            result["title"] = json!(format!("Project coordinator (\"{}\")", name));
        }
    }
    result
}

pub(super) async fn list() -> Result<Value, &'static str> {
    let token = access_token(&config_dir())?;
    let response = Client::new()
        .get(API)
        .query(&[("limit", "200")])
        .bearer_auth(token)
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "ccr-byoc-2025-07-29")
        .send()
        .await
        .map_err(|_| "cloud_sessions_unavailable")?;
    if !response.status().is_success() {
        return Err("cloud_sessions_unavailable");
    }
    let body: Value = response
        .json()
        .await
        .map_err(|_| "cloud_sessions_invalid")?;
    let rows = body["data"]
        .as_array()
        .or_else(|| body.as_array())
        .ok_or("cloud_sessions_invalid")?;
    let sessions: Vec<Value> = rows.iter().cloned().map(normalize).collect();
    Ok(
        json!({"sessions": sessions, "next_cursor": body["next_page"], "complete": body["has_more"] != true, "source":"claude-web-api"}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn projects_become_coordinators_and_threads_keep_parent() {
        let coordinator =
            normalize(json!({"id":"session_root","project_id":"p","project_name":"Demo"}));
        assert_eq!(coordinator["kind"], "project_coordinator");
        assert_eq!(coordinator["title"], "Project coordinator (\"Demo\")");
        let thread = normalize(
            json!({"id":"session_thread","project_id":"p","parent_session_id":"session_root"}),
        );
        assert_eq!(thread["parentSessionId"], "session_root");
        assert_eq!(thread["kind"], "project_thread");
    }
}
