use super::{
    control::OpenCodeSessionControl,
    read::{OpenCodeSessionReader, OpenCodeSessionTime},
};
use crate::{
    application::scoped_stop::{InterruptAttempt, mcp_stop::BrowserInputInterrupt},
    domain::address::SessionAddress,
};
use serde_json::{Value, json};

// AHAP history is oldest first. Never search past a newer input or answer.
pub(crate) fn project(id: &str, status: &str, rows: &[Value]) -> Option<Value> {
    let (index, user) = rows
        .iter()
        .enumerate()
        .rev()
        .find(|(_, row)| matches!(row["role"].as_str(), Some("user" | "system")))?;
    let input = user["nativeMessageId"].as_str()?;
    if user["id"] != input
        || !super::control::valid_message_id(input)
        || (user["role"] == "system"
            && !crate::adapters::ahap_opencode::is_opencode_synthetic_input(user, id))
        || rows[index..]
            .iter()
            .any(|row| row.get("sessionId").is_some_and(|v| v != id))
    {
        return None;
    }
    let mut result = json!({"id":id,"input":input,"status":status});
    if status == "running" {
        return Some(result);
    }
    let last = rows.last()?;
    if status != "idle"
        || last["role"] != "assistant"
        || last["phase"] != "stop"
        || !last["error"].is_null()
        || last["partial"] == true
        || last
            .get("nativeParentMessageId")
            .is_some_and(|v| v != input)
    {
        return None;
    }
    let text = last["parts"]
        .as_array()?
        .iter()
        .filter(|part| part["type"] == "text")
        .filter_map(|part| part["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n");
    result["assistant"] = json!(text);
    Some(result)
}

pub fn synthetic(row: &Value) -> Option<Value> {
    let meta = &row["metadata"];
    let id = meta["agentHerderSessionId"].as_str()?;
    if row["type"] != "synthetic"
        || meta["agentHerderContinuation"] != "synthetic-queue-v1"
        || row.get("sessionID").is_some_and(|v| v != id)
    {
        return None;
    }
    let view = json!({"id":row["id"],"nativeMessageId":row["id"],"role":"system","sessionId":id,
        "nativeInputType":"synthetic","inputId":meta["agentHerderInputId"],"parts":[]});
    crate::adapters::ahap_opencode::is_opencode_synthetic_input(&view, id).then_some(view)
}

// Native v2 returns newest first, interleaved with status frames.
fn native(id: &str, status: &str, rows: &[Value]) -> Option<Value> {
    let mut views = Vec::new();
    for row in rows {
        if ["sessionID", "sessionId"]
            .iter()
            .any(|k| row.get(*k).is_some_and(|v| v != id))
        {
            return None;
        }
        match row["type"].as_str()? {
            "idle" if row["outcome"] == "failed" || row["outcome"] == "interrupted" => return None,
            "user" | "synthetic" => {
                let mut view = json!({"id":row["id"],"nativeMessageId":row["id"],"role":"user","sessionId":id});
                if row["type"] == "synthetic" {
                    view = synthetic(row)?;
                }
                views.push(view);
                views.reverse();
                return project(id, status, &views);
            }
            "assistant" => {
                if status == "idle"
                    && (!row["time"]["completed"].is_number()
                        || row["content"].as_array()?.iter().any(|p| {
                            matches!(
                                p["state"]["status"].as_str(),
                                Some("running" | "streaming" | "pending")
                            )
                        }))
                {
                    return None;
                }
                let mut view = json!({"role":"assistant","phase":row["finish"],"error":row["error"],"parts":row["content"]});
                if let Some(parent) = row["parentID"].as_str() {
                    view["nativeParentMessageId"] = json!(parent);
                }
                views.push(view);
            }
            "system" | "tool" => return None,
            _ => (),
        }
    }
    None
}

#[test]
fn watchdog_live_status_blocks_permission_archive_and_failed_turns() {
    for (busy, permission, archived, outcome, expected) in [
        (false, false, false, Some("succeeded"), Some("idle")),
        (false, false, false, Some("interrupted"), None),
        (false, false, false, Some("failed"), None),
        (false, true, false, None, None),
        (false, false, true, None, None),
        (true, false, false, Some("failed"), Some("running")),
        (true, false, true, None, Some("running")),
        (true, true, true, None, None),
    ] {
        assert_eq!(live_status(busy, permission, archived, outcome), expected);
    }
}

// Archiving hides idle sessions; it does not finish an active native turn.
pub(super) fn archive_blocks_live_status(busy: bool, archived: bool) -> bool {
    archived && !busy
}

fn live_status(
    busy: bool,
    permission: bool,
    archived: bool,
    outcome: Option<&str>,
) -> Option<&'static str> {
    match (busy, permission || archive_blocks_live_status(busy, archived), outcome) {
        (_, true, _) => None,
        (true, _, _) => Some("running"),
        (false, _, None | Some("succeeded")) => Some("idle"),
        _ => None,
    }
}

