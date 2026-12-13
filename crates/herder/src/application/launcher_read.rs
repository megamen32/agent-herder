//! Pure decisions for the legacy supervisor's read path. The caller owns effects.
use serde_json::{Value, json};
#[cfg(test)]
mod tests;

pub fn provider_rows<'a>(old: Option<&'a [Value]>, result: Result<&'a [Value], ()>) -> &'a [Value] {
    result.unwrap_or_else(|_| old.unwrap_or_default())
}

#[derive(Debug, PartialEq, Eq)]
pub enum ListRead {
    None,
    Snapshot,
    SnapshotOrNative,
    List,
}
#[derive(Debug, PartialEq, Eq)]
pub struct DetailPlan {
    pub list: ListRead,
    pub direct_first: bool,
    pub models: bool,
    pub metrics: bool,
    pub enrich: bool,
    pub children: bool,
}
pub fn detail_plan(provider: &str, quick: bool, browser: bool) -> DetailPlan {
    let list = if browser {
        ListRead::None
    } else if quick {
        match provider {
            "minimax-code" => ListRead::None,
            "zcode" => ListRead::Snapshot,
            "codex" => ListRead::SnapshotOrNative,
            _ => ListRead::List,
        }
    } else if provider == "codex" {
        ListRead::List
    } else {
        ListRead::None
    };
    DetailPlan {
        list,
        direct_first: browser || !quick || provider == "zcode" || provider == "minimax-code",
        models: !browser && (!quick || provider != "codex"),
        metrics: !quick && !browser,
        enrich: !quick && !browser,
        children: !quick,
    }
}

#[derive(Debug, PartialEq, Eq)]
pub enum CacheAction {
    WaitForRefresh,
    ServeAndRefresh,
    Serve,
}

pub fn start_refresh(refreshed_at: Option<i64>, in_flight: bool, now: i64, ttl: i64) -> bool {
    !in_flight && refreshed_at.is_none_or(|at| now.saturating_sub(at) >= ttl)
}

pub fn cache_action(refreshed_at: Option<i64>, in_flight: bool, now: i64, ttl: i64) -> CacheAction {
    match refreshed_at {
        None => CacheAction::WaitForRefresh,
        Some(at) if !in_flight && now.saturating_sub(at) >= ttl => CacheAction::ServeAndRefresh,
        Some(_) => CacheAction::Serve,
    }
}

pub fn discover(lazy: bool, lazy_discovery: bool, ready: Option<bool>) -> bool {
    !lazy || lazy_discovery || ready != Some(false)
}

pub fn projection_stale(at: Option<i64>, snapshot_at: i64, now: i64, ttl: i64) -> bool {
    at.is_none_or(|at| at < snapshot_at || now.saturating_sub(at) > ttl)
}

pub fn project(rows: &[Value], places: &[(&str, &str, &str)]) -> Vec<Value> {
    rows.iter()
        .map(|row| {
            let mut result = row.clone();
            if let Some((_, host, cwd)) = places
                .iter()
                .find(|(id, _, _)| row["id"].as_str() == Some(*id))
                && let Some(object) = result.as_object_mut()
            {
                object.insert("hostId".into(), json!(host));
                object.insert("cwd".into(), json!(cwd));
            }
            result
        })
        .collect()
}

pub fn filter<'a>(
    rows: &'a [Value],
    harness: Option<&str>,
    status: Option<&str>,
    cwd: Option<&str>,
) -> Vec<&'a Value> {
    rows.iter()
        .filter(|row| {
            harness
                .filter(|s| !s.is_empty())
                .is_none_or(|s| row["harness"].as_str() == Some(s))
                && status
                    .filter(|s| !s.is_empty())
                    .is_none_or(|s| row["status"].as_str() == Some(s))
                && cwd
                    .filter(|s| !s.is_empty())
                    .is_none_or(|s| row["cwd"].as_str().is_some_and(|c| c.starts_with(s)))
        })
        .collect()
}

fn native_id(row: &Value) -> &str {
    row["meta"]["nativeSessionId"]
        .as_str()
        .or_else(|| row["id"].as_str())
        .unwrap_or("")
}

pub fn child_keys(provider: &str, records: &[Value], native: &[Value], quick: bool) -> Vec<String> {
    if quick {
        return vec![];
    }
    let mut keys = Vec::new();
    for key in records
        .iter()
        .filter_map(|record| {
            let provider = record["provider"].as_str()?;
            let key = record["sessionKey"].as_str()?;
            key.strip_prefix(&format!("{provider}:"))
                .filter(|id| !id.is_empty())
                .map(|_| key.to_owned())
        })
        .chain(
            native
                .iter()
                .map(|child| format!("{provider}:{}", native_id(child))),
        )
    {
        if !keys.contains(&key) {
            keys.push(key);
        }
    }
    keys
}

pub fn select_session<'a>(
    provider: &str,
    id: &str,
    quick: bool,
    browser: bool,
    direct: Option<&'a Value>,
    cached: &'a [Value],
) -> Option<&'a Value> {
    let cached = || {
        cached.iter().find(|s| {
            s["harness"].as_str() == Some(provider)
                && (s["id"].as_str() == Some(id) || native_id(s) == id)
        })
    };
    if browser || (quick && provider == "minimax-code") {
        return direct;
    }
    if quick && provider != "zcode" {
        cached().or(direct)
    } else {
        direct.or_else(cached)
    }
}

