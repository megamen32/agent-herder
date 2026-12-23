//! `getSessionMessages` of a session ZCode has not loaded. The native server answers
//! `Session is not active` for it, while its history is complete in the native store.
use rusqlite::{Connection, OpenFlags, params_from_iter};
use serde_json::{Map, Value, json};
use std::path::Path;
use std::time::Duration;

use super::read::{ZcodeSessionMessage, normalize_messages};

/// A stored message or part: the id of its message and its JSON document.
type Row = (String, String);

fn object(data: &str) -> Map<String, Value> {
    match serde_json::from_str(data) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

/// The stored rows in the shape of a native message read. `messages` come newest first, as the
/// page is selected; the result is oldest first. `parts` are already in order.
fn payload(messages: &[Row], parts: &[Row]) -> Value {
    let rows: Vec<Value> = messages
        .iter()
        .rev()
        .map(|(id, data)| {
            let mut info = object(data);
            info.insert("messageId".into(), json!(id));
            if let Some(parent) = info.get("parentID").cloned() {
                info.insert("parentMessageId".into(), parent);
            }
            let own = parts.iter().filter(|(message, _)| message == id);
            let parts: Vec<Value> = own.map(|(_, data)| Value::Object(object(data))).collect();
            json!({"info": info, "parts": parts})
        })
        .collect();
    json!({ "messages": rows })
}

fn page(db: &Connection, session: &str, limit: u32) -> rusqlite::Result<(Vec<Row>, Vec<Row>)> {
    let pair = |row: &rusqlite::Row<'_>| Ok((row.get(0)?, row.get(1)?));
    let messages = db
        .prepare(
            "select id, data from message where session_id = ?1
             order by sequence desc, time_created desc, id desc limit ?2",
        )?
        .query_map(rusqlite::params![session, limit], pair)?
        .collect::<rusqlite::Result<Vec<Row>>>()?;
    let marks = vec!["?"; messages.len()].join(",");
    let keys = std::iter::once(session).chain(messages.iter().map(|(id, _)| id.as_str()));
    let parts = db
        .prepare(&format!(
            "select message_id, data from part where session_id = ? and message_id in ({marks})
             order by message_id, sequence, time_created, id"
        ))?
        .query_map(params_from_iter(keys), pair)?
        .collect::<rusqlite::Result<Vec<Row>>>()?;
    Ok((messages, parts))
}

/// Edge: the newest `limit` messages from one read-only snapshot, or None when the store
/// cannot answer. Nothing is written and no session is loaded.
pub fn read(path: &Path, session: &str, limit: u32) -> Option<Vec<ZcodeSessionMessage>> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    db.busy_timeout(Duration::from_secs(1)).ok()?;
    db.execute_batch("BEGIN").ok()?;
    let (messages, parts) = page(&db, session, limit).ok()?;
    normalize_messages(&payload(&messages, &parts)).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(id: &str, data: Value) -> Row {
        (id.into(), data.to_string())
    }

    #[test]
    fn payload_is_oldest_first_and_each_message_keeps_its_own_parts_in_order() {
        let messages = [
            row("b", json!({"role": "assistant", "parentID": "a"})),
            row("a", json!({"role": "user"})),
        ];
        let parts = [
            row("a", json!({"type": "text", "text": "q1"})),
            row("a", json!({"type": "text", "text": "q2"})),
            row("b", json!({"type": "text", "text": "r"})),
        ];
        let read = normalize_messages(&payload(&messages, &parts)).unwrap();
        let shape: Vec<_> = read
            .iter()
            .map(|m| (m.message_id.as_str(), m.text.as_str(), m.parent_message_id.as_deref()))
            .collect();
        assert_eq!(shape, [("a", "q1q2", None), ("b", "r", Some("a"))]);
    }

    #[test]
    fn a_damaged_row_is_left_out_and_the_rest_stays_readable() {
        let messages = [("bad".into(), "{".into()), row("a", json!({"role": "user"}))];
        let read = normalize_messages(&payload(&messages, &[("a".into(), "nope".into())])).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!((read[0].message_id.as_str(), read[0].text.as_str()), ("a", ""));
    }
}
