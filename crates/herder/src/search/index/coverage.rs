use super::*;


#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CoverageSource { LegacyFts, MessageRows }

pub(super) fn coverage_source(version: i64) -> CoverageSource {
    if version == 5 { CoverageSource::MessageRows } else { CoverageSource::LegacyFts }
}

pub(super) fn coverage_sql(source: CoverageSource) -> &'static str {
    match source {
        CoverageSource::LegacyFts =>
            "SELECT EXISTS(SELECT 1 FROM json_each(?1) AS allowed \
             LEFT JOIN session_search_state AS state ON state.session_ref=allowed.value \
             WHERE state.session_ref IS NULL OR state.content_truncated = 1 \
                 OR (NOT EXISTS(SELECT 1 FROM session_search_fts AS f WHERE f.session_ref=allowed.value) \
                     AND NOT (?2=5 AND state.snapshot_id GLOB (?3||'*'))))",
        CoverageSource::MessageRows =>
            "SELECT EXISTS(SELECT 1 FROM json_each(?1) AS allowed \
             LEFT JOIN session_search_state AS state ON state.session_ref=allowed.value \
             WHERE state.session_ref IS NULL OR state.content_truncated = 1 \
                 OR CASE WHEN ?2=5 AND state.snapshot_id GLOB (?3||'*') THEN 0 \
                         ELSE NOT EXISTS(SELECT 1 FROM session_search_messages AS m \
                             INDEXED BY session_search_message_order WHERE m.session_ref=allowed.value) END)",
    }
}

pub(super) fn has_truncated_allowed_session(
    connection: &Connection,
    allowed_refs: &[String],
) -> rusqlite::Result<bool> {
    if allowed_refs.is_empty() {
        return Ok(false);
    }
    let allowed_json = serde_json::to_string(allowed_refs)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    connection.query_row(
        coverage_sql(coverage_source(version)),
        params![allowed_json, version, super::super::messages::COMPLETE_REVISION],
        |row| row.get(0),
    )
}
