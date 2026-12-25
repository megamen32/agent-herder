//! History of the databases that grew from OpenCode's. Two generations of tables are in use, and one
//! file can hold both: `session`, `message`, `part`, and `session_v2`, `session_message`, `session_part`.
use super::{Budget, ENTRY_TEXT, Entry, History, MAX_ENTRIES, Meta, TOOL, Window, clip, tool_text};
use rusqlite::{Connection, OpenFlags, OptionalExtension, Row, params};
use std::{collections::BTreeSet, path::Path, time::Duration};

const UNREADABLE: &str = "history_unreadable";

struct Tables {
    session: &'static str,
    /// Messages of a span, oldest first: id, session, time, role.
    heads: &'static str,
    /// The parts of one message: kind, text, tool name, tool input.
    parts: &'static str,
}

/// Broken JSON is an empty part, not a failed answer.
const TABLES: [Tables; 2] = [
    Tables {
        session: "session_v2",
        heads: "SELECT id,session_id,time_created,type FROM session_message \
                WHERE time_created>=?1 AND time_created<?2 AND type IN ('user','assistant') ORDER BY time_created,id LIMIT ?3",
        parts: "SELECT 'text',json_extract(data,'$.text'),NULL,NULL FROM session_message \
                  WHERE id=?1 AND type='user' AND json_valid(data) \
                UNION ALL SELECT json_extract(p.value,'$.type'),json_extract(p.value,'$.text'),json_extract(p.value,'$.name'),json_extract(p.value,'$.state.input') \
                  FROM session_message m, json_each(CASE WHEN json_valid(m.data) THEN m.data ELSE '{}' END,'$.content') p WHERE m.id=?1 AND p.type='object' \
                UNION ALL SELECT type,CASE type WHEN 'text' THEN json_extract(data,'$.text') END,json_extract(data,'$.name'),json_extract(data,'$.state.input') \
                  FROM session_part WHERE message_id=?1 AND type IN ('text','tool') AND json_valid(data)",
    },
    Tables {
        session: "session",
        heads: "SELECT m.id,m.session_id,m.time_created,json_extract(m.data,'$.role') FROM session s CROSS JOIN message m ON m.session_id=s.id \
                WHERE s.time_created<?2 AND s.time_updated>=?1 AND m.time_created>=?1 AND m.time_created<?2 AND json_valid(m.data) \
                ORDER BY m.time_created,m.id LIMIT ?3",
        parts: "SELECT json_extract(data,'$.type'),json_extract(data,'$.text'),json_extract(data,'$.tool'),json_extract(data,'$.state.input') \
                FROM part WHERE message_id=?1 AND json_valid(data) AND json_extract(data,'$.synthetic') IS NOT 1 ORDER BY id",
    },
];

struct Head {
    id: String,
    session: String,
    at_ms: i64,
    role: String,
}

#[derive(Debug, PartialEq)]
pub(super) struct Part {
    pub(super) kind: Option<String>,
    pub(super) text: Option<String>,
    pub(super) name: Option<String>,
    pub(super) input: Option<String>,
}

/// Pure: what a part of a message says, with who says it. Reasoning and the output of tools are left out.
pub(super) fn spoken(role: &str, part: Part) -> Option<(String, String)> {
    let (role, text) = match part.kind.as_deref()? {
        "text" => (role, clip(part.text.as_deref()?, ENTRY_TEXT).to_owned()),
        "tool" => (TOOL, tool_text(part.name.as_deref().unwrap_or(TOOL), part.input.as_deref().unwrap_or(""))),
        _ => return None,
    };
    (!text.trim().is_empty()).then(|| (role.to_owned(), text))
}

fn unreadable<E>(_: E) -> &'static str {
    UNREADABLE
}

fn open(path: &Path) -> Result<Connection, &'static str> {
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(path, flags).map_err(unreadable)?;
    db.busy_timeout(Duration::from_millis(500)).map_err(unreadable)?;
    Ok(db)
}

