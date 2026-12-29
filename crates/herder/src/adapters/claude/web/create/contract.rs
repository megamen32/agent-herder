use super::{web_id, Value};

pub(super) fn args(model: &str) -> [&str; 6] {
    ["-p", "--cloud", "--output-format", "json", "--model", model]
}

#[derive(Debug, PartialEq)]
pub(super) enum Receipt {
    Created(String),
    Refused,
    Unknown,
}

pub(super) fn receipt(stdout: &str, stderr: &str) -> Receipt {
    let row = serde_json::from_str::<Value>(stdout).unwrap_or_default();
    if row["ok"] == true
        && let Some(id) = row["session_id"].as_str().filter(|id| web_id(id))
    {
        return Receipt::Created(id.into());
    }
    if [stdout, stderr].iter().any(|s| {
        s.contains("With --print, --cloud sends the prompt to an existing cloud session")
            || s.contains("claude -p --cloud needs a task")
    }) {
        return Receipt::Refused;
    }
    Receipt::Unknown
}

pub(super) fn model(row: &Value) -> Option<&str> {
    [&row["configured_model"], &row["session_context"]["model"]]
        .into_iter()
        .filter_map(Value::as_str)
        .find(|s| !s.trim().is_empty())
}

pub(super) fn repo(url: &str) -> Option<String> {
    #[cfg(test)]
    if url.starts_with("file:///") {
        return Some(url.into());
    }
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
        .all(|part| {
            !matches!(*part, "" | "." | "..")
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
        })
        .then(|| slug.to_ascii_lowercase())
}

pub(super) fn source(row: &Value) -> Option<String> {
    let [one] = row["session_context"]["sources"].as_array()?.as_slice() else {
        return None;
    };
    repo(
        one["url"]
            .as_str()
            .or(one["repository"].as_str())
            .or(one.as_str())?,
    )
}
