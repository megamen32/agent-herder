//! One authorized transcript reader for the RAG worker and synthetic tests.
//! Only a current opaque SourcePermit may select a native source. The reader
//! validates metadata before body reads and preserves native message identity.
use super::{indexing::Message, scope::SourcePermit};
use crate::adapters::profiles::profile;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{
    io::{BufRead, BufReader, Seek, SeekFrom},
    collections::BTreeSet,
    os::unix::fs::MetadataExt,
};

type Error = Box<dyn std::error::Error + Send + Sync>;

pub struct Transcript {
    pub id: String,
    pub title: String,
    pub cwd: String,
    pub messages: Vec<Message>,
}

/// Opaque metadata witness for an unchanged native source, not authorization
/// to read or mutate its transcript. The timestamp is used for a quiet period.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceFingerprint {
    pub digest: String,
    pub last_changed_ms: i64,
}

/// A cheap harness capability check only; this does not authorize a source.
/// The sweep may decline unsupported native schemas before opening them.
pub(super) fn fingerprint_supported(harness:&str)->bool {
    super::scope::supports_native(harness) && profile(harness).rollout
}

/// No message or part data is read here. Legacy SQLite has no verified
/// per-session revision covering every edit/deletion: refuse to guess from
/// session.time_updated or from shared database/WAL modification times.
pub(super) fn fingerprint(permit:&SourcePermit)->Result<Option<SourceFingerprint>,Error> {
    Ok(permit.rollout_fingerprint()?.map(|(digest,last_changed_ms)|
        SourceFingerprint{digest,last_changed_ms}))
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
fn native_timestamp(value: &Value) -> Option<chrono::DateTime<chrono::FixedOffset>> {
    value["timestamp"].as_str().and_then(|s|chrono::DateTime::parse_from_rfc3339(s).ok())
}

fn codex_header(first: &Value) -> Result<(Transcript, Option<chrono::DateTime<chrono::FixedOffset>>), Error> {
    if first["type"] != "session_meta" {
        return Err("missing initial session metadata".into());
    }
    let p = &first["payload"];
    let cwd = p["cwd"].as_str().ok_or("missing project scope")?;
    let id = p["id"]
        .as_str()
        .or(p["session_id"].as_str()).filter(|id|!id.is_empty())
        .ok_or("missing session ID")?;
    if p["id"].as_str().is_some_and(|v| v != id)
        || p["session_id"].as_str().is_some_and(|v| v != id)
    {
        return Err("RAG source identity mismatch".into());
    }
    // Immutable point identity is separate from public lexical titles.
    let title = p["title"].as_str().filter(|title| !title.is_empty()).unwrap_or(id);
    let fallback = native_timestamp(first).or_else(|| native_timestamp(p));
    Ok((Transcript {
        id: id.into(),
        title: title.into(),
        cwd: cwd.into(),
        messages: vec![],
    }, fallback))
}

/// Exact stable source identity. A provider's message identifier wins;
/// time/role is the only fallback for older rows without an explicit ID.
/// Preserve sub-millisecond time and refuse duplicate fallback identities,
/// rather than shifting every later point when an earlier row is removed.
fn codex_message_id(p:&Value,role:&str,time:&chrono::DateTime<chrono::FixedOffset>)->Result<String,Error>{
    let mut native=None;
    for key in ["id","message_id"] {
        if let Some(value)=p.get(key).filter(|value|!value.is_null()) {
            let value=value.as_str().filter(|s|!s.is_empty()&&s.len()<=512&&!s.chars().any(char::is_control))
                .ok_or("RAG source message identity unavailable")?;
            if native.is_some_and(|old|old!=value) {return Err("RAG source message identity ambiguous".into());}
            native=Some(value);
        }
    }
    Ok(native.map(str::to_owned).unwrap_or_else(||format!("time:{role}:{}",
        time.to_utc().to_rfc3339_opts(chrono::SecondsFormat::Nanos,true))))
}

fn text_role(message:&Value)->Result<Option<&str>,Error>{
    match message["role"].as_str() {
        Some(role @ ("user"|"assistant"))=>Ok(Some(role)),
        Some("system"|"developer"|"tool"|"function")=>Ok(None),
        _=>Err("RAG source incomplete or malformed".into()),
    }
}

fn codex_messages(body: impl BufRead, t: &mut Transcript,
    fallback: Option<chrono::DateTime<chrono::FixedOffset>>) -> Result<(), Error> {
    let mut ids=BTreeSet::new();
    for line in body.lines() {
        let line=line?;
        if line.trim().is_empty(){continue;}
        // A malformed/truncated row must never masquerade as an actual
        // deletion from a complete source snapshot.
        let r:Value=serde_json::from_str(&line).map_err(|_|"RAG source incomplete or malformed")?;
        let kind=r["type"].as_str().ok_or("RAG source incomplete or malformed")?;
        let p=&r["payload"];
        if kind=="session_meta" {return Err("duplicate session metadata".into());}
        if kind!="response_item" {continue;}
        let item=p["type"].as_str().ok_or("RAG source incomplete or malformed")?;
        if item!="message" {continue;}
        let Some(role)=text_role(p)? else {continue;};
        let time=native_timestamp(&r).or_else(||fallback.clone()).ok_or("RAG source timestamp unavailable")?;
        let id=codex_message_id(p,role,&time)?;
        if !ids.insert(id.clone()){return Err("RAG source message identity ambiguous".into());}
        let mut text=vec![];
        for part in p["content"].as_array().ok_or("RAG source incomplete or malformed")? {
            if let Some(value)=part.get("text") {
                let value=value.as_str().ok_or("RAG source incomplete or malformed")?;
                if !value.is_empty(){text.push(value);}
            } else if !matches!(part["type"].as_str(),Some("input_image"|"output_image"|"image"|"input_audio"|"output_audio"|"audio"|"input_file"|"file")) {
                return Err("RAG source incomplete or malformed".into());
            }
        }
        if !text.is_empty(){t.messages.push(Message{id,role:role.into(),text:text.join("\n"),timestamp_ms:time.timestamp_millis()});}
    }
    Ok(())
}

fn codex(permit: &SourcePermit) -> Result<Transcript, Error> {
    // try_clone shares the underlying file offset on Unix. The serial
    // worker re-verifies the same pinned complete source before effects.
    let mut file = permit.open_file()?;
    file.seek(SeekFrom::Start(0))?;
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
    let duplicates:i64=db.query_row(
        "SELECT count(*) FROM (SELECT id FROM message WHERE session_id=?1 GROUP BY id HAVING count(*)>1 OR id IS NULL)",
        [&id],|r|r.get(0))?;
    if duplicates!=0 {return Err("RAG source message identity ambiguous".into());}
    let mut stmt=db.prepare("SELECT m.id,m.data,coalesce(nullif(m.time_created,0),m.time_updated),p.id,p.data
        FROM message m LEFT JOIN part p ON p.session_id=m.session_id AND p.message_id=m.id
        WHERE m.session_id=?1 ORDER BY m.time_created,m.id,p.time_created,p.id")?;
    let mut rows=stmt.query([&id])?;
    let mut messages:Vec<Message>=vec![];
    let mut part_ids=BTreeSet::new();
    while let Some(r)=rows.next()? {
        let msg_id:String=r.get(0)?;
        if msg_id.is_empty(){return Err("RAG source message identity unavailable".into());}
        let raw:String=r.get(1)?;
        let message:Value=serde_json::from_str(&raw).map_err(|_|"RAG source incomplete or malformed")?;
        let Some(role)=text_role(&message)? else {continue;};
        let part_id:Option<String>=r.get(3)?;
        let raw:Option<String>=r.get(4)?;
        let (part_id,raw)=match (part_id,raw) {
            (None,None)=>continue, // explicitly no part for this message
            (Some(part_id),Some(raw))=>(part_id,raw),
            _=>return Err("RAG source incomplete or malformed".into()),
        };
        if part_id.is_empty()||!part_ids.insert(part_id){return Err("RAG source message identity ambiguous".into());}
        let part:Value=serde_json::from_str(&raw).map_err(|_|"RAG source incomplete or malformed")?;
        let kind=part["type"].as_str().ok_or("RAG source incomplete or malformed")?;
        if kind!="text" {continue;}
        let part=part["text"].as_str().ok_or("RAG source incomplete or malformed")?;
        if let Some(last)=messages.last_mut().filter(|m|m.id==msg_id) {
            last.text.push('\n');last.text.push_str(part);
        } else {
            messages.push(Message{id:msg_id,role:role.into(),timestamp_ms:r.get(2)?,text:part.into()});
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
        assert_eq!(after.messages[0].id, "time:assistant:2026-01-01T00:00:00.000000000Z");
        assert_eq!(after.messages[0].timestamp_ms, 1767225600000);
        assert_eq!(after.messages[1].id, "time:user:2026-01-01T00:01:00.000000000Z");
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
    fn codex_edit_and_deletion_keep_exact_remaining_native_and_fallback_ids() {
        let header=serde_json::json!({"type":"session_meta","payload":{"id":"fixture","cwd":"/synthetic/project"}});
        let first=serde_json::json!({"type":"response_item","timestamp":"2026-01-01T00:00:00.000000001Z","payload":{"type":"message","id":"first","role":"user","content":[{"text":"First message"}]}});
        let middle=serde_json::json!({"type":"response_item","timestamp":"2026-01-01T00:00:00.000000002Z","payload":{"type":"message","role":"user","content":[{"text":"Middle message"}]}});
        let last=serde_json::json!({"type":"response_item","timestamp":"2026-01-01T00:00:00.000000003Z","payload":{"type":"message","message_id":"last","role":"user","content":[{"text":"Last message"}]}});
        let before=parsed_codex(&header,&[first,middle.clone(),last.clone()]).unwrap();
        let mut edited=last;
        edited["payload"]["content"][0]["text"]=serde_json::json!("Edited independently");
        let after=parsed_codex(&header,&[middle.clone(),edited]).unwrap();
        assert_eq!(before.messages[0].id,"first");
        assert_eq!(before.messages[1].id,"time:user:2026-01-01T00:00:00.000000002Z");
        assert_eq!(after.messages[0].id,before.messages[1].id);
        assert_eq!(after.messages[1].id,before.messages[2].id);
        assert_eq!(after.messages[1].text,"Edited independently");
        assert!(parsed_codex(&header,&[middle.clone(),middle]).is_err());
        let conflict=serde_json::json!({"type":"response_item","timestamp":"2026-01-01T00:00:00Z","payload":{"type":"message","id":"one","message_id":"other","role":"user","content":[{"text":"Conflicting identity"}]}});
        assert!(parsed_codex(&header,&[conflict]).is_err());
    }

    #[test]
    fn malformed_rollout_is_not_a_complete_deleted_message_snapshot() {
        let header=serde_json::json!({"type":"session_meta","payload":{"id":"fixture","cwd":"/synthetic/project"}});
        let (mut transcript,fallback)=codex_header(&header).unwrap();
        let body=std::io::Cursor::new(b"{\"type\":\"response_item\",\"timestamp\":\"2026-01-01T00:00:00Z\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"text\":\"Valid synthetic message\"}]}}\n{\"type\":\"response_item\"");
        assert!(codex_messages(body,&mut transcript,fallback).is_err());
        let bad=serde_json::json!({"type":"response_item","timestamp":"2026-01-01T00:00:00Z","payload":{"type":"message","role":"user","content":[{"type":"input_text"}]}});
        assert!(parsed_codex(&header,&[bad]).is_err());
    }

    #[test]
    fn sqlite_indexed_timestamp_is_not_a_complete_transcript_revision() {
        let mut connection=Connection::open_in_memory().unwrap();
        connection.execute_batch("CREATE TABLE session(id TEXT PRIMARY KEY,title TEXT,directory TEXT,time_updated INT);
            CREATE TABLE message(id TEXT PRIMARY KEY,session_id TEXT,data TEXT,time_created INT,time_updated INT);
            CREATE INDEX message_session_updated ON message(session_id,time_updated);
            CREATE TABLE part(id TEXT PRIMARY KEY,session_id TEXT,message_id TEXT,data TEXT,time_created INT);
            CREATE INDEX part_session_message ON part(session_id,message_id);
            INSERT INTO session VALUES('id','fixture','/synthetic/allowed',10);
            INSERT INTO message VALUES('m','id','{\"role\":\"user\"}',1,10);
            INSERT INTO part VALUES('p','id','m','{\"type\":\"text\",\"text\":\"old\"}',1);").unwrap();
        let query="SELECT s.time_updated,(SELECT max(time_updated) FROM message WHERE session_id=s.id) FROM session s WHERE s.id=?1";
        let plan=connection.prepare(&format!("EXPLAIN QUERY PLAN {query}")).unwrap()
            .query_map(["id"],|r|r.get::<_,String>(3)).unwrap()
            .collect::<rusqlite::Result<Vec<_>>>().unwrap();
        assert!(plan.iter().any(|line|line.contains("SEARCH") && line.contains("message_session_updated")));
        assert!(!plan.iter().any(|line|line.contains("SCAN")));
        let version=|db:&Connection|db.query_row(query,["id"],|r|Ok((r.get::<_,i64>(0)?,r.get::<_,i64>(1)?))).unwrap();
        let old=version(&connection);
        let tx=connection.transaction().unwrap();
        let before=sqlite_snapshot(&tx,"id".into(),|_,_|Ok(())).unwrap();
        tx.commit().unwrap();
        connection.execute("UPDATE part SET data=?1 WHERE id='p'",[r#"{"type":"text","text":"new"}"#]).unwrap();
        assert_eq!(old,version(&connection));
        let tx=connection.transaction().unwrap();
        let edited=sqlite_snapshot(&tx,"id".into(),|_,_|Ok(())).unwrap();
        tx.commit().unwrap();
        assert_ne!(before.messages[0].text,edited.messages[0].text);
        connection.execute("DELETE FROM part WHERE id='p'",[]).unwrap();
        assert_eq!(old,version(&connection));
        let tx=connection.transaction().unwrap();
        assert!(sqlite_snapshot(&tx,"id".into(),|_,_|Ok(())).unwrap().messages.is_empty());
    }

    #[test]
    fn malformed_sqlite_text_cannot_silently_remove_previous_message() {
        let mut conn=Connection::open_in_memory().unwrap();
        conn.execute_batch("CREATE TABLE session(id TEXT,title TEXT,directory TEXT);CREATE TABLE message(id TEXT,session_id TEXT,data TEXT,time_created INT,time_updated INT);CREATE TABLE part(id TEXT,session_id TEXT,message_id TEXT,data TEXT,time_created INT);INSERT INTO session VALUES('id','fixture','/synthetic/allowed');INSERT INTO message VALUES('a','id','{\"role\":\"user\"}',1,1);INSERT INTO part VALUES('p','id','a','{broken',1);").unwrap();
        let tx=conn.transaction().unwrap();
        assert!(sqlite_snapshot(&tx,"id".into(),|_,_|Ok(())).is_err());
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
