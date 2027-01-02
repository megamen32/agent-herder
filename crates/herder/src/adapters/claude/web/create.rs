use super::*;
use std::os::unix::fs::PermissionsExt;
use tokio::{io::AsyncReadExt, time::timeout};
#[cfg(test)]
mod tests;

#[derive(serde::Deserialize)]
struct Task {
    fire_url: String,
    token_file: PathBuf,
    config_dir: PathBuf,
    repositories: Vec<String>,
}

fn tasks(dirs: &[PathBuf]) -> Vec<Task> {
    let raw = std::env::var("HERDER_CLAUDE_WEB_ROUTINES").unwrap_or_default();
    let mut tasks = serde_json::from_str::<Vec<Task>>(&raw).unwrap_or_default();
    tasks.retain(|task| {
        dirs.contains(&task.config_dir)
            && task.token_file.is_absolute()
            && !task.repositories.is_empty()
            && task
                .fire_url
                .strip_prefix("https://api.anthropic.com/v1/claude_code/routines/trig_")
                .and_then(|s| s.strip_suffix("/fire"))
                .is_some_and(|id| !id.is_empty() && id.bytes().all(|b| b.is_ascii_alphanumeric()))
    });
    tasks
}

pub(crate) fn has_routines(dirs: &[PathBuf]) -> bool {
    !tasks(dirs).is_empty()
}

fn repo(url: &str) -> Option<String> {
    let slug = [
        "https://github.com/",
        "git@github.com:",
        "ssh://git@github.com/",
    ]
    .iter()
    .find_map(|prefix| url.strip_prefix(prefix))
    .unwrap_or(url)
    .trim_end_matches('/');
    let slug = slug.strip_suffix(".git").unwrap_or(slug);
    let (owner, name) = slug.split_once('/')?;
    [owner, name]
        .iter()
        .all(|s| {
            !matches!(*s, "" | "." | "..")
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        })
        .then(|| slug.to_ascii_lowercase())
}

fn select(tasks: &[Task], dir: &Path, row: &Value) -> Option<(usize, Vec<String>)> {
    let sources = row["session_context"]["sources"]
        .as_array()?
        .iter()
        .map(|s| {
            repo(
                s["url"]
                    .as_str()
                    .or(s["repository"].as_str())
                    .or(s.as_str())?,
            )
        })
        .collect::<Option<Vec<_>>>()?;
    if sources.is_empty() {
        return tasks
            .iter()
            .position(|task| task.config_dir == dir)
            .map(|index| (index, Vec::new()));
    }
    let first = sources.first()?;
    let mut fallback = None;
    for (index, task) in tasks
        .iter()
        .enumerate()
        .filter(|(_, t)| t.config_dir == dir)
    {
        let has = |s: &String| task.repositories.iter().any(|r| r.eq_ignore_ascii_case(s));
        if !has(first) {
            continue;
        }
        let missing: Vec<_> = sources.iter().filter(|s| !has(s)).cloned().collect();
        if missing.is_empty() {
            return Some((index, missing));
        }
        fallback.get_or_insert((index, missing));
    }
    fallback
}

fn refused(message: &'static str) -> Fault {
    Fault {
        message,
        data: Some(json!({"outcome":"not_created"})),
        ..ERROR
    }
}
fn unknown() -> Fault {
    Fault {
        data: Some(json!({"outcome":"unknown"})),
        ..ERROR
    }
}

fn payload(marker: &str, missing: &[String], prompt: &str) -> Result<String, Fault> {
    let mut text = format!("{marker}\n");
    if !missing.is_empty() {
        text.push_str(&format!("Missing repositories: {}\n", missing.join(", ")));
    }
    let (brief, cut) = prompt.split_once("\nCut:\n").unwrap_or((prompt, ""));
    text.push_str(brief);
    let remaining = 65536usize
        .checked_sub(text.chars().count())
        .ok_or_else(|| refused("Task exceeds routine text limit"))?;
    if !cut.is_empty() && remaining > 6 {
        text.push_str("\nCut:\n");
        text.extend(
            cut.chars()
                .skip(cut.chars().count().saturating_sub(remaining - 6)),
        );
    }
    Ok(text)
}

