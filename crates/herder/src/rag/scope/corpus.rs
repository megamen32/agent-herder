//! The text the semantic index embeds comes from herder's own word index: one
//! shared copy of every registered session's messages, whatever the harness and
//! wherever its native transcript lives now (moved, archived or never on disk).
//! No native transcript, database or folder is opened here.
use super::super::indexing::Message;
use rusqlite::{Connection, OptionalExtension};

/// The word index keeps one row per message from this schema on.
const MESSAGE_SCHEMA: i64 = 5;
pub(in super::super) const WORD_INDEX_OLD: &str = "word index is older than one row per message";
pub(in super::super) const WORD_INDEX_UNAVAILABLE: &str = "word index unavailable";
pub(in super::super) const NO_TEXT: &str = "no text in the word index yet";

pub(super) fn schema_ready(db: &Connection) -> Result<(), &'static str> {
    let version: i64 = db
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|_| WORD_INDEX_UNAVAILABLE)?;
    if version < MESSAGE_SCHEMA { return Err(WORD_INDEX_OLD); }
    Ok(())
}

/// The word index allocates a new snapshot ID on every real change of a
/// session's messages; reads and identical observations keep it. This is the
/// only thing a sweep looks at for a session that has not changed.
pub(super) fn revision(db: &Connection, key: &str) -> Result<Option<(String, bool)>, &'static str> {
    db.query_row("SELECT snapshot_id,content_truncated FROM session_search_state WHERE session_ref=?1", [key], |row| Ok((row.get(0)?, row.get::<_, i64>(1)? != 0)))
        .optional()
        .map_err(|_| WORD_INDEX_UNAVAILABLE)
}

/// One stored message, exactly as the word index holds it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Row {
    pub id: String,
    pub role: String,
    pub text: String,
    pub timestamp_ms: Option<i64>,
}

pub(super) fn rows(db: &Connection, key: &str) -> Result<Vec<Row>, &'static str> {
    let mut statement = db
        .prepare("SELECT message_id,role,content,timestamp_ms FROM session_search_messages WHERE session_ref=?1 ORDER BY message_no,message_id")
        .map_err(|_| WORD_INDEX_UNAVAILABLE)?;
    statement
        .query_map([key], |row| Ok(Row { id: row.get(0)?, role: row.get(1)?, text: row.get(2)?, timestamp_ms: row.get(3)? }))
        .and_then(|rows| rows.collect())
        .map_err(|_| WORD_INDEX_UNAVAILABLE)
}

/// Pure: the messages worth a meaning search. Tool and system rows stay out; a
/// whole-transcript row migrated from the old word index keeps its own role.
pub(super) fn messages(rows: Vec<Row>) -> Vec<Message> {
    rows.into_iter()
        .filter(|row| matches!(row.role.as_str(), "user" | "assistant" | "legacy"))
        // What an assistant says is its own; other rows may carry the harness's blocks.
        .map(|row| Row { text: if row.role == "assistant" { row.text } else { super::injected::owner_request_talk(&row.text) }, ..row })
        .filter(|row| !row.text.trim().is_empty())
        .map(|row| Message { id: row.id, role: row.role, text: row.text, timestamp_ms: row.timestamp_ms.unwrap_or(0) })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn word_index() -> Connection {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch("CREATE TABLE session_search_state(session_ref TEXT PRIMARY KEY,snapshot_id TEXT,content_truncated INT);
            CREATE TABLE session_search_messages(session_ref TEXT,message_id TEXT,message_no INT,role TEXT,content TEXT,timestamp_ms INT);
            INSERT INTO session_search_state VALUES('a','messages:v3:complete:1',0);
            INSERT INTO session_search_messages VALUES('a','m2',2,'assistant','second answer',20),('a','m1',1,'user','first question',10),
                ('a','t',3,'tool','tool output stays out',30),('a','e',4,'user','   ',40),('b','x',1,'user','other session',1);").unwrap();
        db
    }

    #[test]
    fn only_a_session_s_own_user_and_assistant_rows_in_order() {
        let db = word_index();
        let found = messages(rows(&db, "a").unwrap());
        let shape: Vec<_> = found.iter().map(|m| (m.id.as_str(), m.role.as_str(), m.text.as_str(), m.timestamp_ms)).collect();
        assert_eq!(shape, [("m1", "user", "first question", 10), ("m2", "assistant", "second answer", 20)]);
        assert!(rows(&db, "absent").unwrap().is_empty());
    }

    #[test]
    fn stored_user_rows_keep_owner_claude_words_not_mail_wrappers_or_relays() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(r#"CREATE TABLE session_search_messages(session_ref TEXT,message_id TEXT,message_no INT,role TEXT,content TEXT,timestamp_ms INT);
            INSERT INTO session_search_messages VALUES
            ('a','request',1,'user','<message from="human">безбраузер менять настройку через файлы в хроме</message>',1),
            ('a','cite',2,'user','<cited author="user">я хочу менять настройку через файлы</cited>',2),
            ('a','mail',3,'user','Mail in herder (пастух), topic agent-herder: безбраузер настройка',3),
            ('a','relay',4,'user','Coordinator relay: owner wants to change browser settings',4);"#).unwrap();
        let found = messages(rows(&db, "a").unwrap());
        let shape: Vec<_> = found.iter().map(|m| (m.id.as_str(),m.text.as_str())).collect();
        assert_eq!(shape, [("request","безбраузер менять настройку через файлы в хроме"),("cite","я хочу менять настройку через файлы")]);
    }

    #[test]
    fn a_legacy_whole_transcript_row_without_time_is_kept() {
        let row = Row { id: "@legacy".into(), role: "legacy".into(), text: "old text".into(), timestamp_ms: None };
        let kept = messages(vec![row]);
        assert_eq!((kept[0].role.as_str(), kept[0].timestamp_ms), ("legacy", 0));
    }

    #[test]
    fn the_revision_is_read_without_any_message_and_old_schemas_are_named() {
        let db = word_index();
        assert_eq!(revision(&db, "a").unwrap(), Some(("messages:v3:complete:1".into(), false)));
        assert_eq!(revision(&db, "b").unwrap(), None);
        assert_eq!(schema_ready(&db), Err(WORD_INDEX_OLD));
        db.pragma_update(None, "user_version", 5).unwrap();
        assert_eq!(schema_ready(&db), Ok(()));
    }
    #[test]
    fn truncated_content_is_reported_as_partial() {
        let db = word_index();
        db.execute("UPDATE session_search_state SET content_truncated=1 WHERE session_ref='a'", []).unwrap();
        assert_eq!(revision(&db, "a").unwrap(), Some(("messages:v3:complete:1".into(), true)));
    }
}
