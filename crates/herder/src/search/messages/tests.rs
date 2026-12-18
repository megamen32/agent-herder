use super::{excerpt::*, global::*, legacy::*, ranking::*, read::*, revision::*, types::*, upsert::*};
use rusqlite::{Connection, params};
use std::collections::BTreeSet;

mod observation_tests;
mod search_tests;
mod fts_tests;
mod snippet_tests;
mod global_tests;
mod rank_and_legacy_tests;

fn message(number: u64, text: &str) -> IndexedMessage {
    IndexedMessage {
        message_id: format!("message-{number}"),
        message_no: number,
        role: "assistant".into(),
        text: text.into(),
        finished_at: Some(format!("2026-12-10T12:{:02}:00Z", number % 60)),
        timestamp_ms: None,
        is_final: true,
    }
}

#[cfg(test)]
pub(crate) fn test_connection() -> Connection {
use rusqlite::functions::FunctionFlags;
let connection = Connection::open_in_memory().unwrap();
connection
    .create_scalar_function(
        "herder_writer_version",
        0,
        FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
        |_| Ok(5_i32),
    )
    .unwrap();
connection.execute_batch("CREATE VIRTUAL TABLE session_search_fts USING fts5(session_ref UNINDEXED, content, tokenize='unicode61'); CREATE TABLE session_search_state(session_ref TEXT PRIMARY KEY NOT NULL, snapshot_id TEXT NOT NULL, content_truncated INTEGER NOT NULL CHECK(content_truncated IN (0,1))) STRICT; PRAGMA user_version=4;").unwrap();
connection
    .execute_batch(include_str!("../../store/migration_v4_v5.sql"))
    .unwrap();
connection
}

fn corpus() -> Vec<IndexedMessage> {
    (1..=200).map(|number| {
        let mut item = message(number, &format!("Ordinary fixture text number {number}"));
        item.role = if number % 2 == 0 { "user" } else { "assistant" }.into();
        item.is_final = number % 2 != 0;
        item.text = match number {
            37 => "Русский запрос находит сообщение: восстановление индекса работает.".into(),
            112 => "English search finds the correct message about durable persistence and café.".into(),
            173 => "fn load_session_cache_entry() -> Result<Transcript, Error> { unimplemented!() }".into(),
            _ => item.text,
        };
        item
    }).collect()
}

fn fts_data(connection: &Connection, table: &str) -> Vec<(i64, Vec<u8>)> {
    connection
        .prepare(&format!("SELECT id,block FROM {table}_data ORDER BY id"))
        .unwrap()
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}
