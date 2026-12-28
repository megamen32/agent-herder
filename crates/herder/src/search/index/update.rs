use super::*;

/// Replace one session's FTS document when its complete snapshot ID changes.
///
/// The store migration must provide an FTS5 table named `session_search_fts`
/// with `session_ref UNINDEXED, content` columns, and a table named
/// `session_search_state` with `session_ref PRIMARY KEY, snapshot_id, and
/// content_truncated INTEGER CHECK (content_truncated IN (0,1))` columns.
///
/// `address` is serialized as the complete node/instance/native session
/// identity. `snapshot_id` comes from the transcript snapshot and identifies
/// the complete searchable snapshot; it must not be a native pagination
/// cursor. The supplied `content` is the complete searchable text for that
/// snapshot. This function does not enumerate other sessions.
pub fn update_session(
    connection: &mut Connection,
    address: &SessionAddress,
    snapshot_id: &str,
    content: &str,
    content_truncated: bool,
) -> rusqlite::Result<IndexOutcome> {
    if address.instance.node.0.is_empty()
        || address.instance.instance_id.is_empty()
        || address.native_session_id.is_empty()
    {
        return Err(rusqlite::Error::InvalidParameterName(
            "session address must include node, instance, and native session id".into(),
        ));
    }
    if snapshot_id.is_empty() {
        return Err(rusqlite::Error::InvalidParameterName(
            "snapshot_id must not be empty".into(),
        ));
    }
    let session_ref = canonical_session_ref(address)?;

    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version == 5 {
        return super::super::messages::update_legacy_snapshot_outcome(
            connection,
            &session_ref,
            snapshot_id,
            content,
            content_truncated,
        );
    }

    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let saved_state = transaction
        .query_row(
            "SELECT snapshot_id, content_truncated FROM session_search_state WHERE session_ref = ?1",
            [&session_ref],
            |row| Ok((row.get::<_, String>(0)?, row.get::<_, bool>(1)?)),
        )
        .optional()?;

    let document_exists: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_search_fts WHERE session_ref=?1)",
        [&session_ref],
        |row| row.get(0),
    )?;
    if document_exists
        && saved_state.as_ref().is_some_and(|(saved_id, truncated)| {
            saved_id == snapshot_id && *truncated == content_truncated
        })
    {
        transaction.commit()?;
        return Ok(IndexOutcome::Unchanged);
    }

    transaction.execute(
        "DELETE FROM session_search_fts WHERE session_ref = ?1",
        [&session_ref],
    )?;
    transaction.execute(
        "INSERT INTO session_search_fts (session_ref, content) VALUES (?1, ?2)",
        params![session_ref, content],
    )?;
    transaction.execute(
        "INSERT INTO session_search_state (session_ref, snapshot_id, content_truncated) \
         VALUES (?1, ?2, ?3) ON CONFLICT(session_ref) DO UPDATE SET \
         snapshot_id = excluded.snapshot_id, content_truncated = excluded.content_truncated",
        params![session_ref, snapshot_id, content_truncated],
    )?;
    transaction.commit()?;

    Ok(IndexOutcome::Updated)
}
pub fn canonical_session_ref(address: &SessionAddress) -> rusqlite::Result<String> {
    if address.instance.node.0.is_empty()
        || address.instance.instance_id.is_empty()
        || address.native_session_id.is_empty()
    {
        return Err(rusqlite::Error::InvalidParameterName(
            "session address must include node, instance, and native session id".into(),
        ));
    }
    serde_json::to_string(address)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))
}
