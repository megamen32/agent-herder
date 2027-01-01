//! Pure facts of the session inspector: what the transcript proves the agent
//! did last, which file paths its tool calls named, and who its children are.
//! Missing evidence stays missing. No I/O happens here.
use regex::Regex;
use serde_json::{Map, Value, json};
use std::{collections::HashSet, sync::LazyLock};

const HISTORY_SOURCE: &str = "herder-session-messages";
const PATH_ROOTS: [&str; 7] = [
    "src/",
    "test/",
    "tests/",
    "app/",
    "lib/",
    "packages/",
    "integrations/",
];

static ERROR_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(error|failed|failure)\b").unwrap());
static GIT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(git|commit|checkout|merge|branch|diff)\b").unwrap());
static TEST_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(test|vitest|jest|pytest|npm run build|tsc|lint)\b").unwrap());
static RUNTIME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"\b(deploy|systemctl|restart|curl|docker|nginx)\b").unwrap());
static FILES_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\b(apply_patch|write|edit|create|delete|mkdir|mv|cp|tee|sed -i)\b").unwrap()
});

/// A tool call or result the inspector classified, with the paths it names.
#[derive(Debug, PartialEq)]
pub(super) struct Event {
    pub kind: &'static str,
    pub tool: String,
    pub at: Option<String>,
    pub paths: Vec<String>,
}

/// Whether a JSON value carries something: absent, false and empty text do not.
fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::String(text) => !text.is_empty(),
        _ => true,
    }
}

/// The command a tool call carried, or the text of the part when it carried none.
pub(super) fn tool_command(part: &Value) -> String {
    let input = &part["input"];
    let fallback = || {
        [&part["text"], &part["output"]]
            .into_iter()
            .find_map(|v| v.as_str().filter(|s| !s.is_empty()))
            .unwrap_or("")
            .to_owned()
    };
    match input {
        Value::String(text) => text.clone(),
        Value::Object(map) => {
            command_key(map).unwrap_or_else(|| Value::Object(map.clone()).to_string())
        }
        Value::Array(_) => input.to_string(),
        _ => fallback(),
    }
}

fn command_key(map: &Map<String, Value>) -> Option<String> {
    ["command", "cmd", "script", "query", "input"]
        .iter()
        .find_map(|key| map.get(*key).and_then(Value::as_str))
        .map(str::to_owned)
}

fn is_path_token(token: &str) -> bool {
    let rooted = token.starts_with("./")
        || token.starts_with('/')
        || token.starts_with("~/")
        || PATH_ROOTS.iter().any(|root| token.starts_with(root));
    rooted && has_extension(token)
}

/// A file name ends in a dot and a short extension, and the extension holds no slash.
fn has_extension(token: &str) -> bool {
    token.rsplit_once('.').is_some_and(|(stem, ext)| {
        !stem.is_empty()
            && !ext.is_empty()
            && ext
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    })
}

/// File paths a command names, in first-seen order, without shell noise.
/// Tokens are split on whitespace and quotes, so it is a token scan, not a
/// full shell parse.
pub(super) fn command_paths(command: &str) -> Vec<String> {
    let mut found: Vec<String> = Vec::new();
    for raw in command.split(|c: char| c.is_whitespace() || c == '"' || c == '\'') {
        let token = raw.trim_end_matches([',', ';', ':', ')']);
        if is_path_token(token) && !found.iter().any(|known| known == token) {
            found.push(token.to_owned());
        }
    }
    found
}

/// The kind of work a tool call did, decided by its name, its command and paths.
pub(super) fn tool_kind(part: &Value, command: &str, paths: &[String]) -> Option<&'static str> {
    let lower = format!(
        "{} {}",
        part["name"].as_str().unwrap_or(""),
        command.to_lowercase()
    );
    if truthy(&part["error"]) || ERROR_RE.is_match(&lower) {
        Some("error")
    } else if GIT_RE.is_match(&lower) {
        Some("git")
    } else if TEST_RE.is_match(&lower) {
        Some("test")
    } else if RUNTIME_RE.is_match(&lower) {
        Some("runtime")
    } else if !paths.is_empty() || FILES_RE.is_match(&lower) {
        Some("files")
    } else {
        None
    }
}

