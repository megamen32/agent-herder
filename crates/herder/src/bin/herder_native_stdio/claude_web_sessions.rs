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

const INCOMPLETE: &str = "claude_project_inventory_incomplete";
const INVALID_DETAIL: &str = "claude_project_invalid_thread_detail";

enum ProjectRead<'a> {
    Metadata,
    Page(u64),
    Thread(&'a str),
}

#[derive(serde::Deserialize)]
struct ExportBrowser {
    command: Vec<String>,
    client_id: String,
    browser_id: String,
    tab_id: u64,
    organization_id: String,
    owner_node: String,
    owner_instance: String,
    owner_principal: String,
}

#[cfg(test)]
pub(super) static TEST_EXPORT_BROWSER: std::sync::OnceLock<(std::path::PathBuf, String)> =
    std::sync::OnceLock::new();

pub(super) async fn acquire_project(
    project: &str,
    policy: &super::owner_policy::OwnerPolicy,
) -> Result<Acquisition, &'static str> {
    let route = || std::env::var("HERDER_CLAUDE_PROJECT_BROWSER");
    #[cfg(test)]
    let route = || {
        TEST_EXPORT_BROWSER
            .get()
            .filter(|(db, _)| db == &policy.db)
            .map(|(_, config)| Ok(config.clone()))
            .unwrap_or_else(route)
    };
    let route = route().map_err(|_| "claude_project_browser_not_configured")?;
    let route = serde_json::from_str::<ExportBrowser>(&route)
        .map_err(|_| "claude_project_browser_invalid")?;
    if route.owner_node != policy.instance.node.0
        || route.owner_instance != policy.instance.instance_id
        || route.owner_principal != policy.principal.0
    {
        return Err("claude_project_browser_owner_mismatch");
    }
    let project = project.to_owned();
    tokio::task::spawn_blocking(move || {
        use herder::application::browser_chat_parent::StdioBrowserMcp;
        let mcp = StdioBrowserMcp {
            command: route.command.clone(),
            client_id: route.client_id.clone(),
        };
        acquire_from_browser(&route, &project, &mcp)
    })
    .await
    .map_err(|_| "claude_project_browser_unavailable")?
}

fn acquire_from_browser(
    route: &ExportBrowser,
    project: &str,
    browser: &impl herder::application::browser_chat_parent::BrowserMcp,
) -> Result<Acquisition, &'static str> {
    if !is_uuid(&route.organization_id) || route.browser_id.is_empty() || route.client_id.is_empty()
    {
        return Err("claude_project_browser_invalid");
    }
    let org = format!("/api/organizations/{}", route.organization_id);
    let limit = 30;
    collect_project(project, limit, |request| {
        let path = match request {
            ProjectRead::Metadata => format!("{org}/projects/{project}"),
            ProjectRead::Page(offset) => {
                format!("{org}/projects/{project}/conversations_v2?limit={limit}&offset={offset}")
            }
            ProjectRead::Thread(id) => format!(
                "{org}/chat_conversations/{id}?tree=True&rendering_mode=messages&render_all_tools=true"
            ),
        };
        let expression = format!(
            r#"(async()=>{{if(location.origin!=='https://claude.ai')return null;
            const r=await fetch({},{{redirect:'error',cache:'no-store'}});
            return r.ok ? JSON.stringify(await r.json()) : null;}})()"#,
            json!(path)
        );
        let reply = browser
            .call(
                "browser_evaluate",
                json!({
                    "browserId":route.browser_id,"tabId":route.tab_id,
                    "expression":expression,"awaitPromise":true
                }),
            )
            .map_err(|_| "claude_project_browser_unavailable")?;
        reply["result"]["value"]
            .as_str()
            .and_then(|result| serde_json::from_str(result).ok())
            .ok_or("claude_project_read_failed")
    })
}

