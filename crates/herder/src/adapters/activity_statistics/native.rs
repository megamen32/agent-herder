//! Sessions of OpenCode and of ZCode, whose database grew from it.
//!
//! OpenCode moved twice: tools were rows of `part`, then lay inside `session_message`, and are now rows
//! of `session_part`. A database may hold sessions of the last two kinds, so both are read.
use super::{
    session::{Event, Session, written},
    store::Store,
    summary::{Progress, Seen, Source},
};
use rusqlite::{Connection, OpenFlags, params};
use serde::Deserialize;
use serde_json::Value;
use std::{path::Path, time::Duration};

struct Tables {
    /// The sessions changed since a time: id, folder, model, created, changed, tokens, and a stamp that
    /// moves with every message. The counts come from indexes, no message is read for them.
    sessions: &'static str,
    /// Messages of a session: kind, time, data.
    messages: &'static str,
    /// Tools of a session that are rows of their own: time, data.
    tools: &'static str,
}

const V2: Tables = Tables {
    sessions: "SELECT id,directory,model,time_created,time_updated,\
        tokens_input+tokens_output+tokens_reasoning+tokens_cache_read+tokens_cache_write,\
        time_updated||':'||(SELECT count(*)||':'||coalesce(max(seq),0) FROM session_message m WHERE m.session_id=s.id)\
        ||':'||(SELECT count(*) FROM session_part p WHERE p.session_id=s.id) \
        FROM session_v2 s WHERE time_updated>=?1 ORDER BY id",
    messages: "SELECT type,time_created,data FROM session_message WHERE session_id=?1 ORDER BY seq",
    tools: "SELECT time_created,data FROM session_part WHERE session_id=?1 AND type='tool'",
};
const V1: Tables = Tables {
    sessions: "SELECT id,directory,NULL,time_created,time_updated,NULL,\
        time_updated||':'||(SELECT count(*) FROM message m WHERE m.session_id=s.id)\
        ||':'||(SELECT count(*) FROM part p WHERE p.session_id=s.id) \
        FROM session s WHERE time_updated>=?1 ORDER BY id",
    messages: "SELECT NULL,time_created,data FROM message WHERE session_id=?1 ORDER BY time_created,id",
    tools: "SELECT time_created,data FROM part WHERE session_id=?1 AND data LIKE '%\"tool\"%'",
};

struct Head {
    id: String,
    cwd: String,
    model: Option<String>,
    created_ms: i64,
    updated_ms: i64,
    tokens: Option<u64>,
    stamp: String,
}