fn present(db: &Connection) -> Result<Vec<&'static Tables>, &'static str> {
    let mut found = Vec::new();
    for tables in &TABLES {
        let exists = db
            .query_row("SELECT 1 FROM sqlite_master WHERE type='table' AND name=?1", [tables.session], |_| Ok(()))
            .optional()
            .map_err(unreadable)?;
        if exists.is_some() {
            found.push(tables);
        }
    }
    Ok(found)
}

pub(super) fn knows(path: &Path, ids: &[String]) -> Result<bool, &'static str> {
    let db = open(path)?;
    let ids = serde_json::to_string(ids).map_err(unreadable)?;
    for tables in present(&db)? {
        let sql = format!("SELECT EXISTS(SELECT 1 FROM {} WHERE id IN (SELECT value FROM json_each(?1)))", tables.session);
        if db.query_row(&sql, [&ids], |row| row.get(0)).map_err(unreadable)? {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(super) fn read(path: &Path, window: Window, mut budget: Budget) -> Result<History, &'static str> {
    let db = open(path)?;
    let mut history = History::default();
    let mut seen = BTreeSet::new();
    for tables in present(&db)? {
        let heads = heads(&db, tables, window)?;
        // A list that filled the page goes on beyond its last message.
        let mut stopped = (heads.len() == MAX_ENTRIES).then(|| heads.last().map(|head| head.at_ms)).flatten();
        let mut parts = db.prepare(tables.parts).map_err(unreadable)?;
        let mut sessions = BTreeSet::new();
        for head in heads {
            if budget.spent() {
                stopped = Some(head.at_ms);
                break;
            }
            // Sessions of the first generation are copied into the second with their messages.
            if !seen.insert(head.id.clone()) {
                continue;
            }
            let rows = parts
                .query_map([&head.id], |row| part(row))
                .and_then(|rows| rows.collect::<rusqlite::Result<Vec<_>>>())
                .map_err(unreadable)?;
            let entries: Vec<_> = rows
                .into_iter()
                .filter_map(|part| spoken(&head.role, part))
                .map(|(role, text)| Entry { session: head.session.clone(), at_ms: head.at_ms, role, text })
                .collect();
            budget.take(&entries);
            history.entries.extend(entries);
            sessions.insert(head.session);
        }
        name(&db, tables, &sessions, &mut history)?;
        history.stopped_at_ms = [history.stopped_at_ms, stopped].into_iter().flatten().min();
    }
    Ok(history)
}

fn heads(db: &Connection, tables: &Tables, window: Window) -> Result<Vec<Head>, &'static str> {
    db.prepare(tables.heads)
        .and_then(|mut statement| {
            statement
                .query_map(params![window.from_ms, window.to_ms, MAX_ENTRIES as i64], |row| {
                    Ok(Head { id: row.get(0)?, session: row.get(1)?, at_ms: row.get(2)?, role: row.get::<_, Option<String>>(3)?.unwrap_or_default() })
                })?
                .collect()
        })
        .map_err(unreadable)
}

/// A value that is not text, such as a number in place of a name, says nothing.
fn part(row: &Row<'_>) -> rusqlite::Result<Part> {
    let text = |index| Ok::<_, rusqlite::Error>(row.get_ref(index)?.as_str_or_null().ok().flatten().map(str::to_owned));
    Ok(Part { kind: text(0)?, text: text(1)?, name: text(2)?, input: text(3)? })
}

fn name(db: &Connection, tables: &Tables, sessions: &BTreeSet<String>, history: &mut History) -> Result<(), &'static str> {
    let mut statement = db.prepare(&format!("SELECT title,directory FROM {} WHERE id=?1", tables.session)).map_err(unreadable)?;
    for session in sessions {
        let meta = statement
            .query_row([session], |row| Ok(Meta { title: row.get(0)?, cwd: row.get(1)? }))
            .optional()
            .map_err(unreadable)?;
        history.sessions.entry(session.clone()).or_insert_with(|| meta.unwrap_or_default());
    }
    Ok(())
}
