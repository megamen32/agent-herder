//! Native user message of an admitted synchronous input, read from the local store. Port of
//! the message lookup of TS `zcodeNativeAdmission`. The decision (`receipt`) is pure; the
//! read-only query is the only I/O, and it names the exact native command that was sent.
use rusqlite::{Connection, OpenFlags};
use std::path::Path;

const USER_MESSAGE: &str = "select m.id, (select t.status from turn_usage t where t.session_id=m.session_id
    and t.user_message_id=m.id order by t.started_at desc limit 1) from message m where m.session_id=?1
    and json_valid(m.data) and json_extract(m.data,'$.role')='user' and (json_extract(m.data,'$.anchor.sourceCommandId')=?2
    or json_extract(m.data,'$.metadata.inputIntent.sourceCommandId')=?2
    or json_extract(m.data,'$.metadata.sourceCommandId')=?2) order by m.sequence desc limit 1";

/// Pure decision: a user message whose turn failed, errored or was cancelled gives no receipt.
/// A message with no turn row, or a turn still running, does.
pub fn receipt(found: Option<(String, Option<String>)>) -> Option<String> {
    let (id, status) = found?;
    match status.as_deref() {
        Some("failed" | "error" | "cancelled") => None,
        _ => Some(id),
    }
}

/// The native user message anchored to `command` in `session`, through the pure `receipt`.
/// The store is opened read-only and never written; an unreadable store gives no receipt.
fn lookup(db: &Path, session: &str, command: &str) -> Option<(String, Option<String>)> {
    let conn = Connection::open_with_flags(db, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
    conn.query_row(USER_MESSAGE, [session, command], |row| {
        Ok((row.get::<_, String>(0)?, row.get::<_, Option<String>>(1)?))
    }).ok()
}
pub fn user_message(db: &Path, session: &str, command: &str) -> Option<String> {
    receipt(lookup(db, session, command))
}

/// A correlated TurnFailed already proves admission, not successful execution.
/// Preserve the exact submitted command's native input ID even if its turn
/// row has a failed status. Every other outcome retains the legacy filter.
pub fn user_message_for_outcome(db: &Path, session: &str, command: &str, outcome: &super::Outcome) -> Option<String> {
    if matches!(outcome, super::Outcome::TurnFailed(_)) {
        lookup(db, session, command).map(|(id, _)| id)
    } else {
        user_message(db, session, command)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_receipt_is_kept_unless_the_turn_did_not_succeed() {
        let message = |status: Option<&str>| Some(("m1".to_owned(), status.map(str::to_owned)));
        let cases = [
            (message(Some("completed")), Some("m1")),
            (message(Some("running")), Some("m1")),
            (message(None), Some("m1")),
            (message(Some("failed")), None),
            (message(Some("error")), None),
            (message(Some("cancelled")), None),
            (None, None),
        ];
        for (found, expected) in cases {
            assert_eq!(receipt(found.clone()).as_deref(), expected, "{found:?}");
        }
    }
}
