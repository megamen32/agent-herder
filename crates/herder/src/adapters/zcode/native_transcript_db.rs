//! SQLite edge for the complete ZCode transcript. It runs the reads inside one
//! snapshot and hands the rows to the pure builder in `native_transcript`.
use rusqlite::{Connection, types::ValueRef};
use serde_json::{Map, Value, json};

use super::native_transcript::{self as core, Failure, Measure, MessageRow, PartRow};

fn unreadable<E>(_: E) -> Failure {
    Failure::SourceUnreadable
}

/// Reads the persisted current conversation in one read transaction. Nothing is
/// written and no runtime is activated.
pub fn read(db: &Connection, session_id: &str, max_bytes: usize) -> Result<Vec<u8>, Failure> {
    db.execute_batch("BEGIN").map_err(unreadable)?;
    let result = read_snapshot(db, session_id, max_bytes);
    // Read-only snapshot: there is nothing to commit, and no partial data escapes.
    let _ = db.execute_batch("ROLLBACK");
    result
}

fn read_snapshot(db: &Connection, session_id: &str, max_bytes: usize) -> Result<Vec<u8>, Failure> {
    core::check_columns(&session_columns(db)?)?;
    let session = session_row(db, session_id)?;
    let session = core::check_session(session_id, session.as_ref())?;
    let message_size = measure(db, "message", session_id)?;
    let part_size = measure(db, "part", session_id)?;
    core::check_size(message_size, part_size, max_bytes)?;
    let messages = message_rows(db, session_id)?;
    let parts = part_rows(db, session_id)?;
    core::build(
        session_id,
        session,
        &messages,
        &parts,
        (message_size.count, part_size.count),
        max_bytes,
    )
}

fn sql_json(value: ValueRef<'_>) -> Result<Value, Failure> {
    match value {
        ValueRef::Null => Ok(Value::Null),
        ValueRef::Integer(number) => Ok(json!(number)),
        ValueRef::Real(number) => serde_json::Number::from_f64(number)
            .map(Value::Number)
            .ok_or(Failure::RowInvalid),
        ValueRef::Text(bytes) => std::str::from_utf8(bytes)
            .map(|text| json!(text))
            .map_err(|_| Failure::RowInvalid),
        ValueRef::Blob(_) => Err(Failure::RowInvalid),
    }
}

fn session_columns(db: &Connection) -> Result<Vec<String>, Failure> {
    let mut statement = db
        .prepare("PRAGMA table_info(session)")
        .map_err(unreadable)?;
    let names = statement
        .query_map([], |row| row.get::<_, String>(1))
        .map_err(unreadable)?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(unreadable)?;
    Ok(names)
}

fn session_row(db: &Connection, session_id: &str) -> Result<Option<Map<String, Value>>, Failure> {
    let mut statement = db
        .prepare("SELECT * FROM session WHERE id = ?1")
        .map_err(unreadable)?;
    let names: Vec<String> = statement
        .column_names()
        .into_iter()
        .map(str::to_owned)
        .collect();
    let mut rows = statement.query([session_id]).map_err(unreadable)?;
    let Some(row) = rows.next().map_err(unreadable)? else {
        return Ok(None);
    };
    let mut session = Map::new();
    for (index, name) in names.iter().enumerate() {
        let value = sql_json(row.get_ref(index).map_err(unreadable)?)?;
        session.insert(name.clone(), value);
    }
    Ok(Some(session))
}

/// Table is one of the two fixed names below, never caller input.
fn measure(db: &Connection, table: &str, session_id: &str) -> Result<Measure, Failure> {
    let sql = format!(
        "SELECT COUNT(*), COALESCE(SUM(length(CAST(data AS BLOB)) + length(CAST(id AS BLOB))), 0) \
         FROM {table} WHERE session_id = ?1"
    );
    db.query_row(&sql, [session_id], |row| {
        Ok(Measure {
            count: row.get(0)?,
            bytes: row.get(1)?,
        })
    })
    .map_err(unreadable)
}

fn text(row: &rusqlite::Row<'_>, index: usize) -> rusqlite::Result<String> {
    Ok(row.get::<_, Option<String>>(index)?.unwrap_or_default())
}

fn message_rows(db: &Connection, session_id: &str) -> Result<Vec<MessageRow>, Failure> {
    let mut statement = db
        .prepare(
            "SELECT id, session_id, data, sequence, time_created, time_updated FROM message \
             WHERE session_id = ?1 ORDER BY sequence, time_created, id",
        )
        .map_err(unreadable)?;
    let rows = statement
        .query_map([session_id], |row| {
            Ok(MessageRow {
                id: text(row, 0)?,
                session_id: text(row, 1)?,
                data: text(row, 2)?,
                sequence: row.get(3)?,
                time_created: row.get(4)?,
                time_updated: row.get(5)?,
            })
        })
        .map_err(unreadable)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(unreadable)
}

fn part_rows(db: &Connection, session_id: &str) -> Result<Vec<PartRow>, Failure> {
    let mut statement = db
        .prepare(
            "SELECT id, session_id, message_id, data, sequence, time_created, time_updated FROM part \
             WHERE session_id = ?1 ORDER BY message_id, sequence, time_created, id",
        )
        .map_err(unreadable)?;
    let rows = statement
        .query_map([session_id], |row| {
            Ok(PartRow {
                id: text(row, 0)?,
                session_id: text(row, 1)?,
                message_id: text(row, 2)?,
                data: text(row, 3)?,
                sequence: row.get(4)?,
                time_created: row.get(5)?,
                time_updated: row.get(6)?,
            })
        })
        .map_err(unreadable)?;
    rows.collect::<rusqlite::Result<Vec<_>>>()
        .map_err(unreadable)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sql_values_map_to_json_and_blobs_are_refused() {
        assert_eq!(sql_json(ValueRef::Null).unwrap(), Value::Null);
        assert_eq!(sql_json(ValueRef::Integer(7)).unwrap(), json!(7));
        assert_eq!(sql_json(ValueRef::Real(1.5)).unwrap(), json!(1.5));
        assert_eq!(sql_json(ValueRef::Text(b"ok")).unwrap(), json!("ok"));
        assert_eq!(sql_json(ValueRef::Text(&[0xff])), Err(Failure::RowInvalid));
        assert_eq!(sql_json(ValueRef::Blob(&[1])), Err(Failure::RowInvalid));
    }
}
