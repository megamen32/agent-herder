//! One authorized transcript reader for the RAG worker and synthetic tests.
//! Only a current opaque SourcePermit may select a native source. The reader
//! validates metadata before body reads and preserves native message identity.
use super::{indexing::Message, scope::SourcePermit};
use crate::adapters::profiles::profile;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader},
    os::unix::fs::MetadataExt,
};

type Error = Box<dyn std::error::Error + Send + Sync>;

pub struct Transcript {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub messages: Vec<Message>,
}

/// Read one current, authorized source. The harness is bound to the permit,
/// not chosen independently by the caller. Obtain a fresh permit per attempt.
pub fn read(permit: &SourcePermit) -> Result<Transcript, Error> {
    permit.recheck()?;
    let caps = profile(permit.harness());
    let transcript = if caps.rollout {
        codex(permit)?
    } else if caps.sqlite.is_some() {
        sqlite(permit)?
    } else {
        return Err("RAG source unavailable".into());
    };
    permit.recheck()?;
    Ok(transcript)
}

/// Real native time when present. File mtime is a mutable observation, not
/// the time of a message: using it as a fallback invalidates all earlier
/// point fingerprints on a normal append.
fn native_timestamp(value: &Value) -> Option<i64> {
    value["timestamp"]
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
        .map(|value| value.timestamp_millis())
}

fn codex_header(first: &Value) -> Result<(Transcript, Option<i64>), Error> {
    if first["type"] != "session_meta" {
        return Err("missing initial session metadata".into());
    }
    let p = &first["payload"];
    let cwd = p["cwd"].as_str().ok_or("missing project scope")?;
    let id = p["id"]
        .as_str()
        .or(p["session_id"].as_str())
        .ok_or("missing session ID")?;
    if p["id"].as_str().is_some_and(|v| v != id)
        || p["session_id"].as_str().is_some_and(|v| v != id)
    {
        return Err("RAG source identity mismatch".into());
    }
    // This metadata is part of immutable point identity. A later first user
    // message must not rename already committed points. Public lexical titles
    // are separate. Old checkpoints with the former fallback may therefore
    // require reconciliation; never rewrite their proven payload.
    let title = p["title"].as_str().filter(|title| !title.is_empty()).unwrap_or(id);
    let fallback = native_timestamp(first).or_else(|| native_timestamp(p));
    Ok((Transcript {
        id: id.into(),
        title: title.into(),
        cwd: cwd.into(),
        messages: vec![],
    }, fallback))
}

fn codex_messages(body: impl BufRead, t: &mut Transcript, fallback: Option<i64>) -> Result<(), Error> {
    for line in body.lines() {
        let Ok(r) = serde_json::from_str::<Value>(&line?) else {
            continue;
        };
        let p = &r["payload"];
        if r["type"] == "session_meta" {
            return Err("duplicate session metadata".into());
        } else if r["type"] == "response_item" && p["type"] == "message" {
            let role = p["role"].as_str().unwrap_or("");
            if !matches!(role, "user" | "assistant") {
                continue;
            }
            let text = p["content"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|part| part["text"].as_str())
                .filter(|s| !s.is_empty())
                .collect::<Vec<_>>()
                .join("\n");
            if text.is_empty() {
                continue;
            }
            t.messages.push(Message {
                id: format!("line-{}", t.messages.len()),
                role: role.into(),
                text,
                timestamp_ms: native_timestamp(&r)
                    .or(fallback)
                    .ok_or("RAG source timestamp unavailable")?,
            });
        }
    }
    Ok(())
}

