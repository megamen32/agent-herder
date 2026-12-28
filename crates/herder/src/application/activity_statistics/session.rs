//! One session as the statistics see it, and how a tool call names the files it wrote. All pure.
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{collections::BTreeSet, path::Component, path::Path, sync::LazyLock};

/// A finished tool call; `paths` are the files it wrote.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Event {
    #[serde(rename = "t")]
    pub at_ms: i64,
    #[serde(rename = "p", default, skip_serializing_if = "Vec::is_empty")]
    pub paths: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Session {
    pub first_ms: Option<i64>,
    pub last_ms: Option<i64>,
    pub tokens: Option<u64>,
    pub model: Option<String>,
    pub events: Vec<Event>,
}

impl Session {
    pub fn seen_at(&mut self, at_ms: i64) {
        self.first_ms = Some(self.first_ms.map_or(at_ms, |first| first.min(at_ms)));
        self.last_ms = Some(self.last_ms.map_or(at_ms, |last| last.max(at_ms)));
    }
}

static PATCHED: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?m)^\*\*\* (?:Add|Update|Delete) File:[ \t]*(.+?)[ \t\r]*$").expect("patch header"));

/// The files a tool call writes: the headers of a patch anywhere in its input, or the path arguments
/// of a tool named for writing.
pub(super) fn written(tool: &str, input: &Value, cwd: &str) -> Vec<String> {
    let mut texts = Vec::new();
    strings(input, &mut texts);
    let mut paths = BTreeSet::new();
    for text in texts.iter().filter(|text| text.contains(" File:")) {
        // A patch inside a script is a string literal: its line ends are written as `\n`.
        let text = text.replace("\\n", "\n");
        for header in PATCHED.captures_iter(&text) {
            paths.insert(absolute(header[1].trim_matches(['"', '\'', '`']), cwd));
        }
    }
    let tool = tool.to_ascii_lowercase();
    if paths.is_empty() && ["edit", "write", "patch", "replace", "create"].iter().any(|verb| tool.contains(verb)) {
        let mut named = Vec::new();
        path_arguments(input, &mut named);
        paths.extend(named.into_iter().map(|path| absolute(path, cwd)));
    }
    paths.into_iter().collect()
}

fn strings<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::String(text) => out.push(text),
        Value::Array(items) => items.iter().for_each(|item| strings(item, out)),
        Value::Object(fields) => fields.values().for_each(|item| strings(item, out)),
        _ => {}
    }
}

fn path_arguments<'a>(value: &'a Value, out: &mut Vec<&'a str>) {
    match value {
        Value::Array(items) => items.iter().for_each(|item| path_arguments(item, out)),
        Value::Object(fields) => {
            for (key, item) in fields {
                let key = key.to_ascii_lowercase();
                match item {
                    Value::String(path) if ["file", "path", "target"].iter().any(|word| key.contains(word)) => {
                        // `file_text` and the like carry the content, not a name.
                        if !path.is_empty() && path.len() < 4096 && !path.contains('\n') {
                            out.push(path);
                        }
                    }
                    _ => path_arguments(item, out),
                }
            }
        }
        _ => {}
    }
}

/// One spelling for one file: `./a`, `a` and `/repo/a` are the same in `/repo`.
fn absolute(path: &str, cwd: &str) -> String {
    let joined = Path::new(cwd.strip_prefix("file://").unwrap_or(cwd)).join(path);
    let mut parts: Vec<&str> = Vec::new();
    for part in joined.components() {
        match part {
            Component::ParentDir if parts.last().is_some_and(|last| *last != "..") => {
                parts.pop();
            }
            Component::ParentDir if !joined.is_absolute() => parts.push(".."),
            Component::Normal(name) => parts.push(name.to_str().unwrap_or_default()),
            _ => {}
        }
    }
    format!("{}{}", if joined.is_absolute() { "/" } else { "" }, parts.join("/"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn written_files_of_a_call() {
        let patch = "*** Begin Patch\n*** Update File: src/a.rs\n@@\n*** Add File: /repo/b.rs\n*** End Patch";
        for (tool, input, expected) in [
            ("patch", json!({"patchText": patch}), vec!["/repo/b.rs", "/repo/src/a.rs"]),
            // Codex runs tools from a script: the patch is a literal inside it.
            ("exec", json!("tools.apply_patch(\"*** Begin Patch\\n*** Update File: ./src/a.rs\\n@@\\n\")"), vec!["/repo/src/a.rs"]),
            ("Edit", json!({"file_path": "/repo/x/../a.rs", "new_string": "/not/a/path"}), vec!["/repo/a.rs"]),
            ("Write", json!({"path": "a.rs", "file_text": "one\ntwo"}), vec!["/repo/a.rs"]),
            ("read", json!({"path": "/repo/a.rs"}), vec![]),
            ("TodoWrite", json!({"todos": [{"content": "x"}]}), vec![]),
        ] {
            assert_eq!(written(tool, &input, "file:///repo"), expected, "{tool} {input}");
        }
    }
}
