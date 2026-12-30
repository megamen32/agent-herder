//! Pure evidence matching and decisions for a read-only loose-file review.
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Component, Path, PathBuf},
};

#[derive(Debug, Eq, PartialEq)]
pub(super) enum Decision {
    Review(&'static str),
    Keep(&'static str),
}

pub(super) fn decide(
    age_days: u64,
    minimum_age: u64,
    historical: bool,
    referenced: bool,
) -> Decision {
    if referenced {
        Decision::Keep("есть ссылка в недавней сессии или скрипте")
    } else if !historical {
        Decision::Keep("нет подтверждения из старой записи агента")
    } else if age_days < minimum_age {
        Decision::Keep("файл ещё свежий")
    } else {
        Decision::Review(
            "старый файл упомянут в записи агента; недавних ссылок в просмотренных источниках нет",
        )
    }
}

// Do not resolve symlinks or interpret shell programs. Match complete path tokens,
// never a filename substring; an exact JSON string may also contain spaces.
fn path_of(raw: &str, cwd: &Path, home: &Path) -> Option<PathBuf> {
    let path = if let Some(relative) = raw
        .strip_prefix("~/")
        .or_else(|| raw.strip_prefix("$HOME/"))
        .or_else(|| raw.strip_prefix("${HOME}/"))
    {
        home.join(relative)
    } else if raw.starts_with('/') || raw.starts_with("./") {
        cwd.join(raw)
    } else {
        return None;
    };
    // `..` through a symlink would have different lexical and actual meanings.
    path.is_absolute()
        .then_some(path)
        .filter(|p| !p.components().any(|part| part == Component::ParentDir))
}

fn add_paths(
    text: &str,
    cwd: &Path,
    home: &Path,
    candidates: &BTreeMap<PathBuf, u64>,
    found: &mut BTreeSet<PathBuf>,
) {
    let tokens = text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '`' | '<' | '>' | '|' | ';' | '(' | ')' | '[' | ']' | ','
            )
    });
    for spelling in std::iter::once(text).chain(tokens) {
        // Shell assignments such as `out=/tmp/probe.json`. `${HOME}` is kept whole.
        let spelling = spelling.trim_end_matches(':');
        let token = spelling
            .split_once('=')
            .filter(|(left, _)| {
                !left.is_empty() && left.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
            })
            .map_or(spelling, |(_, path)| path);
        if let Some(path) = path_of(token, cwd, home)
            && candidates.contains_key(&path)
        {
            found.insert(path);
        }
    }
}

pub(super) fn script_paths(
    text: &str,
    base: &Path,
    home: &Path,
    candidates: &BTreeMap<PathBuf, u64>,
) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    add_paths(text, base, home, candidates, &mut found);
    // Shell quotes and paths with spaces need no evaluation.
    for quote in ['"', '\''] {
        for part in text.split(quote).skip(1).step_by(2) {
            add_paths(part, base, home, candidates, &mut found);
        }
    }
    found
}

pub(super) fn transcript_paths(
    text: &str,
    home: &Path,
    candidates: &BTreeMap<PathBuf, u64>,
    recent: bool,
) -> BTreeSet<PathBuf> {
    let mut found = BTreeSet::new();
    let mut cwd = home.to_path_buf();
    for row in text
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
    {
        // Claude messages carry cwd; Codex writes it in session_meta/turn_context.
        if let Some(base) = row["cwd"]
            .as_str()
            .or_else(|| {
                matches!(row["type"].as_str(), Some("session_meta" | "turn_context"))
                    .then(|| row["payload"]["cwd"].as_str())
                    .flatten()
            })
            .filter(|base| base.starts_with('/'))
        {
            cwd = PathBuf::from(base);
        }
        let from_agent = match row["type"].as_str() {
            Some("assistant" | "tool_use" | "tool_result") => true,
            Some("response_item") => {
                matches!(
                    row["payload"]["type"].as_str(),
                    Some(
                        "function_call"
                            | "function_call_output"
                            | "custom_tool_call"
                            | "custom_tool_call_output"
                    )
                ) || row["payload"]["role"] == "assistant"
            }
            _ => false,
        };
        if recent || from_agent {
            value_paths(&row, &cwd, home, candidates, &mut found);
        }
        if let Some(files) = row["created_files"].as_array() {
            for name in files.iter().filter_map(Value::as_str) {
                let name = Path::new(name);
                if !name.components().any(|part| part == Component::ParentDir) {
                    let path = cwd.join(name);
                    if candidates.contains_key(&path) {
                        found.insert(path);
                    }
                }
            }
        }
    }
    found
}

pub(super) fn value_paths(
    value: &Value,
    cwd: &Path,
    home: &Path,
    candidates: &BTreeMap<PathBuf, u64>,
    found: &mut BTreeSet<PathBuf>,
) {
    let mut work = vec![value];
    while let Some(value) = work.pop() {
        match value {
            Value::Array(items) => work.extend(items),
            Value::Object(fields) => work.extend(fields.values()),
            Value::String(text) => found.extend(script_paths(text, cwd, home, candidates)),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_unknown_recent_and_referenced_paths_and_reviews_only_the_rest() {
        assert!(matches!(decide(45, 30, true, false), Decision::Review(_)));
        assert!(matches!(decide(45, 30, false, false), Decision::Keep(_)));
        assert!(matches!(decide(45, 30, true, true), Decision::Keep(_)));
        assert!(matches!(decide(29, 30, true, false), Decision::Keep(_)));
    }

    #[test]
    fn matches_complete_script_paths_without_resolving_parent_traversal() {
        let candidates = BTreeMap::from([
            (PathBuf::from("/tmp/a"), 90),
            (PathBuf::from("/home/me/with space"), 90),
        ]);
        let home = Path::new("/home/me");
        assert_eq!(
            script_paths(
                "out=/tmp/abc; cat '/tmp/a' \"${HOME}/with space\"; cat /tmp/fake/../a",
                home,
                home,
                &candidates
            ),
            candidates.into_keys().collect()
        );
        let candidates = BTreeMap::from([(PathBuf::from("/tmp/a"), 90)]);
        assert!(script_paths("cat /tmp/ab /tmp/fake/../a", home, home, &candidates).is_empty());
    }

    #[test]
    fn old_agent_rows_establish_history_but_recent_user_rows_only_protect() {
        let home = Path::new("/home/me");
        let a = PathBuf::from("/tmp/a");
        let b = PathBuf::from("/tmp/b");
        let candidates = BTreeMap::from([(a.clone(), 90), (b.clone(), 90)]);
        let rows = concat!(
            "{\"type\":\"turn_context\",\"payload\":{\"cwd\":\"/tmp\"}}\n",
            "{\"type\":\"response_item\",\"payload\":{\"type\":\"function_call\",\"arguments\":\"{\\\"command\\\":\\\"touch ./a\\\"}\"}}\n",
            "{\"type\":\"user\",\"message\":{\"content\":\"Do not remove /tmp/b\"}}\n"
        );
        assert_eq!(
            transcript_paths(rows, home, &candidates, false),
            BTreeSet::from([a.clone()])
        );
        assert_eq!(
            transcript_paths(rows, home, &candidates, true),
            BTreeSet::from([a, b.clone()])
        );
        assert_eq!(
            transcript_paths(
                r#"{"cwd":"/tmp","created_files":["b"]}"#,
                home,
                &candidates,
                false
            ),
            BTreeSet::from([b])
        );
    }
}
