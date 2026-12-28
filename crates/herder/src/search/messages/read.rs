use super::{excerpt::*, ranking::*, types::*};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior};
use std::collections::BTreeSet;

pub fn search(
    connection: &Connection,
    session_ref: &str,
    query: &str,
    limit: usize,
    around: usize,
) -> Result<Vec<SearchHit>, Error> {
    if !(1..=MAX_LIMIT).contains(&limit) || around > MAX_AROUND {
        return Err(Error::InvalidBounds);
    }
    let terms = literal_terms(query)?;
    let terms = terms
        .iter()
        .map(|term| quote(term))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect::<Vec<_>>();
    let transaction = connection
        .is_autocommit()
        .then(|| rusqlite::Transaction::new_unchecked(connection, TransactionBehavior::Deferred))
        .transpose()?;
    let exists: bool = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_search_messages WHERE session_ref=?1 \
         AND message_no>0 AND length(trim(content))>0)",
        [session_ref],
        |row| row.get(0),
    )?;
    if !exists {
        return Err(Error::IndexEmpty);
    }
    let candidates = query_messages(connection, session_ref, &terms, limit)?;
    let hits = candidates
        .into_iter()
        .take(limit)
        .map(|candidate| {
            Ok(SearchHit {
                message_no: candidate.message_no,
                role: candidate.role,
                score: candidate.score,
                snippet: bounded_highlight(&candidate.marked),
                context: neighbors(connection, session_ref, candidate.message_no, around)?,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    if let Some(transaction) = transaction {
        transaction.commit()?;
    }
    Ok(hits)
}

/// One indexed SELECT, including the answer text. Completion timestamps remain
/// nullable; the caller must have classified finality from native evidence.
pub fn last_assistant(
    connection: &Connection,
    session_ref: &str,
) -> Result<Option<LastAssistant>, Error> {
    Ok(connection
        .query_row(
            "SELECT message_no,content,finished_at FROM session_search_messages \
         WHERE session_ref=?1 AND message_no>0 AND role='assistant' AND is_final=1 \
         AND length(trim(content))>0 ORDER BY message_no DESC LIMIT 1",
            [session_ref],
            |row| {
                Ok(LastAssistant {
                    message_no: row.get(0)?,
                    text: row.get(1)?,
                    finished_at: row.get(2)?,
                })
            },
        )
        .optional()?)
}