fn same_turn(before: &OpenCodeSessionTime, after: &OpenCodeSessionTime) -> bool {
    before.busy == after.busy && before.idle == after.idle
}

fn next_cursor<'a>(
    rows: &[Value],
    next: &'a Value,
    seen: &[String],
    max_pages: usize,
) -> Option<&'a str> {
    let cursor = next.as_str()?;
    (seen.len() + 1 < max_pages
        && !cursor.is_empty()
        && !seen.iter().any(|old| old == cursor)
        && !rows
            .iter()
            .any(|row| matches!(row["type"].as_str(), Some("user" | "synthetic"))))
    .then_some(cursor)
}

async fn turn_rows(
    control: &OpenCodeSessionControl,
    id: &str,
    max_pages: usize,
) -> Option<Vec<Value>> {
    let peer = control.connection();
    let mut url = peer.endpoint().clone();
    url.set_query(Some("order=desc&limit=200"));
    let mut seen = Vec::new();
    let mut rows = Vec::new();
    loop {
        let path = format!("/api/session/{id}/message?{}", url.query()?);
        let reply = peer
            .request("watchdog", reqwest::Method::GET, &path)
            .ok()?
            .send()
            .await
            .ok()?;
        if !reply.status().is_success() {
            return None;
        }
        let mut page = reply.json::<Value>().await.ok()?;
        let start = rows.len();
        rows.append(page.get_mut("data")?.as_array_mut()?);
        let Some(cursor) = next_cursor(&rows[start..], &page["cursor"]["next"], &seen, max_pages)
        else {
            return Some(rows);
        };
        seen.push(cursor.to_owned());
        url.set_query(None);
        url.query_pairs_mut().append_pair("cursor", cursor);
    }
}

