use super::{excerpt::*, types::*};
use rusqlite::{Connection, params};

#[derive(Clone, Copy)]
pub(super) enum Tokenizer {
    Words,
    Trigrams,
}

impl Tokenizer {
    pub(super) fn table(self) -> &'static str {
        match self {
            Self::Words => "session_search_fts",
            Self::Trigrams => "session_search_trigrams",
        }
    }
}

pub(super) struct Candidate {
    pub(super) message_no: u64,
    pub(super) role: String,
    pub(super) score: f64,
    pub(super) marked: String,
}

pub(super) fn message_rank_expression(_table: &str) -> String {
    // The local byte length includes NUL and requires no marked text or corpus
    // statistics. All query terms have already matched this same message.
    "1.0 * length(CAST(m.content AS BLOB))".into()
}

pub(super) fn message_query_sql() -> String {
    let matching = [Tokenizer::Words, Tokenizer::Trigrams]
        .into_iter()
        .enumerate()
        .map(|(tokenizer, kind)| {
            let table = kind.table();
            format!("SELECT m.rowid,t.term_id,t.term,{tokenizer} AS tokenizer \
                FROM terms t CROSS JOIN {table} f JOIN session_search_messages m ON m.rowid=f.rowid \
                WHERE {table} MATCH t.term AND m.session_ref=?2 AND m.message_no>0")
        })
        .collect::<Vec<_>>()
        .join(" UNION ALL ");
    let rank = message_rank_expression(Tokenizer::Words.table());
    // First intersect row IDs across all terms. A compact, message-local score
    // is computed once per eligible row; only the selected page needs snippets.
    format!(
        "WITH terms AS (SELECT CAST(key AS INTEGER) AS term_id,value AS term FROM json_each(?1)), \
         matches AS MATERIALIZED ({matching}), \
         eligible AS MATERIALIZED (SELECT rowid FROM matches GROUP BY rowid HAVING count(DISTINCT term_id)=?3), \
         chosen AS (SELECT *,row_number() OVER (PARTITION BY rowid ORDER BY tokenizer,term_id) AS position \
             FROM matches WHERE rowid IN (SELECT rowid FROM eligible)) \
         SELECT m.rowid,m.message_no,m.role,{rank} AS score,chosen.term,chosen.tokenizer \
         FROM chosen JOIN session_search_messages m ON m.rowid=chosen.rowid WHERE position=1 \
         ORDER BY score,m.message_no,m.rowid LIMIT ?4")
}

pub(super) fn query_messages(
    connection: &Connection,
    session_ref: &str,
    terms: &[String],
    limit: usize,
) -> rusqlite::Result<Vec<Candidate>> {
    let encoded = serde_json::to_string(terms)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
    let mut statement = connection.prepare(&message_query_sql())?;
    let rows = statement
        .query_map(
            params![encoded, session_ref, terms.len() as i64, limit as i64],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, u64>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, f64>(3)?,
                    row.get::<_, String>(4)?,
                    row.get::<_, bool>(5)?,
                ))
            },
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    rows.into_iter().map(|(rowid, message_no, role, score, term, trigram)| {
        let table = if trigram { Tokenizer::Trigrams } else { Tokenizer::Words }.table();
        let marked = connection.query_row(
            &format!("SELECT snippet({table},1,char(1),char(2),'…',64) FROM {table} WHERE {table} MATCH ?1 AND rowid=?2 AND session_ref=?3"),
            params![term, rowid, session_ref], |row| row.get(0))?;
        Ok(Candidate { message_no, role, score, marked })
    }).collect()
}

pub(super) fn neighbors(
    connection: &Connection,
    session_ref: &str,
    message_no: u64,
    around: usize,
) -> rusqlite::Result<Vec<MessageExcerpt>> {
    if around == 0 {
        return Ok(Vec::new());
    }
    let mut result = Vec::new();
    for (comparison, order) in [("<", "DESC"), (">", "ASC")] {
        let mut statement = connection.prepare(&format!(
            "SELECT message_no,role,substr(content,1,?4) FROM session_search_messages \
             WHERE session_ref=?1 AND message_no>0 AND message_no{comparison}?2 \
             ORDER BY message_no {order} LIMIT ?3"
        ))?;
        let rows = statement
            .query_map(
                params![
                    session_ref,
                    message_no,
                    around as i64,
                    (SNIPPET_CHARS + 1) as i64
                ],
                |row| {
                    Ok(MessageExcerpt {
                        message_no: row.get(0)?,
                        role: row.get(1)?,
                        snippet: plain_excerpt(&row.get::<_, String>(2)?),
                    })
                },
            )?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        result.extend(rows);
    }
    result.sort_by_key(|row| row.message_no);
    Ok(result)
}
