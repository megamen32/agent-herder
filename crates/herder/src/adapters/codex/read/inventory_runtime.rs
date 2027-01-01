//! Bounded, read-only observation of one configured controller.
use super::CodexReader;
use serde_json::{Value, json};
use std::{
    collections::HashSet,
    time::{Duration, Instant},
};

fn explicit_thread_label(id: &str, t: &Value) -> Value {
    json!({"id":id,"title":t["name"].as_str().or_else(|| t["title"].as_str()),"cwd":t["cwd"].as_str()})
}

#[test]
fn wait_label_never_uses_thread_preview_or_turn_content() {
    let source = json!({"id":"thread","preview":"first user prompt","turns":[{"text":"private"}],"cwd":"/work"});
    assert_eq!(explicit_thread_label("thread",&source),json!({"id":"thread","title":null,"cwd":"/work"}));
    let source = json!({"id":"thread","name":"Real chat","preview":"private"});
    assert_eq!(explicit_thread_label("thread",&source),json!({"id":"thread","title":"Real chat","cwd":null}));
}

impl CodexReader {
    pub fn inventory_thread_metadata(&mut self, id: &str, deadline: Instant) -> Option<Value> {
        self.registered_thread_metadata(id, deadline)
            .map(|(row, _)| row)
    }

    pub fn profile_home(&self) -> &std::path::Path {
        &self.instance.code_home
    }

    pub fn registered_thread_metadata(
        &mut self,
        id: &str,
        deadline: Instant,
    ) -> Option<(Value, Option<std::path::PathBuf>)> {
        let t = self.registered_thread(id, deadline)?;
        Some(Self::registered_row(id, &t))
    }

    /// The actual title, not the ordinary listing's fallback to preview.
    /// The same exact registered thread read excludes turns.
    pub fn registered_thread_label(&mut self, id: &str, deadline: Instant) -> Option<Value> {
        let t = self.registered_thread(id, deadline)?;
        Some(explicit_thread_label(id,&t))
    }

    fn registered_thread(&mut self, id: &str, deadline: Instant) -> Option<Value> {
        let remaining = deadline.checked_duration_since(Instant::now())?;
        let mut result = self.connection.request(
            "thread/read", json!({"threadId":id,"includeTurns":false}), remaining,
        ).ok()?;
        let t = result.get_mut("thread").filter(|t| t["id"].as_str() == Some(id))?;
        Some(t.take())
    }

    pub(super) fn registered_row(id: &str, t: &Value) -> (Value, Option<std::path::PathBuf>) {
        let status = t["status"]
            .as_str()
            .or_else(|| t["status"]["type"].as_str());
        // Same wording as session status (owner_launch.rs): the live runtime
        // state wins over anything a rollout tail can prove.
        let status = match status {
            Some("active")
                if t["status"]["activeFlags"].as_array().is_some_and(|flags| {
                    flags
                        .iter()
                        .any(|v| v == "waitingOnApproval" || v == "waitingOnUserInput")
                }) =>
            {
                Some("needs_input")
            }
            Some("active") => Some("running"),
            Some("idle") => Some("idle"),
            Some("systemError") => Some("failed"),
            // An unloaded thread has no live runtime state: the rollout decides.
            Some("notLoaded") => None,
            other => other,
        };
        let flags = t["status"]["activeFlags"]
            .as_array()
            .map(|flags| flags.iter().filter_map(Value::as_str).collect::<Vec<_>>());
        (
            json!({"id":id,"native_session_id":id,"status":status,"runtime_status":status,"active_flags":flags,
            "cwd":t["cwd"].as_str(),"updated_at_ms":t["updatedAtMs"].as_i64().or_else(||t["updatedAt"].as_i64().and_then(|s|s.checked_mul(1000))),
            "name":t["name"].as_str().or_else(||t["preview"].as_str()).map(|v|v.chars().take(160).collect::<String>()),
            "parentThreadId":t["parentThreadId"], "model":t["model"]}),
            t["path"].as_str().map(std::path::PathBuf::from),
        )
    }

    pub fn inventory_runtime(&mut self, cwd: Option<&str>) -> (Vec<Value>, bool) {
        if self.instance.socket_path.is_none() || self.shared_connection_closed() {
            return (Vec::new(), false);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        let (ids, mut complete) = self.loaded_ids(deadline);
        let mut rows = Vec::new();
        for id in ids {
            match self.inventory_thread_metadata(&id, deadline) {
                Some(t) if cwd.is_none() || t["cwd"].as_str() == cwd => rows.push(t),
                Some(_) => {}
                None => {
                    complete = false;
                    if cwd.is_none() {
                        rows.push(json!({"native_session_id":id,"status":null}));
                    }
                }
            }
        }
        (rows, complete)
    }

    pub(super) fn loaded_ids(&mut self, deadline: Instant) -> (Vec<String>, bool) {
        let mut seen = HashSet::new();
        let mut cursors = HashSet::new();
        let mut ids = Vec::new();
        let mut cursor = None::<String>;
        let mut complete = true;
        'pages: loop {
            let Some(remaining) = deadline.checked_duration_since(Instant::now()) else {
                complete = false;
                break;
            };
            let Ok(page) = self.connection.request(
                "thread/loaded/list",
                json!({"limit":100,"cursor":cursor}),
                remaining,
            ) else {
                complete = false;
                break;
            };
            let Some(data) = page["data"].as_array() else {
                complete = false;
                break;
            };
            for value in data {
                let Some(id) = value.as_str().filter(|s| !s.is_empty() && s.len() <= 512) else {
                    complete = false;
                    continue;
                };
                if seen.insert(id.to_owned()) {
                    if ids.len() == 512 {
                        complete = false;
                        break 'pages;
                    }
                    ids.push(id.to_owned());
                }
            }
            match page.get("nextCursor") {
                None | Some(Value::Null) => break,
                Some(Value::String(next))
                    if !next.is_empty() && next.len() <= 2048 && cursors.insert(next.clone()) =>
                {
                    cursor = Some(next.clone())
                }
                _ => {
                    complete = false;
                    break;
                }
            }
        }
        (ids, complete)
    }
}