pub fn lineage(provider: &str, session: &Value, record: Option<&Value>) -> Value {
    let parent = record
        .and_then(|r| r["parentKey"].as_str())
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            (provider == "codex")
                .then(|| session["meta"]["parentThreadId"].as_str())
                .flatten()
                .filter(|id| *id != native_id(session))
                .map(|id| format!("{provider}:{id}"))
        });
    let role = record.and_then(|r| r["role"].as_str()).or_else(|| {
        parent
            .as_ref()
            .and_then(|_| session["meta"]["agentRole"].as_str())
    });
    let mut result = json!({"kind": if parent.is_some() { "subagent" } else if record.is_some() { "root" } else { "external" }});
    let object = result.as_object_mut().unwrap();
    if let Some(parent) = parent {
        object.insert("parentId".into(), json!(parent));
    }
    if let Some(role) = role {
        object.insert("role".into(), json!(role));
    }
    if let Some(task) = record.and_then(|r| r.get("task")) {
        object.insert("task".into(), task.clone());
    }
    result
}

#[derive(Debug, PartialEq)]
pub struct History {
    pub messages: Vec<Value>,
    pub source: &'static str,
    pub complete: bool,
    pub warning: Option<String>,
}
type Read<'a> = Option<Result<&'a Vec<Value>, &'a str>>;

#[allow(clippy::too_many_arguments)]
pub fn history(
    provider: &str,
    harness: &str,
    id: &str,
    mode: &str,
    limit: usize,
    live: Read<'_>,
    files: Read<'_>,
    transcript: Option<Result<&str, &str>>,
) -> History {
    let mut warnings = Vec::new();
    if mode != "files" {
        match live {
            Some(Ok(messages))
                if !messages.is_empty() || matches!(provider, "opencode" | "chatgpt" | "zai") =>
            {
                let browser = matches!(provider, "chatgpt" | "zai");
                return History {
                    messages: tail(messages, limit),
                    source: if browser {
                        "live-cache"
                    } else if provider == "hermes" {
                        "observed-cli-output"
                    } else {
                        "acp-load"
                    },
                    complete: provider == "opencode" && messages.is_empty(),
                    warning: (browser && messages.is_empty())
                        .then(|| "История загружается в фоне; сохранённой копии пока нет.".into()),
                };
            }
            Some(Err(e)) => warnings.push(format!("ACP history unavailable: {e}")),
            _ => {}
        }
    }
    if mode != "acp"
        && !matches!(
            harness,
            "qoder"
                | "hermes"
                | "zcode"
                | "fast-agent"
                | "chatgpt"
                | "zai"
                | "browser-chat"
                | "minimax-code"
        )
    {
        match files {
            Some(Ok(messages)) if !messages.is_empty() => {
                return History {
                    messages: tail(
                        &messages.iter().map(message_view).collect::<Vec<_>>(),
                        limit,
                    ),
                    source: "session-convert",
                    complete: true,
                    warning: warning(&warnings),
                };
            }
            Some(Err(e)) => warnings.push(format!("Session reader unavailable: {e}")),
            _ => {}
        }
    }
    if mode != "files" {
        match transcript {
            Some(Ok(text)) if !text.is_empty() => {
                return History {
                    messages: vec![
                        json!({"id":format!("{id}:live"),"role":"assistant","text":text,"parts":[{"type":"text","text":text}]}),
                    ],
                    source: "live-cache",
                    complete: false,
                    warning: warning(&warnings),
                };
            }
            Some(Err(e)) => warnings.push(format!("Live transcript unavailable: {e}")),
            _ => {}
        }
    }
    warnings.push(format!(
        "No readable history is available for {provider}:{id}"
    ));
    History {
        messages: vec![],
        source: "unavailable",
        complete: false,
        warning: warning(&warnings),
    }
}

fn warning(warnings: &[String]) -> Option<String> {
    (!warnings.is_empty()).then(|| warnings.join(" "))
}

pub fn message_view(message: &Value) -> Value {
    let parts: Vec<Value> = message["parts"].as_array().into_iter().flatten().map(|part| {
        match part["type"].as_str().unwrap_or("") {
            "image" => json!({"type":"text", "text":"[image]"}),
            "tool_result" => json!({"type":"tool_result", "name":part["name"], "output":part["content"], "error":part["isError"]}),
            _ => part.clone(),
        }
    }).collect();
    let text = parts
        .iter()
        .filter(|p| p["type"] == "text")
        .map(|p| p["text"].as_str().unwrap_or(""))
        .collect::<Vec<_>>()
        .join("\n");
    let tool_only = !parts.is_empty() && parts.iter().all(|p| p["type"] == "tool_result");
    let mut view = json!({"id":message["id"], "role":if tool_only {"tool"} else {message["role"].as_str().unwrap_or("")}, "parts":parts});
    if let Some(ts) = message.get("timestamp") {
        view["timestamp"] = ts.clone();
    }
    if !text.trim().is_empty() {
        view["text"] = json!(text.trim());
    }
    view
}
fn tail(messages: &[Value], limit: usize) -> Vec<Value> {
    let limit = if limit == 0 { 3 } else { limit.min(50) };
    let mut starts = vec![0];
    for (i, message) in messages.iter().enumerate().skip(1) {
        if message["role"] == "user" {
            starts.push(i);
        }
    }
    messages[starts[starts.len().saturating_sub(limit)]..].to_vec()
}
