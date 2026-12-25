//! Index one local native session using the existing RAG opt-in and collection.
use herder::rag::{
    indexing::{Document, Message},
    scope::IndexScope,
    VectorIndex,
};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::{
    env,
    fs::File,
    io::{BufRead, BufReader},
    path::PathBuf,
};

type Error = Box<dyn std::error::Error>;
struct Transcript {
    id: String,
    title: String,
    cwd: String,
    messages: Vec<Message>,
}
fn codex(file: PathBuf, expected: &str) -> Result<Transcript, Error> {
    let file = File::open(file)?;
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
    IndexScope::verify_project(expected, cwd)?;
    let mut t = Transcript {
        id: p["id"]
            .as_str()
            .or(p["session_id"].as_str())
            .ok_or("missing session ID")?
            .into(),
        title: p["title"].as_str().unwrap_or("").into(),
        cwd: cwd.into(),
        messages: vec![],
    };
    for line in BufReader::new(initial.into_inner()).lines() {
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
                t.title = herder::rag::scrub(&text)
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
    if t.id.is_empty() {
        return Err("missing session metadata".into());
    }
    if t.title.is_empty() {
        t.title = t.id.clone();
    }
    Ok(t)
}
fn sqlite(harness: &str, id: String, expected: &str) -> Result<Transcript, Error> {
    let (variable, default) = herder::local_owner::owner_enroll::profiles::profile(harness)
        .sqlite
        .ok_or("unknown harness")?;
    let path = env::var_os(variable)
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(env::var_os("HOME").unwrap_or_default()).join(default));
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let cwd: String = db.query_row(
        "SELECT coalesce(directory,'') FROM session WHERE id=?1",
        [&id],
        |r| r.get(0),
    )?;
    IndexScope::verify_project(expected, &cwd)?;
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
    Ok(Transcript {
        id,
        title,
        cwd,
        messages,
    })
}
#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<(), Error> {
    let args: Vec<_> = env::args().skip(1).collect();
    let [harness, source] = args.as_slice() else {
        return Err(
            "usage: herder_rag_index codex ROLLOUT.jsonl | (zcode|opencode) NATIVE_SESSION_ID"
                .into(),
        );
    };
    let scope = IndexScope::configured()?;
    let t = scope.authorize_load(harness, source, |expected| {
        if !herder::rag::indexing::enabled(harness) {
            return Err("indexing paused".into());
        }
        if herder::local_owner::owner_enroll::profiles::profile(harness).rollout {
            codex(source.into(), expected)
        } else {
            sqlite(harness, source.clone(), expected)
        }
    })?;
    let count = VectorIndex::configured()
        .ok_or("embedding settings unavailable")?
        .index(
            &scope,
            &Document {
                harness,
                source,
                id: &t.id,
                title: &t.title,
                directory: &t.cwd,
            },
            t.messages,
        )
        .await?;
    println!(
        "{}",
        serde_json::json!({"harness":harness,"session_id":t.id,"indexed":count})
    );
    Ok(())
}
