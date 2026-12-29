//! The tasks of a ChatGPT Dot (the "Activity" of its Summary panel): the threads of its room. A task is named
//! `<prefix>~TaskTopic_<32 hex>` (the prefix is not the Dot's), has no page of its own, and opens beside the room with a
//! transcript and a composer of its own. In herder it is the session `dottask_<32 hex>`, a child of its Dot.
//!
//! Every function here is pure: it decides over what the page loaded or shows (`native/dots_page.rs`, `dotTasks`).
use super::{NormalizedMessage, Role, dots};
use serde::{Deserialize, Serialize};
use serde_json::Value;

const SESSION: &str = "dottask_";
const TOPIC: &str = "~TaskTopic_";
const REPLY: &str = "dotreply_";

#[test]
fn reply_ids_require_a_complete_root() {
    let a = "a".repeat(32);
    let root = format!("{a}~{a}~CalpicoMessage~Sentinel_{a}");
    for (value, valid) in [(&root[..], true), (&root[1..], false), (&root[..root.len()-1], false), ("../x", false)] {
        assert_eq!(session_id(value).is_some_and(|id| is_session(&id)), valid);
    }
}

pub fn reply_id(root: &str) -> Option<String> {
    let (room, rest) = root.split_once('~')?;
    let (part, suffix) = rest.split_once("~CalpicoMessage~Sentinel_")?;
    [room, part, suffix].iter().all(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .then(|| format!("{REPLY}{suffix}"))
}

/// A task as the page listed it last.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Task {
    /// The session id of its Dot.
    pub dot: String,
    /// The site's own id of the task.
    pub topic: String,
    /// `in_progress`, `needs_attention`, `complete`, as the site says it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// The herder session id of a task, `None` for anything that is not one.
pub fn session_id(topic: &str) -> Option<String> {
    if let Some(id) = reply_id(topic) { return Some(id); }
    let (prefix, id) = topic.split_once(TOPIC)?;
    let hex = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b) || b == b'-');
    (hex(prefix) && prefix.len() <= 64 && hex(id) && id.len() == 32).then(|| format!("{SESSION}{id}"))
}

pub fn is_session(id: &str) -> bool {
    id.strip_prefix(SESSION).or_else(|| id.strip_prefix(REPLY)).is_some_and(|id| id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit()))
}

/// What names a task to the page side: its Dot and its own id in one word (never a session id, never stored).
pub fn place(task: &Task) -> String {
    format!("{}#{}", task.dot, task.topic)
}

/// The Dot session and the task a [`place`] names, `None` for every other remote.
pub fn placed(remote: &str) -> Option<(&str, &str)> {
    let (dot, topic) = remote.split_once('#')?;
    (dots::is_session(dot) && session_id(topic).is_some()).then_some((dot, topic))
}

/// The page of a task: its Dot's, told apart by the fragment (the site has no address for a task).
pub fn path(task: &Task) -> String {
    format!("{}#{}", dots::path(&task.dot), task.topic)
}

fn text(value: &Value) -> Option<String> {
    value.as_str().map(str::trim).filter(|text| !text.is_empty()).map(str::to_owned)
}

/// The tasks the panel of `dot` listed: session id, title, last activity (RFC 3339) and the task. Unknown rows are left out.
pub fn listed(dot: &str, answer: &Value) -> Vec<(String, Option<String>, Value, Task)> {
    let rows = answer["tasks"].as_array().map(Vec::as_slice).unwrap_or_default();
    rows.iter()
        .filter_map(|row| {
            let topic = row["id"].as_str()?;
            let task = Task { dot: dot.to_owned(), topic: topic.to_owned(), status: text(&row["status"]), description: text(&row["description"]) };
            Some((session_id(topic)?, text(&row["title"]), row["last_activity_at"].clone(), task))
        })
        .collect()
}

/// Display evidence only, not a room admission or turn status.
pub fn display_activity(answer: &Value) -> crate::adapters::browser::BrowserActivity {
    use crate::adapters::browser::BrowserActivity::{Busy, Idle, Unknown};
    let Some(rows) = answer["tasks"].as_array() else { return Unknown; };
    let valid = |row: &Value| row["id"].as_str().and_then(session_id).is_some();
    if rows.iter().any(|row| valid(row) && row["status"] == "in_progress") { return Busy; }
    if answer["tasksComplete"] == true && rows.iter().all(|row| valid(row)
        && matches!(row["status"].as_str(), Some("complete" | "needs_attention"))) { Idle } else { Unknown }
}

/// The transcript of an opened task, oldest first, and whether the site has more before it: what the page loaded for it, or
/// the rows it shows when it did not load them again. `None` when the task was not opened.
pub fn transcript(answer: &Value) -> Option<(Vec<NormalizedMessage>, bool)> {
    let task = answer["task"].as_object()?;
    let Some(rows) = task.get("messages").and_then(Value::as_array) else {
        return Some((dots::rendered(task.get("rows")?), true));
    };
    let mut messages: Vec<_> = rows
        .iter()
        .filter_map(|row| {
            Some(NormalizedMessage { question: None,
                id: text(&row["id"])?,
                role: if row["speaker"] == "dot" { Role::Assistant } else { Role::User },
                text: text(&row["text"])?,
                attachments: Vec::new(),
                create_time: row["at"].as_f64(),
                model: None,
                phase: None,
                completion_status: None,
                end_turn: None, tools: None, effort: None,
            })
        })
        .collect();
    messages.sort_by(|a, b| a.create_time.partial_cmp(&b.create_time).unwrap_or(std::cmp::Ordering::Equal));
    Some((messages, task.get("more").is_some_and(|more| more == true)))
}

