//! History of a harness whose own store is out of reach: the messages that herder has read.
use super::{Budget, ENTRY_TEXT, Entry, History, MAX_ENTRIES, Meta, READ_TIME, Window, clip};
use rusqlite::{Connection, params};
use std::collections::{BTreeMap, BTreeSet};

/// `sessions` maps the key of the index to the native id. `unread` counts the sessions of which
/// nothing is known about the span: never read, read without the time of the messages, or read only
/// from a later moment on. Those named
/// in `elsewhere` lived at another time and are counted apart.
pub fn indexed(db: &Connection, sessions: &BTreeMap<String, String>, elsewhere: &BTreeSet<String>, window: Window) -> rusqlite::Result<History> {
    let version: i64 = db.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version != 5 {
        // An index of whole transcripts does not tell when a message was said.
        let (ruled_out, unknown): (BTreeSet<_>, BTreeSet<_>) = sessions.values().cloned().partition(|native| elsewhere.contains(native));
        return Ok(History { unread: unknown.len(), unknown, elsewhere: ruled_out.len(), ..History::default() });
    }
    let mut history = History::default();
    let mut budget = Budget::new(READ_TIME);
    let mut dated = db.prepare("SELECT count(*) FROM session_search_messages WHERE session_ref=?1 AND message_no>0 AND timestamp_ms<?2")?;
    let mut read = db.prepare(
        "SELECT timestamp_ms,role,substr(content,1,?5) FROM session_search_messages \
         WHERE session_ref=?1 AND message_no>0 AND role IN ('user','assistant') AND timestamp_ms>=?2 AND timestamp_ms<?3 \
         ORDER BY timestamp_ms,message_no LIMIT ?4",
    )?;
    for (key, native) in sessions {
        if budget.spent() || dated.query_row(params![key, window.to_ms], |row| row.get::<_, i64>(0))? == 0 {
            if elsewhere.contains(native) {
                history.elsewhere += 1;
            } else {
                history.unknown.insert(native.clone());
                history.unread += 1;
            }
            continue;
        }
        let entries = read
            .query_map(params![key, window.from_ms, window.to_ms, MAX_ENTRIES as i64, ENTRY_TEXT as i64], |row| {
                let text: String = row.get(2)?;
                Ok(Entry { session: native.clone(), at_ms: row.get(0)?, role: row.get(1)?, text: clip(&text, ENTRY_TEXT).to_owned() })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        if !entries.is_empty() {
            budget.take(&entries);
            history.entries.extend(entries);
            history.sessions.insert(native.clone(), Meta::default());
        }
    }
    Ok(history)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::messages::{IndexedMessage, test_connection, upsert_complete_messages};

    #[test]
    fn table_only_timed_messages_of_the_span_are_history() {
        let mut db = test_connection();
        for (session, stamp) in [("inside", Some(5)), ("before", Some(-5)), ("later", Some(50)), ("untimed", None)] {
            let message = IndexedMessage {
                message_id: session.into(),
                message_no: 1,
                role: "user".into(),
                text: format!("said {session}"),
                is_final: false,
                finished_at: None,
                timestamp_ms: stamp,
            };
            upsert_complete_messages(&mut db, session, &[message]).unwrap();
        }
        let sessions = ["inside", "before", "later", "untimed", "never-read", "ended"].map(|key| (key.to_owned(), format!("native-{key}"))).into();
        let history = indexed(&db, &sessions, &["native-ended", "native-inside"].map(str::to_owned).into(), Window { from_ms: 0, to_ms: 10 }).unwrap();
        assert_eq!(history.entries.iter().map(|entry| entry.session.as_str()).collect::<Vec<_>>(), ["native-inside"]);
        assert_eq!(history.unread, 3, "one never read, one without times, one read only from a later moment on");
        assert_eq!(history.elsewhere, 1, "what was read counts whatever the list says");
    }
}
