use serde_json::{Value, json};

/// The SDK returns a bounded list without a completeness cursor.
pub fn page(rows: Option<&Value>, cwd: Option<&str>, limit: usize) -> Value {
    let mut sessions = Vec::new();
    let mut partial = false;
    if let Some(rows) = rows.and_then(Value::as_array) {
        for row in rows {
            let Some(id) = row["id"].as_str().filter(|s| !s.is_empty()) else {
                partial = true;
                continue;
            };
            if row["harness"] != "claude" || cwd.is_some_and(|path| row["cwd"] != path) {
                partial = true;
                continue;
            }
            if sessions.len() == limit {
                break;
            }
            sessions.push(
                json!({"native_session_id":id,"cwd":row["cwd"],"title":row["title"],
                "model":row["model"],"last_activity":row["lastActivity"]}),
            );
        }
    } else {
        partial = true;
    }
    json!({"sessions":sessions,"source":"claude_sdk","complete":false,"next_cursor":null,
        "status":if partial {"partial"} else {"bounded"}})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn returns_only_claude_identity_and_selected_metadata() {
        let rows = json!([{"harness":"claude","id":"a","cwd":"/test","messages":["private"]},
                          {"harness":"claude","id":"b","cwd":"/other"}]);
        let result = page(Some(&rows), Some("/test"), 10);
        assert_eq!(result["sessions"].as_array().unwrap().len(), 1);
        assert_eq!(result["sessions"][0]["native_session_id"], "a");
        assert!(result["sessions"][0].get("messages").is_none());
        assert_eq!(page(None, None, 10)["status"], "partial");
    }
}
