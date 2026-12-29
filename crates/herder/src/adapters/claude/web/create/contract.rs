use super::*;
use sha2::{Digest, Sha256};

pub(super) fn args(model: &str) -> [&str; 6] {
    ["-p", "--cloud", "--output-format", "json", "--model", model]
}

#[derive(Debug, PartialEq)]
pub(super) enum Receipt {
    Created(String, bool),
    Refused,
    Unknown,
}

pub(super) fn receipt(out: &[u8], err: &[u8]) -> Receipt {
    let value: Value = serde_json::from_slice(out).unwrap_or_default();
    if value["ok"] != false
        && let Some(id) = value["session_id"].as_str().filter(|s| web_id(s))
    {
        let skipped = !matches!(&value["not_applied"], Value::Null | Value::Bool(false))
            && value["not_applied"] != json!([])
            && value["not_applied"] != json!({})
            && value["not_applied"] != "";
        return Receipt::Created(id.into(), skipped);
    }
    for bytes in [out, err] {
        let text = String::from_utf8_lossy(bytes);
        if text.contains("With --print, --cloud sends the prompt to an existing cloud session")
            || text.contains("claude -p --cloud needs a task:")
        {
            return Receipt::Refused;
        }
    }
    Receipt::Unknown
}

pub(super) fn marker(opts: &Value) -> Option<String> {
    let topic = opts["topic"].as_str().filter(|s| !s.is_empty())?;
    let letters = opts["letters"].as_array()?;
    if letters.is_empty() || !letters.iter().all(Value::is_u64) {
        return None;
    }
    let key = json!([topic, letters]).to_string();
    let hash: String = Sha256::digest(key.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Some(format!("[handover {hash}]"))
}

pub(super) fn repository(url: &str) -> Option<String> {
    let name = url
        .strip_prefix("https://github.com/")
        .or_else(|| url.strip_prefix("git@github.com:"))?;
    let name = name.strip_suffix(".git").unwrap_or(name);
    let (owner, repo) = name.split_once('/')?;
    [owner, repo]
        .iter()
        .all(|s| {
            !s.is_empty()
                && !matches!(*s, "." | "..")
                && s.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
        })
        .then(|| name.to_owned())
}

pub(super) fn source<'a>(
    row: &'a Value,
    folders: &'a Value,
) -> Option<(&'a str, &'a Path, String)> {
    let context = &row["session_context"];
    let [src] = context["sources"].as_array()?.as_slice() else {
        return None;
    };
    let repo = repository(src["url"].as_str()?)?;
    let folder = Path::new(folders[&repo].as_str()?);
    let model = row["configured_model"]
        .as_str()
        .or_else(|| context["model"].as_str())?;
    (folder.is_absolute()
        && !model.is_empty()
        && !model.starts_with('-')
        && model
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-:".contains(&c)))
    .then_some((model, folder, repo))
}

pub(super) fn has_marker(event: &Value, marker: &str) -> bool {
    let p = &event["payload"];
    let content = &p["message"]["content"];
    let text = content.as_str().or_else(|| content[0]["text"].as_str());
    p["type"] == "user" && text.and_then(|s| s.lines().next()) == Some(marker)
}

#[test]
fn contract() {
    assert_eq!(
        args("m"),
        ["-p", "--cloud", "--output-format", "json", "--model", "m"]
    );
    assert_eq!(
        receipt(
            br#"{"ok":true,"session_id":"session_A","not_applied":["model"]}"#,
            b""
        ),
        Receipt::Created("session_A".into(), true)
    );
    assert_eq!(receipt(b"broken", b""), Receipt::Unknown);
    assert_eq!(
        receipt(
            b"",
            b"With --print, --cloud sends the prompt to an existing cloud session"
        ),
        Receipt::Refused
    );
    let opts = json!({"topic":"t","letters":[1,2]});
    let key = marker(&opts).unwrap();
    assert_eq!(marker(&opts).unwrap(), key);
    assert!(has_marker(
        &json!({"payload":{"type":"user","message":{"content":[{"text":key}]}}}),
        &key
    ));
    assert!(!has_marker(
        &json!({"payload":{"type":"assistant","message":{"content":key}}}),
        &key
    ));
    assert_eq!(repository("git@github.com:a/b.git").as_deref(), Some("a/b"));
    assert!(repository("https://other/a/b").is_none());
    let src = json!({"url":"https://github.com/a/b"});
    for (sources, valid) in [
        (json!([]), false),
        (json!([src]), true),
        (json!([src, src]), false),
    ] {
        let row = json!({"session_context":{"sources":sources,"model":"m"}});
        assert_eq!(source(&row, &json!({"a/b":"/checkout"})).is_some(), valid);
    }
}