fn codex(permit: &SourcePermit) -> Result<Transcript, Error> {
    let file = permit.open_file()?;
    let before = file.metadata()?;
    // Do not read ahead into messages before the first metadata row is validated.
    let mut initial = BufReader::with_capacity(1, file);
    let mut header = String::new();
    initial.read_line(&mut header)?;
    let first: Value = serde_json::from_str(&header)?;
    let (mut t, fallback) = codex_header(&first)?;
    permit.verify_metadata(&t.id, &t.cwd)?;
    let mut body = BufReader::new(initial.into_inner());
    codex_messages(&mut body, &mut t, fallback)?;
    permit.recheck_file()?;
    let after = body.get_ref().metadata()?;
    if before.len() != after.len()
        || before.mtime() != after.mtime()
        || before.mtime_nsec() != after.mtime_nsec()
    {
        return Err("RAG source changed during read".into());
    }
    if t.id.is_empty() {
        return Err("missing session metadata".into());
    }
    Ok(t)
}
fn sqlite(permit: &SourcePermit) -> Result<Transcript, Error> {
    permit.recheck_file()?;
    let mut connection = Connection::open_with_flags(
        permit.file(),
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    let db = connection.transaction()?;
    let opened: String = db.query_row(
        "SELECT file FROM pragma_database_list WHERE name='main'",
        [],
        |r| r.get(0),
    )?;
    if std::path::Path::new(&opened) != permit.file() {
        return Err("RAG source identity mismatch".into());
    }
    permit.recheck_file()?;
    let transcript = sqlite_snapshot(&db, permit.native_id().to_owned(), |id, cwd| {
        permit.verify_metadata(id, cwd).map_err(Into::into)
    })?;
    permit.recheck_file()?;
    db.commit()?;
    Ok(transcript)
}

/// The exact session metadata and all messages must be read through the same
/// transaction; verifying directory on one snapshot cannot authorize another.
fn sqlite_snapshot(
    db: &rusqlite::Transaction<'_>,
    id: String,
    verify: impl FnOnce(&str, &str) -> Result<(), Error>,
) -> Result<Transcript, Error> {
    let cwd: String = db.query_row(
        "SELECT coalesce(directory,'') FROM session WHERE id=?1",
        [&id],
        |r| r.get(0),
    )?;
    verify(&id, &cwd)?;
    let title: String = db.query_row(
        "SELECT coalesce(title,id) FROM session WHERE id=?1",
        [&id],
        |r| r.get(0),
    )?;
    let mut stmt=db.prepare("SELECT m.id,json_extract(m.data,'$.role'),coalesce(nullif(m.time_created,0),m.time_updated),json_extract(p.data,'$.text')
        FROM message m JOIN part p ON p.session_id=m.session_id AND p.message_id=m.id
        WHERE m.session_id=?1 AND CASE WHEN json_valid(m.data) THEN json_extract(m.data,'$.role') IN ('user','assistant') END
        AND CASE WHEN json_valid(p.data) THEN json_extract(p.data,'$.type')='text' AND json_type(p.data,'$.text')='text' END
        ORDER BY m.time_created,m.id,p.time_created,p.id")?;
    let mut rows = stmt.query([&id])?;
    let mut messages: Vec<Message> = vec![];
    while let Some(r) = rows.next()? {
        let msg_id: String = r.get(0)?;
        let part: String = r.get(3)?;
        if let Some(last) = messages.last_mut().filter(|m| m.id == msg_id) {
            last.text.push('\n');
            last.text.push_str(&part);
        } else {
            messages.push(Message {
                id: msg_id,
                role: r.get(1)?,
                timestamp_ms: r.get(2)?,
                text: part,
            });
        }
    }
    drop(rows);
    drop(stmt);
    Ok(Transcript {
        id,
        title,
        cwd,
        messages,
    })
}
#[cfg(test)]
mod tests {
    use super::*;

    fn parsed_codex(header: &Value, rows: &[Value]) -> Result<Transcript, Error> {
        let (mut transcript, fallback) = codex_header(header)?;
        let body = rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        codex_messages(std::io::Cursor::new(body.as_bytes()), &mut transcript, fallback)?;
        Ok(transcript)
    }

    #[test]
    fn codex_append_keeps_old_timestamp_and_title_when_first_user_arrives() {
        let first = serde_json::json!({"type":"session_meta","timestamp":"2026-01-01T00:00:00Z",
            "payload":{"id":"fixture","cwd":"/synthetic/project"}});
        let old = serde_json::json!({"type":"response_item","payload":{"type":"message",
            "role":"assistant","content":[{"text":"Synthetic initial assistant message."}]}});
        let appended = serde_json::json!({"type":"response_item","timestamp":"2026-01-01T00:01:00Z",
            "payload":{"type":"message","role":"user","content":[{"text":"Later synthetic first user message."}]}});
        let before = parsed_codex(&first, std::slice::from_ref(&old)).unwrap();
        let after = parsed_codex(&first, &[old, appended]).unwrap();
        assert_eq!((before.title.as_str(), after.title.as_str()), ("fixture", "fixture"));
        let identity = |message: &Message| (message.id.clone(), message.role.clone(),
            message.text.clone(), message.timestamp_ms);
        assert_eq!(identity(&before.messages[0]), identity(&after.messages[0]));
        assert_eq!(after.messages[0].id, "line-0");
        assert_eq!(after.messages[0].timestamp_ms, 1767225600000);
        assert_eq!(after.messages[1].id, "line-1");
        assert_eq!(after.messages[1].timestamp_ms, 1767225660000);
    }

    #[test]
    fn codex_preserves_valid_native_title_and_timestamp_without_header_time() {
        let header = serde_json::json!({"type":"session_meta","payload":{"id":"fixture","title":"Native title",
            "cwd":"/synthetic/project"}});
        let row = serde_json::json!({"type":"response_item","timestamp":"2026-01-01T00:02:00Z",
            "payload":{"type":"message","role":"user","content":[{"text":"Synthetic body"}]}});
        let output = parsed_codex(&header, std::slice::from_ref(&row)).unwrap();
        assert_eq!(output.title, "Native title");
        assert_eq!(output.messages[0].timestamp_ms, 1767225720000);
        let malformed = serde_json::json!({"type":"response_item","timestamp":"invalid",
            "payload":{"type":"message","role":"assistant","content":[{"text":"Synthetic unknown time"}]}});
        assert_eq!(parsed_codex(&header, &[row, malformed.clone()]).err().unwrap().to_string(),
            "RAG source timestamp unavailable");
        let header_payload_time = serde_json::json!({"type":"session_meta","timestamp":"invalid",
            "payload":{"id":"fixture","title":"Native title","cwd":"/synthetic/project",
                "timestamp":"2026-01-01T00:00:00Z"}});
        assert_eq!(parsed_codex(&header_payload_time, &[malformed]).unwrap().messages[0].timestamp_ms,
            1767225600000);
    }

    #[test]
    fn sqlite_denial_precedes_any_message_query() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE session(id TEXT,title TEXT,directory TEXT);INSERT INTO session VALUES('id','fixture','/synthetic/excluded');").unwrap();
        // No message or part table exists. The permit callback must reject
        // before any attempt to access those tables.
        let tx = conn.transaction().unwrap();
        let denied = sqlite_snapshot(&tx, "id".into(), |id, cwd| {
            assert_eq!(id, "id");
            assert_eq!(cwd, "/synthetic/excluded");
            Err("fixture scope denied".into())
        });
        assert_eq!(denied.err().unwrap().to_string(), "fixture scope denied");
    }

    #[test]
    fn sqlite_preserves_message_identity_and_part_order() {
        let mut conn = Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE session(id TEXT,title TEXT,directory TEXT);CREATE TABLE message(id TEXT,session_id TEXT,data TEXT,time_created INT,time_updated INT);CREATE TABLE part(id TEXT,session_id TEXT,message_id TEXT,data TEXT,time_created INT);INSERT INTO session VALUES('id','fixture','/synthetic/allowed');INSERT INTO message VALUES('b','id','{\"role\":\"assistant\"}',2,2),('a','id','{\"role\":\"user\"}',1,1),('ignored','id','{\"role\":\"tool\"}',3,3);INSERT INTO part VALUES('p2','id','a','{\"type\":\"text\",\"text\":\"second\"}',2),('p1','id','a','{\"type\":\"text\",\"text\":\"first\"}',1),('p3','id','b','{\"type\":\"text\",\"text\":\"third\"}',3),('p4','id','ignored','{\"type\":\"text\",\"text\":\"private-tool-fixture\"}',4);").unwrap();
        let tx = conn.transaction().unwrap();
        let transcript = sqlite_snapshot(&tx, "id".into(), |id, cwd| {
            assert_eq!((id, cwd), ("id", "/synthetic/allowed"));
            Ok(())
        }).unwrap();
        let actual: Vec<_> = transcript.messages.iter().map(|m| (m.id.as_str(), m.role.as_str(), m.text.as_str(), m.timestamp_ms)).collect();
        assert_eq!(actual, vec![("a", "user", "first\nsecond", 1), ("b", "assistant", "third", 2)]);
    }

    #[test]
    fn sqlite_metadata_and_messages_share_the_same_read_snapshot() {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().join("synthetic.db");
        let writer = Connection::open(&path).unwrap();
        writer.execute_batch("PRAGMA journal_mode=WAL;CREATE TABLE session(id TEXT,title TEXT,directory TEXT);CREATE TABLE message(id TEXT,session_id TEXT,data TEXT,time_created INT,time_updated INT);CREATE TABLE part(id TEXT,session_id TEXT,message_id TEXT,data TEXT,time_created INT);INSERT INTO session VALUES('id','fixture','/synthetic/allowed');INSERT INTO message VALUES('m','id','{\"role\":\"user\"}',1,1);INSERT INTO part VALUES('p','id','m','{\"type\":\"text\",\"text\":\"old approved body\"}',1);").unwrap();
        let mut reader =
            Connection::open_with_flags(&path, OpenFlags::SQLITE_OPEN_READ_ONLY).unwrap();
        let tx = reader.transaction().unwrap();
        let result=sqlite_snapshot(&tx,"id".into(),|_,cwd| {
            assert_eq!(cwd,"/synthetic/allowed");
            // Change the metadata and message at a deterministic point after
            // authorization; the reader must remain on the approved snapshot.
            writer.execute_batch("BEGIN;UPDATE session SET directory='/synthetic/excluded';UPDATE part SET data='{\"type\":\"text\",\"text\":\"different body\"}';COMMIT;").unwrap();
            Ok(())
        }).unwrap();
        assert_eq!(result.cwd, "/synthetic/allowed");
        assert_eq!(result.messages[0].text, "old approved body");
        tx.commit().unwrap();
    }
}
