//! Read-only Claude Web session inventory and project/thread lineage.
//!
//! Authentication is deliberately loaded inside this owner boundary. The
//! token is never included in an error or returned value.
use herder::application::claude_project_export::Acquisition;
use reqwest::Client;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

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
    if coordinator && let Some(name) = project_name(&row) {
        result["title"] = json!(format!("Project coordinator (\"{}\")", name));
    }
    result
}

async fn authenticated_inventory(
    client: &Client,
    token: &str,
    page: Option<&str>,
) -> Result<Value, &'static str> {
    let mut request = client
        .get(API)
        .query(&[("limit", "200")])
        .bearer_auth(token)
        .header("anthropic-version", "2023-06-01")
        .header("anthropic-beta", "ccr-byoc-2025-07-29");
    if let Some(page) = page {
        request = request.query(&[("page", page)]);
    }
    let response = request
        .send()
        .await
        .map_err(|_| "cloud_sessions_unavailable")?;
    if !response.status().is_success() {
        return Err("cloud_sessions_unavailable");
    }
    response.json().await.map_err(|_| "cloud_sessions_invalid")
}

pub(super) async fn list() -> Result<Value, &'static str> {
    let body = authenticated_inventory(&Client::new(), &access_token(&config_dir())?, None).await?;
    let rows = body["data"]
        .as_array()
        .or_else(|| body.as_array())
        .ok_or("cloud_sessions_invalid")?;
    let sessions: Vec<Value> = rows.iter().cloned().map(normalize).collect();
    Ok(
        json!({"sessions": sessions, "next_cursor": body["next_page"], "complete": body["has_more"] != true, "source":"claude-web-api"}),
    )
}

pub(super) async fn acquire_project(coordinator: &str) -> Result<Acquisition, &'static str> {
    let token = access_token(&config_dir())?;
    let client = Client::new();
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    let mut page = None;
    loop {
        let mut body = authenticated_inventory(&client, &token, page.as_deref()).await?;
        page = next_page(&body)?.map(str::to_owned);
        let Value::Array(batch) = body["data"].take() else {
            return Err("cloud_sessions_invalid");
        };
        rows.extend(batch);
        let Some(cursor) = &page else {
            break;
        };
        if !seen.insert(cursor.clone()) {
            return Err("claude_project_inventory_incomplete");
        }
    }
    complete_project(&rows, coordinator)
}

fn next_page(body: &Value) -> Result<Option<&str>, &'static str> {
    // Claude's session listing uses an explicit null next_page at the end.
    match body.get("next_page") {
        Some(Value::Null) if body["has_more"] != true => Ok(None),
        Some(Value::String(cursor)) if !cursor.is_empty() && body["has_more"] != false => {
            Ok(Some(cursor))
        }
        _ => Err("claude_project_inventory_incomplete"),
    }
}

fn complete_project(rows: &[Value], coordinator_id: &str) -> Result<Acquisition, &'static str> {
    let mut coordinators = rows.iter().filter(|row| row["id"] == coordinator_id);
    let coordinator = coordinators
        .next()
        .filter(|row| project_root(row))
        .ok_or("claude_project_coordinator_not_found")?;
    if coordinators.any(|row| row != coordinator) {
        return Err("claude_project_conflicting_coordinator");
    }
    let project_id = coordinator["project_id"]
        .as_str()
        .ok_or("claude_project_identity_missing")?;
    let mut projects = BTreeMap::from([(project_id, Vec::new())]);
    let mut unique = BTreeSet::from([coordinator_id]);
    let mut children = BTreeMap::<_, Vec<_>>::new();
    for row in rows {
        if let Some(parent) = row["parent_session_id"].as_str() {
            children.entry(parent).or_default().push(row);
        }
    }
    let mut pending = vec![coordinator_id];
    while let Some(parent) = pending.pop() {
        for row in children.remove(parent).into_iter().flatten() {
            let project_id = row["project_id"]
                .as_str()
                .ok_or("claude_project_identity_missing")?;
            let id = row["id"].as_str().ok_or("claude_thread_identity_missing")?;
            if unique.insert(id) {
                pending.push(id);
            }
            projects.entry(project_id).or_default().push(row);
        }
    }
    Ok(Acquisition {
        coordinator: coordinator.clone(),
        projects: projects
            .into_iter()
            .map(|(id, threads)| json!({"id":id,"threads":threads}))
            .collect(),
        expected_unique_thread_count: unique.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn claude_export_acquisition_requires_explicit_terminal_inventory() {
        let mut body = json!({"data":[{"id":"root","project_id":"a"},
            {"id":"thread","parent_session_id":"root","project_id":"a","raw":{"x":1}},
            {"id":"other","parent_session_id":"elsewhere","project_id":"b"},
            {"id":"nested","parent_session_id":"thread","project_id":"b"}]});
        assert_eq!(next_page(&body), Err("claude_project_inventory_incomplete"));
        body["next_page"] = json!("more");
        assert_eq!(next_page(&body), Ok(Some("more")));
        body["next_page"] = Value::Null;
        body["has_more"] = json!(true);
        assert_eq!(next_page(&body), Err("claude_project_inventory_incomplete"));
        body["has_more"] = json!(false);
        assert_eq!(next_page(&body), Ok(None));
        let export = complete_project(body["data"].as_array().unwrap(), "root").unwrap();
        assert_eq!(export.expected_unique_thread_count, 3);
        assert_eq!(export.projects[0]["threads"], json!([body["data"][1]]));
        assert_eq!(export.projects[1]["threads"], json!([body["data"][3]]));
    }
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
