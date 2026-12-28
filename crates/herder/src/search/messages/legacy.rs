use super::types::*;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

/// Compatibility for opaque native exports in the same corpus. Once messages
/// are known, an old whole-transcript observation cannot replace their rows.
pub(super) fn legacy_update_action(
    normalized_rows: bool,
    normalized_complete: bool,
    identical: bool,
) -> crate::search::index::IndexOutcome {
    if normalized_rows || normalized_complete {
        crate::search::index::IndexOutcome::Skipped
    } else if identical {
        crate::search::index::IndexOutcome::Unchanged
    } else {
        crate::search::index::IndexOutcome::Updated
    }
}

pub(super) fn opaque_source_matches(saved_revision: &str, source_snapshot_id: &str) -> bool {
    saved_revision == source_snapshot_id
        || saved_revision.strip_prefix(OPAQUE_REVISION)
            .and_then(|encoded| serde_json::from_str::<(String,String)>(encoded).ok())
            .is_some_and(|(source, _)| source == source_snapshot_id)
}

pub(super) fn encode_opaque_revision(source_snapshot_id: &str, write_token: &str) -> String {
    format!("{OPAQUE_REVISION}{}",serde_json::json!([source_snapshot_id,write_token]))
}

pub(crate) fn update_legacy_snapshot_outcome(
    connection: &mut Connection,
    session_ref: &str,
    snapshot_id: &str,
    content: &str,
    truncated: bool,
) -> rusqlite::Result<crate::search::index::IndexOutcome> {
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let normalized: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_search_messages WHERE session_ref=?1 AND message_no>0)",
        [session_ref], |row| row.get(0))?;
    let saved: Option<(String, bool, Option<String>)> = transaction.query_row(
        "SELECT s.snapshot_id,s.content_truncated,m.content FROM session_search_state s \
         LEFT JOIN session_search_messages m ON m.session_ref=s.session_ref AND m.message_no=0 \
         WHERE s.session_ref=?1",
        [session_ref], |row| Ok((row.get(0)?,row.get(1)?,row.get(2)?))).optional()?;
    let complete = saved.as_ref().is_some_and(|(revision, _, _)| revision.starts_with(COMPLETE_REVISION));
    let same = saved.as_ref().is_some_and(|(revision, old_truncated, old_content)| {
        opaque_source_matches(revision, snapshot_id)
            && *old_truncated == truncated && old_content.as_deref() == Some(content)
    });
    let outcome = legacy_update_action(normalized, complete, same);
    if outcome == crate::search::index::IndexOutcome::Updated {
        transaction.execute(
            "INSERT INTO session_search_messages(session_ref,message_id,message_no,role,content,is_final) \
             VALUES(?1,'@legacy',0,'legacy',?2,0) ON CONFLICT(session_ref,message_id) \
             DO UPDATE SET content=excluded.content WHERE content IS NOT excluded.content",
            params![session_ref, content])?;
        let token: String = transaction.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?;
        let revision = encode_opaque_revision(snapshot_id, &token);
        transaction.execute(
            "INSERT INTO session_search_state(session_ref,snapshot_id,content_truncated) VALUES(?1,?2,?3) \
             ON CONFLICT(session_ref) DO UPDATE SET snapshot_id=excluded.snapshot_id,content_truncated=excluded.content_truncated",
            params![session_ref, revision, truncated])?;
    }
    transaction.commit()?;
    Ok(outcome)
}

#[cfg(test)]
pub(super) fn update_legacy_snapshot(
    connection: &mut Connection,
    session_ref: &str,
    snapshot_id: &str,
    content: &str,
    truncated: bool,
) -> rusqlite::Result<bool> {
    update_legacy_snapshot_outcome(connection, session_ref, snapshot_id, content, truncated)
        .map(|outcome| outcome == crate::search::index::IndexOutcome::Updated)
}