impl BrowserInputInterrupt for OpenCodeSessionControl {
    fn watchdog_supported(&self) -> bool {
        self.connection().api().has_synthetic_queue
    }
    fn input_message_id(&self, id: &str) -> Option<String> {
        super::control::valid_message_id(id).then(|| id.to_owned())
    }
    fn interrupt_input(&self, _: &SessionAddress, _: &str) -> InterruptAttempt {
        InterruptAttempt::DefinitelyNotSent
    }
    fn watchdog_observe(&self, address: &SessionAddress) -> Option<Value> {
        let peer = self.connection();
        if &address.instance != peer.instance()
            || !super::control::valid_session_id(&address.native_session_id)
        {
            return None;
        }
        tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .ok()?
            .block_on(async {
                let id = &address.native_session_id;
                let reader = OpenCodeSessionReader::new(peer.clone());
                let mut session = reader.get_session(address, "watchdog").await.ok()?;
                for _ in 0..2 {
                    let before = session.time;
                    let rows = turn_rows(self, id, 8).await?;
                    session = reader.get_session(address, "watchdog").await.ok()?;
                    if !same_turn(&before, &session.time) {
                        continue;
                    }
                    let status = live_status(
                        session.time.is_busy()? || reader.has_job(id).await,
                        session.needs_permission == Some(true),
                        session.time.archived.is_some(),
                        session.outcome.as_deref(),
                    )?;
                    return native(id, status, &rows);
                }
                None
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_turn_pages_until_first_input_with_bounded_unique_cursors() {
        let mut rows = vec![json!({"type":"busy"}); 200];
        rows[0] = json!({"type":"assistant","finish":"stop","parentID":"msg_a",
            "time":{"completed":3},"content":[{"type":"text","text":"done"}]});
        let cursor = json!("a+b&c");
        assert_eq!(next_cursor(&rows, &cursor, &[], 2), Some("a+b&c"));
        assert_eq!(next_cursor(&rows, &cursor, &[], 1), None);
        assert_eq!(next_cursor(&rows, &cursor, &["a+b&c".into()], 4), None);
        for missing in [Value::Null, json!("")] {
            assert_eq!(next_cursor(&rows, &missing, &[], 2), None);
        }
        rows.push(json!({"type":"busy"}));
        rows.push(json!({"type":"user","id":"msg_a"}));
        assert_eq!(next_cursor(&rows[200..], &cursor, &[], 2), None);
        assert_eq!(native("ses_x", "idle", &rows).unwrap()["assistant"], "done");
        assert_eq!(native("ses_x", "running", &rows).unwrap()["input"], "msg_a");
        rows[200] = json!({"type":"synthetic"});
        assert_eq!(next_cursor(&rows[200..201], &cursor, &[], 2), None);
        assert!(native("ses_x", "running", &rows).is_none());
    }

    #[test]
    fn watchdog_rejects_turn_changes_even_when_both_reads_are_idle() {
        let time = |busy, idle| OpenCodeSessionTime {
            created: 0.,
            updated: 0.,
            busy: Some(busy),
            idle: Some(idle),
            archived: None,
        };
        let before = time(1., 3.);
        assert!(same_turn(&before, &before));
        for after in [time(2., 3.), time(1., 4.), time(4., 5.)] {
            assert!(!same_turn(&before, &after));
        }
    }

    #[test]
    fn watchdog_only_latest_finished_answer_for_exact_input() {
        let input = json!({"role":"user","id":"msg_a","nativeMessageId":"msg_a"});
        let reply = json!({"role":"assistant","phase":"stop","nativeParentMessageId":"msg_a",
            "parts":[{"type":"thinking","text":"private"},{"type":"text","text":"step"}]});
        let rows = [input.clone(), reply.clone()];
        let observe = |rows: &[Value]| project("ses_x", "idle", rows);
        assert_eq!(
            observe(&rows).unwrap(),
            json!({"id":"ses_x","input":"msg_a","status":"idle","assistant":"step"})
        );
        assert_eq!(
            project("ses_x", "running", &rows).unwrap()["status"],
            "running"
        );
        assert!(project("ses_x", "needs_input", &rows).is_none());
        for (field, value) in [
            ("phase", "error"),
            ("phase", "tool-calls"),
            ("nativeParentMessageId", "msg_b"),
            ("sessionId", "ses_y"),
        ] {
            let mut bad = reply.clone();
            bad[field] = json!(value);
            assert!(observe(&[input.clone(), reply.clone(), bad]).is_none());
        }
        assert!(observe(&[input.clone(), reply.clone(), input]).is_none());
        assert!(observe(&[json!({"role":"system","id":"msg_a"}), reply]).is_none());
    }

    #[test]
    fn watchdog_synthetic_receipt_is_scoped() {
        let key = "auto-continue:abc";
        let id = super::super::control::recovery_id("ses_x", key).unwrap();
        let row = json!({"type":"synthetic","id":id,"sessionID":"ses_x","metadata":{
            "agentHerderSessionId":"ses_x","agentHerderInputId":key,"agentHerderContinuation":"synthetic-queue-v1"}});
        let assistant = json!({"type":"assistant","finish":"stop","time":{"completed":3},
            "content":[{"type":"text","text":"next"}]});
        let rows = [assistant, row];
        assert_eq!(native("ses_x", "idle", &rows).unwrap()["input"], id);
        assert!(native("ses_y", "idle", &rows).is_none());
    }
}