/// The owner's words for a kind of work.
pub(super) fn operation_label(kind: &str) -> &'static str {
    match kind {
        "files" => "Работа с файлами",
        "git" => "Работа с git",
        "test" => "Проверки",
        "runtime" => "Запуск и сервисы",
        "error" => "Ошибка инструмента",
        _ => "Действие агента",
    }
}

/// Classified tool events of the transcript, oldest first.
pub(super) fn events(messages: &[Value]) -> Vec<Event> {
    messages
        .iter()
        .flat_map(|message| {
            let at = message["timestamp"]
                .as_str()
                .or(message["createdAt"].as_str())
                .map(str::to_owned);
            message["parts"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|part| matches!(part["type"].as_str(), Some("tool_call" | "tool_result")))
                .filter_map(move |part| {
                    let command = tool_command(part);
                    let paths = command_paths(&command);
                    let kind = tool_kind(part, &command, &paths)?;
                    let tool = part["name"]
                        .as_str()
                        .or(part["type"].as_str())
                        .unwrap_or("")
                        .to_owned();
                    Some(Event {
                        kind,
                        tool,
                        at: at.clone(),
                        paths,
                    })
                })
        })
        .collect()
}

/// File references only: a token scan cannot establish that a write succeeded.
fn file_facts(events: &[Event]) -> Vec<Value> {
    let mut seen = HashSet::new();
    events
        .iter()
        .filter(|event| event.kind == "files")
        .flat_map(|event| event.paths.iter().map(move |path| (path, event)))
        .filter(|(path, event)| seen.insert(((*path).clone(), event.at.clone())))
        .map(|(path, event)| {
            let mut row = json!({"path": path, "operation": "Упоминание файла"});
            if let Some(at) = &event.at {
                row["at"] = json!(at);
            }
            row
        })
        .collect()
}

fn last_action(events: &[Event]) -> Value {
    match events.last() {
        None => Value::Null,
        Some(event) => {
            let mut row = json!({"label": operation_label(event.kind), "tool": event.tool});
            if let Some(at) = &event.at {
                row["at"] = json!(at);
            }
            row
        }
    }
}

/// One child session as the owner reads it. A session without a real title
/// says so instead of inventing one.
pub(super) fn child_item(child: &Value) -> Value {
    let title = child["title"].as_str().unwrap_or("").trim();
    let (name, named) = if title.is_empty() || title.eq_ignore_ascii_case("untitled session") {
        ("название не сохранилось", false)
    } else {
        (title, true)
    };
    let mut item = json!({
        "id": child["id"],
        "name": name,
        "named": named,
        "status": child["status"].as_str().unwrap_or("unknown"),
    });
    if let Some(role) = child["meta"]["agentRole"].as_str() {
        item["role"] = json!(role);
    }
    item
}

/// The body of `GET /api/sessions/{harness}/{id}/inspect` (SessionInspectFacts).
pub(super) fn inspect_facts(
    session: &Value,
    messages: &[Value],
    children: &[Value],
    worktree_files: &[String],
    complete: bool,
) -> Value {
    let events = events(messages);
    let items: Vec<Value> = children.iter().map(child_item).collect();
    let mut model = json!({});
    if let Some(native) = session["model"].as_str() {
        model["native"] = json!(native);
    }
    json!({
        "identity": {"sessionId":session["id"],"harness":session["harness"],"hostId":session["hostId"]},
        "model": model,
        "lastAction": last_action(&events),
        "files": file_facts(&events),
        "worktreeFiles": worktree_files,
        "subagents": {"count": items.len(), "items": items},
        "history": {"source": HISTORY_SOURCE, "complete": complete},
    })
}

/// Whether the working directory can be asked about, by git, at all.
pub(super) fn probe_worktree(cwd: &str) -> bool {
    cwd.starts_with('/')
}