/// What the list alone says about a task: the answer while its transcript cannot be looked at.
pub fn card(id: &str, title: Option<&str>, at_ms: Option<i64>, task: &Task) -> NormalizedMessage {
    let status = task.status.as_deref().map(|status| format!("[{status}]"));
    let text = [title, status.as_deref(), task.description.as_deref()].into_iter().flatten().collect::<Vec<_>>().join("\n");
    NormalizedMessage { question: None,
        id: format!("{id}-card-{}", at_ms.unwrap_or_default()),
        role: Role::Assistant,
        text,
        attachments: Vec::new(),
        create_time: at_ms.map(|at| at as f64 / 1000.0),
        model: None,
        phase: None,
        completion_status: None,
        end_turn: None, tools: None, effort: None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const ID: &str = "3bc9d838e64c8196b5d6010afdf108f9";

    fn dot() -> String {
        format!("dot_{}_{}", "a".repeat(64), "b".repeat(32))
    }

    fn topic() -> String {
        format!("{}~TaskTopic_{ID}", "c".repeat(64))
    }

    fn task() -> Task {
        Task { dot: dot(), topic: topic(), status: Some("in_progress".into()), description: Some("Идёт".into()) }
    }

    #[test]
    fn display_activity_requires_exact_tasks_and_explicit_complete_idle() {
        use crate::adapters::browser::BrowserActivity::{Busy, Idle, Unknown};
        let row = |status: &str| json!({"id":topic(),"status":status});
        for (answer, expected) in [
            (json!({"tasks":[row("in_progress")],"tasksComplete":false}), Busy),
            (json!({"tasks":[row("complete")],"tasksComplete":true}), Idle),
            (json!({"tasks":[],"tasksComplete":true}), Idle),
            (json!({"tasks":[row("needs_attention")],"tasksComplete":true}), Idle),
            (json!({"tasks":[row("complete")],"tasksComplete":false}), Unknown),
            (json!({"tasks":[row("complete")]}), Unknown),
            (json!({"tasks":null,"tasksComplete":true}), Unknown),
            (json!({"tasks":[row("future")],"tasksComplete":true}), Unknown),
            (json!({"tasks":[{"id":"bad","status":"in_progress"}],"tasksComplete":true}), Unknown),
        ] { assert_eq!(display_activity(&answer),expected); }
    }

    #[test]
    fn table_which_ids_name_a_task() {
        for (id, expected) in [
            (topic(), Some(format!("dottask_{ID}"))),
            (format!("11111111-2222-4333-8444-555555555555~TaskTopic_{ID}"), Some(format!("dottask_{ID}"))),
            (format!("{}~TaskTopic_{}", "c".repeat(64), &ID[1..]), None),
            (format!("{}~TaskItem_{ID}", "c".repeat(64)), None),
            (format!("../x~TaskTopic_{ID}"), None),
            (format!("~TaskTopic_{ID}"), None),
            (dot(), None),
        ] {
            let session = session_id(&id);
            assert_eq!(session, expected, "{id}");
            assert!(session.is_none_or(|session| is_session(&session) && !dots::is_session(&session)));
        }
        assert!(!is_session(&dot()) && !is_session("dottask_x"));
    }

    #[test]
    fn a_place_names_the_dot_and_the_task_and_nothing_else_does() {
        assert_eq!(placed(&place(&task())), Some((dot().as_str(), topic().as_str())));
        for other in [dot(), format!("{}#x", dot()), format!("chat#{}", topic())] {
            assert_eq!(placed(&other), None, "{other}");
        }
        assert_eq!(path(&task()), format!("/dots/{}~{}#{}", "a".repeat(64), "b".repeat(32), topic()));
    }

    #[test]
    fn listed_rows_become_tasks_of_the_dot() {
        let answer = json!({"tasks": [
            {"id": topic(), "title": " Сбой ", "description": "Идёт", "status": "in_progress", "last_activity_at": "2026-12-24T21:34:09Z"},
            {"id": "bad"}, 7,
        ]});
        assert_eq!(listed(&dot(), &answer), [(format!("dottask_{ID}"), Some("Сбой".to_owned()), json!("2026-12-24T21:34:09Z"), task())]);
        assert!(listed(&dot(), &json!({"tasks": null})).is_empty());
    }

    #[test]
    fn table_a_transcript_is_what_the_page_loaded_or_shows() {
        let told = |answer: Value| transcript(&answer).map(|(rows, more)| (rows.into_iter().map(|row| (row.id, row.role, row.text)).collect::<Vec<_>>(), more));
        // The site answers newest first.
        let loaded = json!([{"id": "2", "at": 2.5, "speaker": "dot", "text": "ответ"}, {"id": "1", "at": 1.5, "speaker": "owner", "text": "вопрос"}, {"id": "0", "at": 0.5, "speaker": "dot", "text": null}]);
        let rows = vec![("1".to_owned(), Role::User, "вопрос".to_owned()), ("2".to_owned(), Role::Assistant, "ответ".to_owned())];
        assert_eq!(told(json!({"task": {"messages": loaded, "more": true}})), Some((rows.clone(), true)));
        assert_eq!(told(json!({"task": {"rows": [{"id": "1", "own": true, "text": "вопрос"}, {"id": "2", "own": false, "text": "ответ"}]}})), Some((rows, true)));
        assert_eq!(told(json!({"task": {"messages": []}})), Some((vec![], false)));
        assert_eq!(told(json!({"tasks": [], "task": null})), None);
    }

    #[test]
    fn a_card_tells_what_the_list_said() {
        let row = card("dottask_1", Some("Сбой"), Some(1_500), &task());
        assert_eq!((row.id.as_str(), row.text.as_str(), row.create_time), ("dottask_1-card-1500", "Сбой\n[in_progress]\nИдёт", Some(1.5)));
    }
}
