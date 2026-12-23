//! Native user message of an admitted synchronous input, read from the local store. Port of
//! the message lookup of TS `zcodeNativeAdmission`: the message must be anchored to the exact
//! input command, and its turn must not have failed, was errored or was cancelled.
use rusqlite::{Connection, OpenFlags};
use std::path::Path;

const USER_MESSAGE: &str = "select id from message where session_id=?1 and json_valid(data)
    and json_extract(data,'$.role')='user' and (json_extract(data,'$.anchor.sourceCommandId')=?2
    or json_extract(data,'$.metadata.inputIntent.sourceCommandId')=?2
    or json_extract(data,'$.metadata.sourceCommandId')=?2) order by sequence desc limit 1";
const TURN_STATUS: &str = "select status from turn_usage where session_id=?1 and user_message_id=?2
    order by started_at desc limit 1";

/// The native user message id of `input` in `session`, or `None` when it is absent, unreadable
/// or its turn did not succeed. The store is opened read-only and never written.
pub fn user_message(db: &Path, session: &str, input: &str) -> Option<String> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    let id: String = conn
        .query_row(USER_MESSAGE, [session, input], |row| row.get(0))
        .ok()?;
    let status: Option<String> = conn
        .query_row(TURN_STATUS, rusqlite::params![session, id], |row| row.get(0))
        .ok();
    match status.as_deref() {
        Some("failed" | "error" | "cancelled") => None,
        _ => Some(id),
    }
}