/// Parses `git status --porcelain=v1 -z --no-renames` output of the working
/// directory into paths relative to it. `prefix` is that directory relative to
/// the repository root (empty at the root). Paths outside it are dropped.
pub(super) fn worktree_paths(porcelain: &str, prefix: &str) -> Vec<String> {
    let prefix = prefix.trim_end_matches('/');
    porcelain
        .split('\0')
        .filter(|entry| entry.len() > 3)
        .filter_map(|entry| {
            let path = &entry[3..];
            if prefix.is_empty() {
                Some(path.to_owned())
            } else {
                path.strip_prefix(prefix)
                    .and_then(|rest| rest.strip_prefix('/'))
                    .map(str::to_owned)
            }
        })
        .filter(|path| !path.is_empty())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_is_read_from_the_input_shape() {
        let cases = [
            (json!({"input": "ls -la"}), "ls -la"),
            (json!({"input": {"command": "cat a.rs"}}), "cat a.rs"),
            (json!({"input": {"cmd": "make"}}), "make"),
            (json!({"input": {"path": "x"}}), r#"{"path":"x"}"#),
            (json!({"text": "from text", "output": "o"}), "from text"),
            (json!({"text": "", "output": "from output"}), "from output"),
            (json!({"input": 5, "text": ""}), ""),
        ];
        for (part, expected) in cases {
            assert_eq!(tool_command(&part), expected, "{part}");
        }
    }

    #[test]
    fn paths_are_tokens_that_are_rooted_and_carry_an_extension() {
        let cases = [
            ("cat src/main.rs", vec!["src/main.rs"]),
            ("sed -i 's/a/b/' \"./x/y.ts\";", vec!["./x/y.ts"]),
            ("cp /tmp/a.json ~/b.yaml", vec!["/tmp/a.json", "~/b.yaml"]),
            ("echo ../up.txt readme", vec![]),
            ("ls src/", vec![]),
            ("src/a.rs src/a.rs", vec!["src/a.rs"]),
            ("open /etc/hosts", vec![]),
        ];
        for (command, expected) in cases {
            assert_eq!(command_paths(command), expected, "{command}");
        }
    }

    #[test]
    fn kind_follows_error_then_git_then_test_then_runtime_then_files() {
        let no_paths: Vec<String> = vec![];
        let one = vec!["a.rs".to_owned()];
        let cases: [(Value, &str, &Vec<String>, Option<&str>); 9] = [
            (json!({"error": "boom"}), "ls", &no_paths, Some("error")),
            (
                json!({"name": "shell"}),
                "git status",
                &no_paths,
                Some("git"),
            ),
            (
                json!({"name": "shell"}),
                "cargo test",
                &no_paths,
                Some("test"),
            ),
            (
                json!({"name": "shell"}),
                "curl localhost",
                &no_paths,
                Some("runtime"),
            ),
            (json!({"name": "shell"}), "cat a.rs", &one, Some("files")),
            (json!({"name": "apply_patch"}), "", &no_paths, Some("files")),
            (json!({"name": "shell"}), "ls", &no_paths, None),
            (
                json!({"name": "shell", "error": false}),
                "ls",
                &no_paths,
                None,
            ),
            (
                json!({"name": "build"}),
                "build failed",
                &no_paths,
                Some("error"),
            ),
        ];
        for (part, command, paths, expected) in cases {
            assert_eq!(
                tool_kind(&part, command, paths),
                expected,
                "{part} {command}"
            );
        }
    }

    #[test]
    fn operation_labels_are_in_the_owner_words() {
        assert_eq!(operation_label("files"), "Работа с файлами");
        assert_eq!(operation_label("error"), "Ошибка инструмента");
        assert_eq!(operation_label("other"), "Действие агента");
    }

    #[test]
    fn events_keep_only_classified_tool_parts_in_order() {
        let messages = [
            json!({"timestamp": "t1", "parts": [
                {"type": "text", "text": "hi"},
                {"type": "tool_call", "name": "shell", "input": {"command": "cat src/a.rs"}},
            ]}),
            json!({"createdAt": "t2", "parts": [
                {"type": "tool_result", "name": "shell", "input": {"command": "cargo test"}},
                {"type": "tool_result", "name": "shell", "input": {"command": "ls"}},
            ]}),
        ];
        let found = events(&messages);
        assert_eq!(found.len(), 2);
        assert_eq!(
            found[0],
            Event {
                kind: "files",
                tool: "shell".into(),
                at: Some("t1".into()),
                paths: vec!["src/a.rs".into()]
            }
        );
        assert_eq!(found[1].kind, "test");
        assert_eq!(found[1].at.as_deref(), Some("t2"));
    }

    #[test]
    fn file_facts_are_unique_per_path_and_moment() {
        let event = |at: Option<&str>, paths: &[&str]| Event {
            kind: "files",
            tool: "shell".into(),
            at: at.map(str::to_owned),
            paths: paths.iter().map(|p| (*p).to_owned()).collect(),
        };
        let rows = file_facts(&[
            event(Some("t1"), &["a.rs", "b.rs"]),
            event(Some("t1"), &["a.rs"]),
            event(None, &["a.rs"]),
        ]);
        assert_eq!(rows.len(), 3);
        assert_eq!(
            rows[0],
            json!({"path": "a.rs", "operation": "Упоминание файла", "at": "t1"})
        );
        assert!(rows[2].get("at").is_none());
    }

    #[test]
    fn last_action_is_absent_without_tool_events() {
        assert_eq!(last_action(&[]), Value::Null);
        let event = Event {
            kind: "git",
            tool: "shell".into(),
            at: None,
            paths: vec![],
        };
        assert_eq!(
            last_action(&[event]),
            json!({"label": "Работа с git", "tool": "shell"})
        );
    }

    #[test]
    fn child_names_are_real_titles_or_say_they_are_missing() {
        let cases = [
            (
                json!({"id": "c1", "title": "Ревью", "status": "running"}),
                "Ревью",
                true,
            ),
            (
                json!({"id": "c2", "title": "Untitled Session", "status": "idle"}),
                "название не сохранилось",
                false,
            ),
            (
                json!({"id": "c3", "title": "  ", "status": "idle"}),
                "название не сохранилось",
                false,
            ),
        ];
        for (child, name, named) in cases {
            let item = child_item(&child);
            assert_eq!(item["name"], name, "{child}");
            assert_eq!(item["named"], named, "{child}");
        }
        let with_role = child_item(
            &json!({"id": "c4", "title": "x", "status": "idle", "meta": {"agentRole": "tester"}}),
        );
        assert_eq!(with_role["role"], "tester");
        assert!(child_item(&json!({"id": "c5"})).get("role").is_none());
    }

    #[test]
    fn inspect_body_matches_the_ui_contract() {
        let session = json!({"id": "s1", "model": "gpt-x", "cwd": "/w"});
        let messages = [json!({"timestamp": "t", "parts": [
            {"type": "tool_call", "name": "shell", "input": {"command": "edit src/lib.rs"}},
        ]})];
        let children = [json!({"id": "c1", "title": "Child", "status": "running"})];
        let body = inspect_facts(&session, &messages, &children, &["x.md".into()], true);
        assert_eq!(body["model"], json!({"native": "gpt-x"}));
        assert_eq!(body["lastAction"]["label"], "Работа с файлами");
        assert_eq!(body["files"][0]["path"], "src/lib.rs");
        assert_eq!(body["worktreeFiles"], json!(["x.md"]));
        assert_eq!(body["subagents"]["count"], 1);
        assert_eq!(
            body["history"],
            json!({"source": "herder-session-messages", "complete": true})
        );

        let bare = inspect_facts(&json!({"id": "s2"}), &[], &[], &[], false);
        assert_eq!(bare["model"], json!({}));
        assert_eq!(bare["lastAction"], Value::Null);
        assert_eq!(bare["subagents"], json!({"count": 0, "items": []}));
        assert_eq!(bare["history"]["complete"], false);
    }

    #[test]
    fn worktree_needs_an_absolute_directory() {
        assert!(probe_worktree("/home/u/proj"));
        assert!(!probe_worktree(""));
        assert!(!probe_worktree("relative"));
    }

    #[test]
    fn worktree_paths_are_relative_to_the_session_directory() {
        let porcelain = " M sub/a.rs\0?? sub/new/b.md\0 M other/c.rs\0";
        assert_eq!(worktree_paths(porcelain, "sub/"), vec!["a.rs", "new/b.md"]);
        assert_eq!(
            worktree_paths(porcelain, ""),
            vec!["sub/a.rs", "sub/new/b.md", "other/c.rs"]
        );
        assert_eq!(worktree_paths("", "sub"), Vec::<String>::new());
        assert_eq!(worktree_paths("M  sub\0", "sub"), Vec::<String>::new());
    }
}
