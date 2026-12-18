use super::*;


/// Search only sessions already authorized by the caller's ACL decision.
///
/// The allowlist is applied in SQLite before both count and pagination. Source
/// coverage is supplied by the caller; any authorized transcript marked
/// truncated also makes the returned coverage partial.
pub fn search_page(
    connection: &Connection,
    query: &str,
    acl_allowed_sessions: &[SessionAddress],
    source_coverage_complete: bool,
    offset: usize,
    limit: NonZeroUsize,
) -> rusqlite::Result<SearchPage> {
    search_page_with_hook(
        connection,
        query,
        acl_allowed_sessions,
        source_coverage_complete,
        offset,
        limit,
        || {},
    )
}

pub(super) fn search_page_with_hook(
    connection: &Connection,
    query: &str,
    acl_allowed_sessions: &[SessionAddress],
    source_coverage_complete: bool,
    offset: usize,
    limit: NonZeroUsize,
    before_hits: impl FnOnce(),
) -> rusqlite::Result<SearchPage> {
    // Respect a caller's existing transaction; otherwise pin a deferred read
    // snapshot for coverage, count and all hits, without taking a write lock.
    let tx = if connection.is_autocommit() {
        Some(rusqlite::Transaction::new_unchecked(
            connection,
            TransactionBehavior::Deferred,
        )?)
    } else {
        None
    };
    let result = search_page_inner(
        connection,
        query,
        acl_allowed_sessions,
        source_coverage_complete,
        offset,
        limit,
        before_hits,
    )?;
    if let Some(tx) = tx {
        tx.commit()?;
    }
    Ok(result)
}

pub(super) fn search_page_inner(
    connection: &Connection,
    query: &str,
    acl_allowed_sessions: &[SessionAddress],
    source_coverage_complete: bool,
    offset: usize,
    limit: NonZeroUsize,
    before_hits: impl FnOnce(),
) -> rusqlite::Result<SearchPage> {
    let allowed_refs = acl_allowed_sessions
        .iter()
        .map(canonical_session_ref)
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let coverage =
        if !source_coverage_complete || has_truncated_allowed_session(connection, &allowed_refs)? {
            SearchCoverage::Partial
        } else {
            SearchCoverage::Complete
        };

    if allowed_refs.is_empty() {
        return Ok(SearchPage {
            hits: Vec::new(),
            total_hits: 0,
            next_offset: None,
            coverage,
        });
    }

    let version: i64 = connection.pragma_query_value(None, "user_version", |row| row.get(0))?;
    if version == 5 {
        let (rows, total_hits) = super::super::messages::global_page(
            connection,
            query,
            &allowed_refs,
            offset,
            limit.get(),
            before_hits,
        )?;
        let hits = rows
            .into_iter()
            .map(|(session_ref, excerpt)| {
                let session = serde_json::from_str(&session_ref).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        session_ref.len(),
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })?;
                Ok(SearchHit { session, excerpt })
            })
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let next_offset = offset
            .checked_add(hits.len())
            .filter(|next| *next < total_hits);
        return Ok(SearchPage {
            hits,
            total_hits,
            next_offset,
            coverage,
        });
    }

    let allowed_json = serde_json::to_string(&allowed_refs)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    let total_hits: i64 = connection.query_row(
        "SELECT count(*) FROM session_search_fts \
         WHERE session_search_fts MATCH ?1 \
           AND session_ref IN (SELECT value FROM json_each(?2))",
        params![query, allowed_json],
        |row| row.get(0),
    )?;
    let total_hits = usize::try_from(total_hits).map_err(|_| {
        rusqlite::Error::InvalidParameterName("search hit count is out of range".into())
    })?;
    let sql_limit = i64::try_from(limit.get()).map_err(|_| {
        rusqlite::Error::InvalidParameterName("search limit is out of range".into())
    })?;
    let sql_offset = i64::try_from(offset).map_err(|_| {
        rusqlite::Error::InvalidParameterName("search offset is out of range".into())
    })?;

    before_hits();

    let mut statement = connection.prepare(
        "SELECT session_ref, snippet(session_search_fts, 1, '‹', '›', '…', 24) \
         FROM session_search_fts \
         WHERE session_search_fts MATCH ?1 \
           AND session_ref IN (SELECT value FROM json_each(?2)) \
         ORDER BY bm25(session_search_fts), session_ref LIMIT ?3 OFFSET ?4",
    )?;
    let rows = statement.query_map(params![query, allowed_json, sql_limit, sql_offset], |row| {
        let session_ref: String = row.get(0)?;
        let session: SessionAddress = serde_json::from_str(&session_ref).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                session_ref.len(),
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?;
        Ok(SearchHit {
            session,
            excerpt: row.get(1)?,
        })
    })?;
    let hits = rows.collect::<rusqlite::Result<Vec<_>>>()?;
    let next_offset = offset
        .checked_add(hits.len())
        .filter(|next| *next < total_hits);

    Ok(SearchPage {
        hits,
        total_hits,
        next_offset,
        coverage,
    })
}