/// The fields of a message that count. Everything else, the outputs of tools above all, is skipped.
#[derive(Default, Deserialize)]
#[serde(default)]
struct Message {
    role: Option<String>,
    #[serde(rename = "modelID", alias = "modelId")]
    model_id: Option<String>,
    model: Value,
    tokens: Value,
    content: Vec<Tool>,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Tool {
    r#type: String,
    #[serde(alias = "tool")]
    name: String,
    state: ToolState,
    time: Value,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ToolState {
    status: String,
    input: Value,
    time: Value,
}

/// Pure: a finished tool as an event. Its time is its end, else the time of its row.
fn finished(tool: &Tool, cwd: &str, row_ms: i64) -> Option<Event> {
    let ended = [&tool.state.time["end"], &tool.time["completed"], &tool.time["created"]];
    (tool.r#type == "tool" && tool.state.status == "completed").then(|| Event {
        at_ms: ended.iter().find_map(|at| at.as_i64()).unwrap_or(row_ms),
        paths: written(&tool.name, &tool.state.input, cwd),
    })
}

/// Pure: a model is a name, or an object with one, or that object as text.
fn model_name(value: &Value) -> Option<String> {
    let named = |value: &Value| ["modelID", "id"].iter().find_map(|key| value[*key].as_str().map(str::to_owned));
    match value {
        Value::String(text) => match serde_json::from_str::<Value>(text) {
            Ok(object @ Value::Object(_)) => named(&object),
            _ => Some(text.clone()),
        },
        other => named(other),
    }
    .filter(|name| !name.is_empty())
}

/// Pure: all tokens of one answer.
fn spent(tokens: &Value) -> Option<u64> {
    let parts = [&tokens["input"], &tokens["output"], &tokens["reasoning"], &tokens["cache"]["read"], &tokens["cache"]["write"]];
    let known: Vec<u64> = parts.iter().filter_map(|part| part.as_u64()).collect();
    tokens["total"].as_u64().or((!known.is_empty()).then(|| known.iter().sum()))
}

/// Pure: a message added to its session. Returns the tokens of an answer.
fn add_message(session: &mut Session, cwd: &str, kind: Option<&str>, at_ms: i64, message: &Message) -> Option<u64> {
    session.seen_at(at_ms);
    if let Some(model) = message.model_id.clone().or_else(|| model_name(&message.model)) {
        session.model = Some(model);
    }
    session.events.extend(message.content.iter().filter_map(|tool| finished(tool, cwd, at_ms)));
    (kind.or(message.role.as_deref()) == Some("assistant")).then(|| spent(&message.tokens)).flatten()
}

fn parse(db: &Connection, tables: &Tables, head: &Head) -> rusqlite::Result<Session> {
    let mut session = Session { model: head.model.clone().and_then(|text| model_name(&Value::String(text))), ..Session::default() };
    session.seen_at(head.created_ms);
    session.seen_at(head.updated_ms);
    let mut answers: Option<u64> = None;
    let mut messages = db.prepare_cached(tables.messages)?;
    let mut rows = messages.query([&head.id])?;
    while let Some(row) = rows.next()? {
        let (kind, at_ms): (Option<String>, i64) = (row.get(0)?, row.get(1)?);
        // A row of an unknown shape still says when the session was alive.
        let message = serde_json::from_str(row.get_ref(2)?.as_str()?).unwrap_or_default();
        if let Some(tokens) = add_message(&mut session, &head.cwd, kind.as_deref(), at_ms, &message) {
            answers = Some(answers.unwrap_or(0) + tokens);
        }
    }
    let mut tools = db.prepare_cached(tables.tools)?;
    let mut rows = tools.query([&head.id])?;
    while let Some(row) = rows.next()? {
        let tool = serde_json::from_str(row.get_ref(1)?.as_str()?).unwrap_or_default();
        session.events.extend(finished(&tool, &head.cwd, row.get(0)?));
    }
    session.tokens = head.tokens.filter(|total| *total > 0).or(answers);
    Ok(session)
}

fn heads(db: &Connection, tables: &Tables, since_ms: i64) -> rusqlite::Result<Vec<Head>> {
    db.prepare(tables.sessions)?
        .query_map(params![since_ms], |row| {
            Ok(Head {
                id: row.get(0)?,
                cwd: row.get(1)?,
                model: row.get(2)?,
                created_ms: row.get(3)?,
                updated_ms: row.get(4)?,
                tokens: row.get(5)?,
                stamp: row.get(6)?,
            })
        })?
        .collect()
}

/// Every session is a read of its own: one long transaction would keep the harness from folding its journal.
fn open(path: &Path, since_ms: i64) -> rusqlite::Result<(Connection, &'static Tables, Vec<Head>)> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    db.busy_timeout(Duration::from_secs(2))?;
    let current = db.query_row("SELECT count(*)=3 FROM sqlite_master WHERE type='table' AND name IN ('session_v2','session_message','session_part')", [], |row| row.get(0))?;
    let tables = if current { &V2 } else { &V1 };
    let heads = heads(&db, tables, since_ms)?;
    Ok((db, tables, heads))
}

pub(super) fn read(source: Source, path: &Path, since_ms: i64, store: &mut Store, progress: &dyn Fn(Progress), each: &mut dyn FnMut(&Session)) -> Seen {
    progress(Progress { harness: source, processed: 0, total: 0 });
    let (db, tables, heads) = match open(path, since_ms) {
        Ok(opened) => opened,
        Err(_) => return Seen::Unavailable("База сессий отсутствует или имеет незнакомое устройство".into()),
    };
    let mut unread = 0;
    for (done, head) in heads.iter().enumerate() {
        progress(Progress { harness: source, processed: done, total: heads.len() });
        match store.session(source, &head.id, &head.stamp, || parse(&db, tables, head).map_err(std::io::Error::other)) {
            Ok(session) => each(&session),
            Err(_) => unread += 1,
        }
    }
    Seen::read(unread, heads.len())
}

#[cfg(test)]
mod unit {
    use super::*;
    use serde_json::json;

    #[test]
    fn models_in_all_their_spellings() {
        for (value, expected) in [
            (json!("glm-5.4"), Some("glm-5.4")),
            (json!({"id": "gpt-6-luna", "providerID": "x"}), Some("gpt-6-luna")),
            (json!("{\"id\":\"gpt-6-luna\",\"providerID\":\"x\"}"), Some("gpt-6-luna")),
            (json!(null), None),
            (json!(""), None),
        ] {
            assert_eq!(model_name(&value).as_deref(), expected, "{value}");
        }
        let zcode: Message = serde_json::from_value(json!({"role": "assistant", "modelId": "GLM-5.4"})).unwrap();
        assert_eq!(zcode.model_id.as_deref(), Some("GLM-5.4"));
    }

    #[test]
    fn only_finished_tools_count() {
        let tool = |status: &str, time: Value| -> Tool {
            serde_json::from_value(json!({"type": "tool", "name": "shell", "executed": false, "time": time,
                "state": {"status": status, "input": {"command": "ls"}}})).unwrap()
        };
        assert_eq!(finished(&tool("completed", json!({"created": 1, "completed": 9})), "/r", 5).unwrap().at_ms, 9);
        assert_eq!(finished(&tool("completed", Value::Null), "/r", 5).unwrap().at_ms, 5);
        assert!(finished(&tool("error", Value::Null), "/r", 5).is_none());
    }
}
