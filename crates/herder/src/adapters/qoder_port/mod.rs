#[cfg(test)]
mod tests;
// Qoder's partial AHAP profile. The existing runtime remains the default.
use serde_json::{Value, json};

pub fn valid_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
}

pub fn stop_owned(owned: bool, id: &str) -> Option<String> {
    (!owned).then(|| format!("No owned Qoder process found for session '{id}'"))
}

pub fn resume_args(prefix: &[String], id: &str, message: &str, model: Option<&str>) -> Vec<String> {
    let mut args = prefix.to_vec();
    args.extend(["-p", message, "--resume", id, "--output-format", "json"].map(str::to_owned));
    if let Some(model) = model.filter(|m| !m.is_empty()) {
        args.extend(["--model".to_owned(), model.to_owned()]);
    }
    args
}

pub fn models(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for line in raw.lines().map(str::trim) {
        if line
            .chars()
            .next()
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            && line
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_./:+@-".contains(c))
            && !line.eq_ignore_ascii_case("model")
            && !line.eq_ignore_ascii_case("models")
            && !out.iter().any(|v| v == line)
        {
            out.push(line.to_owned());
        }
    }
    out
}

pub fn project_session(
    id: &str,
    text: &str,
    cwd: &str,
    mtime: &str,
    host: &str,
    running: bool,
) -> Value {
    let mut title = "Untitled Qoder session".to_owned();
    let mut cwd = cwd.to_owned();
    let mut activity = mtime.to_owned();
    let mut model = None;
    let mut count = 0;
    let mut human = String::new();
    let mut assistant = String::new();
    for row in text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        let msg = &row["message"];
        let role = msg["role"]
            .as_str()
            .or_else(|| row["type"].as_str())
            .unwrap_or("");
        let content = match &msg["content"] {
            Value::String(s) => s.clone(),
            Value::Array(parts) => parts
                .iter()
                .filter(|p| p["type"] == "text")
                .filter_map(|p| p["text"].as_str())
                .collect::<Vec<_>>()
                .join(" ")
                .trim()
                .to_owned(),
            _ => String::new(),
        };
        if role == "user" || row["type"] == "user" {
            count += 1;
            if !content.is_empty() {
                if title == "Untitled Qoder session" {
                    title = content.chars().take(120).collect();
                }
                human = content;
            }
        } else if role == "assistant" || row["type"] == "assistant" {
            count += 1;
            if !content.is_empty() {
                assistant = content;
            }
        }
        if let Some(s) = row["cwd"].as_str() {
            cwd = s.to_owned();
        }
        if let Some(s) = msg["model"].as_str().or_else(|| row["model"].as_str()) {
            model = Some(s.to_owned());
        }
        if let Some(s) = row["timestamp"].as_str() {
            activity = s.to_owned();
        }
    }
    let last: String = if assistant.is_empty() {
        human
    } else {
        assistant
    }
    .chars()
    .take(300)
    .collect();
    let mut result = json!({"id":id,"harness":"qoder","status":if running {"running"} else {"stopped"},"title":title,"cwd":cwd,"hostId":host,"lastActivity":activity,"needsPermission":false,"messageCount":count});
    if let Some(model) = model {
        result["model"] = model.into();
    }
    if !last.is_empty() {
        result["lastMessage"] = last.into();
    }
    result
}

pub mod runtime;