async fn find(web: &Web, start: i64, marker: &str) -> Result<Option<String>, Fault> {
    for row in web.pages("", None).await? {
        let created =
            chrono::DateTime::parse_from_rfc3339(row["created_at"].as_str().ok_or(ERROR)?)
                .map_err(|_| ERROR)?;
        if created.timestamp() < start {
            continue;
        }
        let id = row["id"].as_str().filter(|s| web_id(s)).ok_or(ERROR)?;
        let path = format!(
            "../code/sessions/{}/events",
            id.replacen("session_", "cse_", 1)
        );
        let page = web
            .fetch(&path, &[("limit", "100"), ("sort_order", "asc")], false)
            .await?;
        if page["data"]
            .as_array()
            .ok_or(ERROR)?
            .iter()
            .filter_map(|event| message(event["payload"].clone(), id, 0))
            .any(|m| m["role"] == "user" && m["text"].as_str().is_some_and(|s| s.contains(marker)))
        {
            return Ok(Some(id.into()));
        }
    }
    Ok(None)
}

async fn fire(owner: &Web, task: &Task, text: &str) -> Result<Option<String>, Fault> {
    let invalid = || refused("Routine token unavailable");
    let mut file = tokio::fs::File::open(&task.token_file)
        .await
        .map_err(|_| invalid())?;
    let meta = file.metadata().await.map_err(|_| invalid())?;
    if !meta.is_file() || meta.permissions().mode() & 0o777 != 0o600 {
        return Err(invalid());
    }
    let mut token = String::new();
    file.read_to_string(&mut token)
        .await
        .map_err(|_| invalid())?;
    if token.trim().is_empty() {
        return Err(invalid());
    }
    // The owner client disables both redirects and retries. Never replay this POST.
    let response = owner
        .client
        .post(&task.fire_url)
        .bearer_auth(token.trim())
        .header("anthropic-version", "2026-10-21")
        .json(&json!({"text":text}))
        .timeout(ACCOUNT)
        .send()
        .await;
    let Ok(response) = response else {
        return Ok(None);
    };
    match response.status().as_u16() {
        400 | 401 | 403 | 404 | 429 => Err(refused("Routine refused creation")),
        200 => {
            let row = response.json::<Value>().await.unwrap_or_default();
            Ok(row["claude_code_session_id"]
                .as_str()
                .map(|s| {
                    s.strip_prefix("cse_")
                        .map_or_else(|| s.to_owned(), |suffix| format!("session_{suffix}"))
                })
                .filter(|s| web_id(s)))
        }
        _ => Ok(None),
    }
}

pub(super) async fn request(api: &str, dirs: &[PathBuf], options: &Value) -> Result<Value, Fault> {
    let tasks = tasks(dirs);
    if tasks.is_empty() {
        return Err(refused("No routines configured"));
    }
    timeout(
        Duration::from_secs(210),
        run(api, dirs, options, &tasks, Duration::from_secs(30)),
    )
    .await
    .unwrap_or_else(|_| Err(unknown()))
}

async fn run(
    api: &str,
    dirs: &[PathBuf],
    options: &Value,
    tasks: &[Task],
    delay: Duration,
) -> Result<Value, Fault> {
    let old = options["sourceSessionId"]
        .as_str()
        .filter(|s| web_id(s))
        .ok_or_else(|| refused("Expected sourceSessionId"))?;
    let prompt = options["prompt"]
        .as_str()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| refused("Expected a task prompt"))?;
    for dir in dirs {
        let Ok((owner, row)) = bounded(async {
            let owner = web(api, dir).await?;
            let row = owner.get(old).await?;
            Ok((owner, row))
        })
        .await
        else {
            continue;
        };
        if row["connection_status"] == "connected" {
            return Err(refused("Source session is running"));
        }
        let (index, missing) =
            select(tasks, dir, &row).ok_or_else(|| refused("No matching routine"))?;
        let mut nonce = [0u8; 16];
        tokio::fs::File::open("/dev/urandom")
            .await
            .map_err(|_| refused("Cannot generate marker"))?
            .read_exact(&mut nonce)
            .await
            .map_err(|_| refused("Cannot generate marker"))?;
        let marker = format!("[herder-create:{:032x}]", u128::from_le_bytes(nonce));
        let text = payload(&marker, &missing, prompt)?;
        let start = chrono::Utc::now().timestamp();
        let id = if let Some(id) = fire(&owner, &tasks[index], &text).await? {
            id
        } else {
            let scan = || bounded(find(&owner, start, &marker));
            if let Some(id) = scan().await.map_err(|_| unknown())? {
                id
            } else {
                tokio::time::sleep(delay).await;
                scan()
                    .await
                    .map_err(|_| unknown())?
                    .ok_or_else(|| refused("Creation marker absent in two complete scans"))?
            }
        };
        return Ok(json!({"id":id,"hostId":"claude-web","missingRepositories":missing}));
    }
    Err(refused(
        "No configured profile could read the source session",
    ))
}
