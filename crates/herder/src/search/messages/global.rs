use super::{excerpt::*, query, ranking::*, types::*};
use rusqlite::{Connection, params};
use std::collections::BTreeSet;

/// Existing global search uses the same rows. Boolean operators combine session
/// sets, while phrases and NEAR leaves remain within individual messages.
pub(crate) fn global_page(
    connection: &Connection,
    query: &str,
    allowed_refs: &[String],
    offset: usize,
    limit: usize,
    before_hits: impl FnOnce(),
) -> rusqlite::Result<(Vec<(String, String)>, usize)> {
    let plan = global_plan(query)?;
    let encoded = serde_json::to_string(&plan.terms)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    let allowed = serde_json::to_string(allowed_refs)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    let total: i64 = connection.query_row(
        &format!(
            "{} SELECT count(*) FROM eligible",
            global_ctes(&plan, false)
        ),
        params![encoded, allowed],
        |row| row.get(0),
    )?;
    let total = usize::try_from(total).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let limit = i64::try_from(limit).map_err(|_| rusqlite::Error::InvalidQuery)?;
    let offset = i64::try_from(offset).map_err(|_| rusqlite::Error::InvalidQuery)?;
    before_hits();
    let mut statement = connection.prepare(&format!(
        "{}, ranked AS (SELECT *,row_number() OVER (PARTITION BY session_ref \
         ORDER BY score,rowid,tokenizer,term) AS position FROM candidates \
         WHERE session_ref IN (SELECT session_ref FROM eligible)) \
         SELECT session_ref,rowid,term,tokenizer FROM ranked WHERE position=1 \
         ORDER BY score,session_ref LIMIT ?3 OFFSET ?4",
        global_ctes(&plan, true)
    ))?;
    let rows = statement
        .query_map(params![encoded, allowed, limit, offset], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, bool>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let hits = rows
        .into_iter()
        .map(|(session, rowid, term, trigram)| {
            let table = if trigram {
                Tokenizer::Trigrams
            } else {
                Tokenizer::Words
            }
            .table();
            // Only the selected, bounded page pays for snippet extraction.
            let marked: String = connection.query_row(
                &format!(
                    "SELECT snippet({table},1,char(1),char(2),'…',64) FROM {table} \
             WHERE {table} MATCH ?1 AND rowid=?2 AND session_ref=?3"
                ),
                params![term, rowid, session],
                |row| row.get(0),
            )?;
            Ok((session, bounded_highlight(&marked)))
        })
        .collect::<rusqlite::Result<_>>()?;
    Ok((hits, total))
}

pub(super) fn global_plain_terms(query: &str) -> rusqlite::Result<Vec<String>> {
    let terms=query.split_whitespace().filter(|term| term.chars().any(char::is_alphanumeric))
        .map(quote).collect::<BTreeSet<_>>();
    if terms.is_empty() { return Err(rusqlite::Error::InvalidQuery); }
    Ok(terms.into_iter().collect())
}

pub(super) fn global_parse_error(error: query::ParseError) -> rusqlite::Error {
    match error {
        query::ParseError::Limit => rusqlite::Error::InvalidParameterName(QUERY_LIMIT_CODE.into()),
        query::ParseError::Syntax => rusqlite::Error::InvalidQuery,
    }
}

pub(super) fn global_plan(query: &str) -> rusqlite::Result<query::Plan> {
    if query.chars().count() > 1024 {
        return Err(rusqlite::Error::InvalidParameterName(QUERY_LIMIT_CODE.into()));
    }
    if query.trim().is_empty() || query.contains('\0') {
        return Err(rusqlite::Error::InvalidParameterName(
            "invalid search query".into(),
        ));
    }
    let syntax = query
        .chars()
        .any(|ch| matches!(ch, '"' | '(' | ')' | '*' | '^' | ':' | '{' | '}' | '+'))
        || query
            .split_whitespace()
            .any(|term| matches!(term, "AND" | "OR" | "NOT" | "NEAR"));
    let plan = if syntax {
        query::Plan::parse(query).map_err(global_parse_error)?
    } else {
        query::Plan::all(global_plain_terms(query)?).ok_or(rusqlite::Error::InvalidQuery)?
    };
    if plan.terms.len() > 32 {
        return Err(rusqlite::Error::InvalidParameterName(QUERY_LIMIT_CODE.into()));
    }
    Ok(plan)
}

pub(super) fn global_ctes(plan: &query::Plan, scored: bool) -> String {
    let matching = [Tokenizer::Words, Tokenizer::Trigrams]
        .into_iter()
        .enumerate()
        .map(|(number, tokenizer)| {
            let table = tokenizer.table();
            let score = if scored {
                format!(",f.rowid,bm25({table}) AS score,{number} AS tokenizer")
            } else {
                String::new()
            };
            format!(
                "SELECT f.session_ref,t.term_id,t.term{score} FROM terms t CROSS JOIN {table} f \
                WHERE {table} MATCH t.term AND f.session_ref IN (SELECT value FROM json_each(?2))"
            )
        })
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    format!(
        "WITH terms AS (SELECT CAST(key AS INTEGER) AS term_id,value AS term FROM json_each(?1)), \
         matches AS MATERIALIZED ({matching}), {}",
        plan.session_ctes(scored)
    )
}
