//! One authorized transcript reader for the RAG worker and operator CLI.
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

fn codex(permit: &SourcePermit) -> Result<Transcript, Error> {
    let file = permit.open_file()?;
    let before = file.metadata()?;
    let fallback = file
        .metadata()?
        .modified()?
        .duration_since(std::time::UNIX_EPOCH)?
        .as_millis() as i64;
    // Do not read ahead into messages before the first metadata row is validated.
    let mut initial = BufReader::with_capacity(1, file);
    let mut header = String::new();
    initial.read_line(&mut header)?;
    let first: Value = serde_json::from_str(&header)?;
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
    permit.verify_metadata(id, cwd)?;
    let mut t = Transcript {
        id: id.into(),
        title: p["title"].as_str().unwrap_or("").into(),
        cwd: cwd.into(),
        messages: vec![],
    };
    let mut body = BufReader::new(initial.into_inner());
    for line in (&mut body).lines() {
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
            if t.title.is_empty() && role == "user" {
                t.title = super::scrub(&text)
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(88)
                    .collect();
            }
            t.messages.push(Message {
                id: format!("line-{}", t.messages.len()),
                role: role.into(),
                text,
                timestamp_ms: r["timestamp"]
                    .as_str()
                    .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                    .map_or(fallback, |v| v.timestamp_millis()),
            });
        }
    }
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
    if t.title.is_empty() {
        t.title = t.id.clone();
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