fn is_uuid(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(i, byte)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn collect_project(
    project: &str,
    limit: u64,
    mut read: impl FnMut(ProjectRead<'_>) -> Result<Value, &'static str>,
) -> Result<Acquisition, &'static str> {
    if !is_uuid(project) {
        return Err("claude_project_identity_missing");
    }
    let coordinator = read(ProjectRead::Metadata)?;
    if coordinator["uuid"] != project || !coordinator["name"].is_string() {
        return Err("claude_project_identity_mismatch");
    }
    if coordinator["is_private"].as_bool() != Some(true) {
        return Err("claude_project_not_private");
    }
    let mut ids = BTreeMap::new();
    let mut offset = 0_u64;
    let mut total = None;
    loop {
        let body = read(ProjectRead::Page(offset))?;
        let page = &body["pagination"];
        let expected = page["total"].as_u64().ok_or(INCOMPLETE)?;
        let has_more = page["has_more"].as_bool().ok_or(INCOMPLETE)?;
        let rows = body["data"].as_array().ok_or(INCOMPLETE)?;
        let end = offset.checked_add(rows.len() as u64).ok_or(INCOMPLETE)?;
        if page["offset"].as_u64() != Some(offset)
            || page["limit"].as_u64() != Some(limit)
            || total.is_some_and(|total| total != expected)
            || rows.len() as u64 != limit.min(expected.checked_sub(offset).ok_or(INCOMPLETE)?)
            || has_more != (end < expected)
        {
            return Err(INCOMPLETE);
        }
        for row in rows {
            let id = row["uuid"]
                .as_str()
                .filter(|id| is_uuid(id))
                .ok_or(INCOMPLETE)?;
            if row["project_uuid"] != project
                || id == project
                || ids
                    .insert(id.to_owned(), row.get("current_leaf_message_uuid").cloned())
                    .is_some()
            {
                return Err(INCOMPLETE);
            }
        }
        if !has_more {
            if ids.len() as u64 != expected {
                return Err(INCOMPLETE);
            }
            break;
        }
        total = Some(expected);
        offset = offset
            .checked_add(limit)
            .filter(|next| *next > offset)
            .ok_or(INCOMPLETE)?;
    }
    let mut threads = Vec::with_capacity(ids.len());
    for (id, leaf) in &ids {
        let detail = read(ProjectRead::Thread(id))?;
        if detail["uuid"] != id.as_str()
            || detail["project_uuid"] != project
            || leaf
                .as_ref()
                .is_some_and(|leaf| Some(leaf) != detail.get("current_leaf_message_uuid"))
        {
            return Err(INVALID_DETAIL);
        }
        validate_tree(&detail)?;
        threads.push(detail);
    }
    Ok(Acquisition {
        coordinator,
        projects: vec![json!({"id":project,"threads":threads})],
        expected_unique_thread_count: ids.len() + 1,
    })
}

fn nonblank(value: &Value) -> bool {
    value.as_str().is_some_and(|text| !text.trim().is_empty())
}

fn has_payload(value: &Value) -> bool {
    match value {
        Value::Array(values) => values.iter().any(has_payload),
        Value::Object(fields) => fields.values().any(has_payload),
        Value::Number(_) | Value::Bool(_) => true,
        _ => nonblank(value),
    }
}

fn validate_tree(detail: &Value) -> Result<(), &'static str> {
    let messages = detail["chat_messages"].as_array().ok_or(INVALID_DETAIL)?;
    let mut parents = BTreeMap::new();
    for message in messages {
        let id = message["uuid"]
            .as_str()
            .filter(|id| !id.is_empty())
            .ok_or(INVALID_DETAIL)?;
        let parent = match message.get("parent_message_uuid") {
            Some(Value::Null) => None,
            Some(Value::String(id))
                if matches!(
                    id.as_str(),
                    "00000000-0000-0000-0000-000000000000" | "00000000-0000-4000-8000-000000000000"
                ) =>
            {
                None
            }
            Some(Value::String(id)) => Some(id.as_str()),
            _ => return Err(INVALID_DETAIL),
        };
        let meaningful_content = message["content"].as_array().is_some_and(|blocks| {
            blocks.iter().any(|block| match block["type"].as_str() {
                Some("text") => nonblank(&block["text"]),
                Some(kind) if !kind.trim().is_empty() => block.as_object().is_some_and(|fields| {
                    fields.iter().any(|(key, value)| {
                        !matches!(
                            key.as_str(),
                            "type" | "start_timestamp" | "stop_timestamp" | "citations"
                        ) && has_payload(value)
                    })
                }),
                _ => false,
            })
        });
        if message["truncated"] != false
            || !message["sender"].is_string()
            || !(nonblank(&message["text"]) || meaningful_content)
            || parents.insert(id, parent).is_some()
        {
            return Err(INVALID_DETAIL);
        }
    }
    let leaf = detail["current_leaf_message_uuid"]
        .as_str()
        .ok_or(INVALID_DETAIL)?;
    if !parents.contains_key(leaf)
        || parents.values().any(|parent| *parent == Some(leaf))
        || parents.values().filter(|parent| parent.is_none()).count() != 1
    {
        return Err(INVALID_DETAIL);
    }
    // With one root, every complete acyclic parent chain reaches that root.
    let mut visited = BTreeSet::new();
    for mut id in parents.keys().copied() {
        let mut path = BTreeSet::new();
        while !visited.contains(id) {
            if !path.insert(id) {
                return Err(INVALID_DETAIL);
            }
            match parents.get(id).ok_or(INVALID_DETAIL)? {
                Some(parent) => id = parent,
                None => break,
            }
        }
        visited.extend(path);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn claude_export_requires_explicit_private_project() {
        let project = "00000000-0000-4000-8000-000000000001";
        for private in [json!(null), json!(false), json!("true"), json!(1)] {
            let mut metadata = json!({"uuid": project, "name": "QA"});
            if !private.is_null() {
                metadata["is_private"] = private;
            }
            let result = collect_project(project, 1, |request| match request {
                ProjectRead::Metadata => Ok(metadata.clone()),
                _ => Err(INCOMPLETE),
            });
            assert_eq!(result.err(), Some("claude_project_not_private"));
        }
    }

    #[test]
    fn claude_export_requires_one_complete_rooted_tree_with_a_terminal_leaf() {
        let message = |id, parent| {
            json!({"uuid":id,"parent_message_uuid":parent,
            "sender":"human","text":"QA","truncated":false})
        };
        let tree = json!({"current_leaf_message_uuid":"reply","chat_messages":[
            message("root", None), message("reply", Some("root")), message("branch", Some("root"))
        ]});
        assert_eq!(validate_tree(&tree), Ok(()));
        let mut invalid = Vec::new();
        for (index, key, value) in [
            (2, "parent_message_uuid", json!(null)),
            (2, "parent_message_uuid", json!("missing")),
            (2, "parent_message_uuid", json!("branch")),
            (2, "text", json!(" \n")),
            (2, "truncated", json!(true)),
        ] {
            let mut broken = tree.clone();
            broken["chat_messages"][index][key] = value;
            invalid.push(broken);
        }
        for leaf in ["root", "missing"] {
            let mut broken = tree.clone();
            broken["current_leaf_message_uuid"] = json!(leaf);
            invalid.push(broken);
        }
        for content in [json!([]), json!([null, {}, {"type":"text","text":" "}])] {
            let mut broken = tree.clone();
            broken["chat_messages"][2]["text"] = json!("");
            broken["chat_messages"][2]["content"] = content;
            invalid.push(broken);
        }
        invalid.push(json!({"current_leaf_message_uuid":null,"chat_messages":[]}));
        let accepted: Vec<_> = invalid
            .iter()
            .enumerate()
            .filter_map(|(index, detail)| validate_tree(detail).is_ok().then_some(index))
            .collect();
        assert!(accepted.is_empty(), "accepted invalid cases: {accepted:?}");
    }
    #[test]
    fn claude_export_project_pages_and_raw_detail() {
        let project = "00000000-0000-4000-8000-000000000001";
        let thread = "00000000-0000-4000-8000-000000000002";
        let detail = json!({"uuid":thread,"project_uuid":project,"current_leaf_message_uuid":"reply",
            "chat_messages":[{"uuid":"prompt","parent_message_uuid":"00000000-0000-4000-8000-000000000000","sender":"human","text":"synthetic","truncated":false},
            {"uuid":"reply","parent_message_uuid":"prompt","sender":"assistant","content":[{"type":"text","text":"synthetic"}],"truncated":false}],"unknown":{"preserve":true}});
        let acquire = |terminal, detail: Value| {
            collect_project(project, 1, |request| {
                Ok(match request {
                    ProjectRead::Metadata => json!({"uuid":project,"name":"QA","is_private":true}),
                    ProjectRead::Page(0) => {
                        json!({"data":[{"uuid":thread,"project_uuid":project}],"pagination":{"limit":1,"offset":0,"total":1,"has_more":terminal}})
                    }
                    ProjectRead::Thread(id) if id == thread => detail.clone(),
                    _ => panic!("unexpected request"),
                })
            })
        };
        let result = acquire(false, detail.clone()).unwrap();
        assert_eq!(result.projects[0]["threads"], json!([detail]));
        assert!(acquire(true, detail.clone()).is_err());
        assert!(acquire(false, json!({"uuid":thread,"project_uuid":project})).is_err());
        let mut foreign = detail;
        foreign["project_uuid"] = json!("other");
        assert!(acquire(false, foreign).is_err());
    }
    #[test]
    fn claude_export_rejects_repeated_offsets_totals_and_ids_before_detail() {
        let project = "00000000-0000-4000-8000-000000000001";
        let first = "00000000-0000-4000-8000-000000000002";
        let second = "00000000-0000-4000-8000-000000000003";
        let row = |uuid| json!({"uuid":uuid,"project_uuid":project});
        let page = |data, offset, total, has_more| {
            json!({"data":[data],"pagination":{
                "limit":1,"offset":offset,"total":total,"has_more":has_more
            }})
        };
        for last in [
            page(row(second), 0, 2, Some(false)),
            page(row(second), 1, 3, Some(true)),
            page(row(second), 1, 2, None),
            page(row(first), 1, 2, Some(false)),
        ] {
            let result = collect_project(project, 1, |request| {
                Ok(match request {
                    ProjectRead::Metadata => json!({"uuid":project,"name":"QA","is_private":true}),
                    ProjectRead::Page(0) => page(row(first), 0, 2, Some(true)),
                    ProjectRead::Page(1) => last.clone(),
                    _ => panic!("invalid inventory must be rejected before detail acquisition"),
                })
            });
            assert_eq!(result.err(), Some(INCOMPLETE));
        }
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
