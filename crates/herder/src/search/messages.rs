//! Message queries and incremental writes over the existing v5 search corpus.
//! Normalization and ACL decisions belong to the caller; this module never reads
//! a native transcript or opens/migrates the authority database.

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[path = "messages_query.rs"]
mod query;

#[path = "messages_order.rs"]
mod order;
#[path = "messages_phrase.rs"]
mod phrase;

#[cfg(test)]
#[path = "postreview_storage_tests.rs"]
mod postreview_storage_tests;

pub const MAX_LIMIT: usize = 20;
pub const MAX_AROUND: usize = 3;
pub const SNIPPET_CHARS: usize = 400;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct IndexedMessage {
    pub message_id: String,
    pub message_no: u64,
    pub role: String,
    pub text: String,
    pub finished_at: Option<String>,
    pub timestamp_ms: Option<i64>,
    pub is_final: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct IndexUpdate {
    pub inserted: usize,
    pub updated: usize,
    pub unchanged: usize,
    pub deleted: usize,
    pub state_changed: bool,
}

impl IndexUpdate {
    pub fn changed(&self) -> usize {
        (self.inserted + self.updated + self.deleted).max(usize::from(self.state_changed))
    }
}

pub(crate) const COMPLETE_REVISION: &str = "messages:v2:complete:";
const PARTIAL_REVISION: &str = "messages:v2:partial:";
const OPAQUE_REVISION: &str = "opaque:v1:";
pub(crate) const QUERY_LIMIT_CODE: &str = "search_query_limit_exceeded";

/// A compare token from before native I/O, bound to the canonical session.
/// Normalized and opaque v5 writes both carry a per-change token; a native
/// source snapshot identifier alone cannot distinguish an A→B→A transition.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ObservationRevision {
    session_ref: String,
    snapshot_id: Option<String>,
}

pub fn observation_revision(
    connection: &Connection,
    session_ref: &str,
) -> Result<ObservationRevision, Error> {
    let snapshot_id = connection
        .query_row(
            "SELECT snapshot_id FROM session_search_state WHERE session_ref=?1",
            [session_ref],
            |row| row.get(0),
        )
        .optional()?;
    Ok(ObservationRevision {
        session_ref: session_ref.into(),
        snapshot_id,
    })
}

pub fn check_observation_revision(
    connection: &Connection,
    session_ref: &str,
    expected: &ObservationRevision,
) -> Result<(), Error> {
    if observation_revision(connection, session_ref)? != *expected {
        return Err(Error::StaleObservation);
    }
    Ok(())
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Numbering {
    pub next_message_no: u64,
    pub known: BTreeMap<String, u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct MessageExcerpt {
    pub message_no: u64,
    pub role: String,
    pub snippet: String,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct SearchHit {
    pub message_no: u64,
    pub role: String,
    /// UTF-8 byte length of this eligible message; smaller messages rank first.
    pub score: f64,
    pub snippet: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub context: Vec<MessageExcerpt>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct LastAssistant {
    pub message_no: u64,
    pub text: String,
    /// None means the source proved completion but supplied no timestamp.
    pub finished_at: Option<String>,
}

#[derive(Debug)]
pub enum Error {
    IndexEmpty,
    InvalidQuery,
    InvalidBounds,
    InvalidMessage,
    StaleObservation,
    Sqlite(rusqlite::Error),
}

impl Error {
    pub fn code(&self) -> &'static str {
        match self {
            Self::IndexEmpty => "index_empty",
            Self::InvalidQuery => "invalid_query",
            Self::InvalidBounds => "invalid_arguments",
            Self::InvalidMessage => "invalid_message",
            Self::StaleObservation => "stale_index_observation",
            Self::Sqlite(_) => "search_index_unavailable",
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(self.code())
    }
}

impl std::error::Error for Error {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Sqlite(error) => Some(error),
            _ => None,
        }
    }
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        Self::Sqlite(error)
    }
}

pub fn numbering(
    connection: &Connection,
    session_ref: &str,
    message_ids: &[String],
) -> Result<Numbering, Error> {
    let maximum: u64 = connection.query_row(
        "SELECT COALESCE(max(message_no),0) FROM session_search_messages WHERE session_ref=?1",
        [session_ref],
        |row| row.get(0),
    )?;
    let encoded = serde_json::to_string(message_ids).map_err(|_| Error::InvalidMessage)?;
    let mut statement = connection.prepare(
        "SELECT message_id,message_no FROM session_search_messages WHERE session_ref=?1 \
         AND message_no>0 AND message_id IN (SELECT value FROM json_each(?2))",
    )?;
    let known = statement
        .query_map(params![session_ref, encoded], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(Numbering {
        next_message_no: maximum
            .checked_add(1)
            .filter(|n| *n <= i64::MAX as u64)
            .ok_or(Error::InvalidMessage)?,
        known,
    })
}

/// Upsert a partial observation. Stable IDs preserve rows outside this batch.
pub fn upsert_messages(
    connection: &mut Connection,
    session_ref: &str,
    messages: &[IndexedMessage],
) -> Result<IndexUpdate, Error> {
    upsert_observation(connection, session_ref, messages, false, false, None)
}

/// Apply an authoritative complete observation. Missing IDs and the migrated
/// legacy snapshot are removed in the same transaction, without rebuilding FTS.
pub fn upsert_complete_messages(
    connection: &mut Connection,
    session_ref: &str,
    messages: &[IndexedMessage],
) -> Result<IndexUpdate, Error> {
    upsert_observation(connection, session_ref, messages, true, false, None)
}

fn validate_messages(
    session_ref: &str,
    messages: &[IndexedMessage],
    allow_unassigned: bool,
) -> Result<(), Error> {
    let mut ids = BTreeSet::new();
    let mut numbers = BTreeSet::new();
    if session_ref.is_empty()
        || messages.iter().any(|message| {
            message.message_id.is_empty()
                || message.message_id == "@legacy"
                || (message.message_no == 0 && !allow_unassigned)
                || message.message_no > i64::MAX as u64
                || message.role.is_empty()
                || !ids.insert(&message.message_id)
                || (message.message_no != 0 && !numbers.insert(message.message_no))
        })
    {
        return Err(Error::InvalidMessage);
    }
    Ok(())
}

/// A native ordered window may reconcile positions allocated by a sparse
/// summary. Zero marks an unassigned row in the full native ID order; only
/// positions confirmed by the planner can be written. The ordinary upsert
/// remains strict about conflicting ordinals.
pub fn upsert_ordered_observation(
    connection: &mut Connection,
    session_ref: &str,
    messages: &[IndexedMessage],
    complete: bool,
    force_partial: bool,
    expected: Option<&ObservationRevision>,
) -> Result<IndexUpdate, Error> {
    upsert_observation_impl(connection, session_ref, messages, complete, force_partial, expected, true)
}

pub fn upsert_observation(
    connection: &mut Connection,
    session_ref: &str,
    messages: &[IndexedMessage],
    complete: bool,
    force_partial: bool,
    expected: Option<&ObservationRevision>,
) -> Result<IndexUpdate, Error> {
    upsert_observation_impl(connection, session_ref, messages, complete, force_partial, expected, false)
}

fn upsert_observation_impl(
    connection: &mut Connection,
    session_ref: &str,
    messages: &[IndexedMessage],
    complete: bool,
    force_partial: bool,
    expected: Option<&ObservationRevision>,
    ordered: bool,
) -> Result<IndexUpdate, Error> {
    let unassigned_window = ordered
        && !complete
        && messages.iter().any(|message| message.message_no == 0);
    validate_messages(session_ref, messages, unassigned_window)?;
    if !complete && messages.is_empty() && !force_partial {
        return Ok(IndexUpdate::default());
    }
    let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(expected) = expected {
        check_observation_revision(&transaction, session_ref, expected)?;
    }
    let saved: Option<(String, bool)> = transaction
        .query_row(
            "SELECT snapshot_id,content_truncated FROM session_search_state WHERE session_ref=?1",
            [session_ref],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let had_normalized_rows: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_search_messages WHERE session_ref=?1 AND message_no>0)",
        [session_ref], |row| row.get(0)
    )?;
    if !complete && messages.is_empty() && saved.is_none() {
        return Ok(IndexUpdate::default());
    }
    let order_plan = if ordered && !complete && !messages.is_empty() {
        let numbers = serde_json::to_string(&messages.iter().map(|message| message.message_no).collect::<Vec<_>>())
            .map_err(|_| Error::InvalidMessage)?;
        let mut statement = transaction.prepare(
            "SELECT message_id,message_no FROM session_search_messages WHERE session_ref=?1 \
             AND message_no IN (SELECT value FROM json_each(?2))")?;
        let occupied = statement.query_map(params![session_ref, numbers], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<Vec<(String, u64)>>>()?;
        if unassigned_window || order::required(&occupied, messages) {
            let mut statement = transaction.prepare(
                "SELECT message_id,message_no FROM session_search_messages WHERE session_ref=?1 \
                 AND message_no>0 ORDER BY message_no,message_id")?;
            let saved_order = statement.query_map([session_ref], |row| Ok((row.get(0)?, row.get(1)?)))?
                .collect::<rusqlite::Result<Vec<(String, u64)>>>()?;
            Some(order::reconcile(&saved_order, messages))
        } else { None }
    } else { None };
    if let Some(plan) = &order_plan {
        validate_messages(session_ref, &plan.messages, false)?;
    }
    let force_partial = force_partial || order_plan.as_ref().is_some_and(|plan| plan.force_partial);
    let messages = order_plan.as_ref().map_or(messages, |plan| plan.messages.as_slice());
    let mut stats = IndexUpdate::default();
    if let Some(plan) = &order_plan {
        for (id, number) in &plan.shifts {
            stats.updated += transaction.execute(
                "UPDATE session_search_messages SET message_no=?3 WHERE session_ref=?1 AND message_id=?2",
                params![session_ref, id, number])?;
        }
    }
    for message in messages {
        let is_final = message.is_final && !message.text.trim().is_empty();
        let unchanged = transaction.query_row(
            "SELECT message_no=?3 AND role=?4 AND content=?5 AND finished_at IS ?6 AND timestamp_ms IS ?7 AND is_final=?8 \
             FROM session_search_messages WHERE session_ref=?1 AND message_id=?2",
            params![session_ref, message.message_id, message.message_no, message.role,
                message.text, message.finished_at, message.timestamp_ms, is_final],
            |row| row.get::<_, bool>(0)).optional()?;
        if unchanged == Some(true) {
            stats.unchanged += 1;
            continue;
        }
        transaction.execute(
            "INSERT INTO session_search_messages(session_ref,message_id,message_no,role,content,finished_at,timestamp_ms,is_final) \
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8) ON CONFLICT(session_ref,message_id) DO UPDATE SET \
             message_no=excluded.message_no,role=excluded.role,content=excluded.content,\
             finished_at=excluded.finished_at,timestamp_ms=excluded.timestamp_ms,is_final=excluded.is_final",
            params![session_ref, message.message_id, message.message_no, message.role,
                message.text, message.finished_at, message.timestamp_ms, is_final])?;
        if unchanged.is_some() {
            stats.updated += 1;
        } else {
            stats.inserted += 1;
        }
    }
    let deleted = if complete {
        let ids = serde_json::to_string(
            &messages
                .iter()
                .map(|message| &message.message_id)
                .collect::<Vec<_>>(),
        )
        .map_err(|_| Error::InvalidMessage)?;
        transaction.execute(
            "DELETE FROM session_search_messages WHERE session_ref=?1 \
             AND (message_no=0 OR message_id NOT IN (SELECT value FROM json_each(?2)))",
            params![session_ref, ids],
        )?
    } else {
        0
    };
    // Ordinals may be swapped inside the transaction, but must be unambiguous
    // when it commits. Only touched ordinals need checking on a partial batch.
    let mut touched_numbers = messages.iter().map(|message| message.message_no).collect::<Vec<_>>();
    if let Some(plan) = &order_plan {
        touched_numbers.extend(plan.shifts.iter().map(|(_, number)| *number));
    }
    let numbers = serde_json::to_string(&touched_numbers).map_err(|_| Error::InvalidMessage)?;
    let duplicates: bool = transaction.query_row(
        "SELECT EXISTS(SELECT 1 FROM session_search_messages \
         WHERE session_ref=?1 AND message_no IN (SELECT value FROM json_each(?2)) \
         GROUP BY message_no HAVING count(*)>1)",
        params![session_ref, numbers],
        |row| row.get(0),
    )?;
    if duplicates {
        return Err(Error::InvalidMessage);
    }
    // A legacy or old ambiguous revision cannot establish normalized coverage.
    // A partial page can retain a full base only when it adds no unseen rows.
    // Appended native projections may omit reasoning or other intermediate rows.
    let preserves_full = !force_partial
        && had_normalized_rows
        && stats.inserted == 0
        && saved.as_ref().is_some_and(|(revision, truncated)| {
            !*truncated && revision.starts_with(COMPLETE_REVISION)
        });
    let truncated = !complete && !preserves_full;
    let prefix = if truncated {
        PARTIAL_REVISION
    } else {
        COMPLETE_REVISION
    };
    stats.deleted = deleted;
    stats.state_changed = saved.as_ref().is_none_or(|(revision, old_truncated)| {
        *old_truncated != truncated || !revision.starts_with(prefix)
    });
    if stats.changed() > 0 {
        // A revision is allocated only after a real change. Reads and repeated
        // identical snapshots preserve it, so existing pagination stays stable.
        transaction.execute(
            "INSERT INTO session_search_state(session_ref,snapshot_id,content_truncated) \
             VALUES(?1,?3||lower(hex(randomblob(16))),?2) ON CONFLICT(session_ref) \
             DO UPDATE SET snapshot_id=excluded.snapshot_id,content_truncated=excluded.content_truncated",
            params![session_ref, truncated, prefix])?;
    }
    transaction.commit()?;
    Ok(stats)
}

/// Compatibility for opaque native exports in the same corpus. Once messages
/// are known, an old whole-transcript observation cannot replace their rows.
fn legacy_update_action(
    normalized_rows: bool,
    normalized_complete: bool,
    identical: bool,
) -> super::index::IndexOutcome {
    if normalized_rows || normalized_complete {
        super::index::IndexOutcome::Skipped
    } else if identical {
        super::index::IndexOutcome::Unchanged
    } else {
        super::index::IndexOutcome::Updated
    }
}

fn opaque_source_matches(saved_revision: &str, source_snapshot_id: &str) -> bool {
    saved_revision == source_snapshot_id
        || saved_revision.strip_prefix(OPAQUE_REVISION)
            .and_then(|encoded| serde_json::from_str::<(String,String)>(encoded).ok())
            .is_some_and(|(source, _)| source == source_snapshot_id)
}

fn encode_opaque_revision(source_snapshot_id: &str, write_token: &str) -> String {
    format!("{OPAQUE_REVISION}{}",serde_json::json!([source_snapshot_id,write_token]))
}

pub(crate) fn update_legacy_snapshot_outcome(
    connection: &mut Connection,
    session_ref: &str,
    snapshot_id: &str,
    content: &str,
    truncated: bool,
) -> rusqlite::Result<super::index::IndexOutcome> {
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
    if outcome == super::index::IndexOutcome::Updated {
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
fn update_legacy_snapshot(
    connection: &mut Connection,
    session_ref: &str,
    snapshot_id: &str,
    content: &str,
    truncated: bool,
) -> rusqlite::Result<bool> {
    update_legacy_snapshot_outcome(connection, session_ref, snapshot_id, content, truncated)
        .map(|outcome| outcome == super::index::IndexOutcome::Updated)
}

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

/// Date-filtered excerpts for the existing transcript search. Bounds are Unix
/// milliseconds, lower inclusive and upper exclusive. Unknown timestamps never
/// satisfy a date filter; legacy raw rows use the existing legacy decoder.
pub fn dated_excerpt(
    connection: &Connection,
    session_ref: &str,
    query: &str,
    from_ms: Option<i64>,
    to_ms: Option<i64>,
) -> rusqlite::Result<Option<String>> {
    if !phrase::valid_phrase(query) { return Err(rusqlite::Error::InvalidQuery); }
    let expression = quote(query.trim());
    let mut best: Option<(f64, String)> = None;
    for tokenizer in [Tokenizer::Words, Tokenizer::Trigrams] {
        let table = tokenizer.table();
        let candidate = connection
            .query_row(
                &format!(
                    "SELECT bm25({table}),m.content \
             FROM {table} JOIN session_search_messages m ON m.rowid={table}.rowid \
             WHERE {table} MATCH ?1 AND m.session_ref=?2 AND m.message_no>0 \
             AND m.role IN ('user','assistant') AND m.timestamp_ms IS NOT NULL \
             AND (?3 IS NULL OR m.timestamp_ms>=?3) AND (?4 IS NULL OR m.timestamp_ms<?4) \
             ORDER BY bm25({table}),m.message_no LIMIT 1"
                ),
                params![expression, session_ref, from_ms, to_ms],
                |row| Ok((row.get::<_, f64>(0)?, row.get::<_, String>(1)?)),
            )
            .optional()?;
        if let Some(candidate) = candidate
            && best.as_ref().is_none_or(|old| candidate.0 < old.0)
        {
            best = Some(candidate);
        }
    }
    Ok(best.map(|(_, text)| scrubbed_dated_excerpt(&text, query)))
}
/// Sanitize the complete selected message before cropping or adding markers.
/// Neither a cropped credential prefix nor inserted markup may defeat scrub.
fn scrubbed_dated_excerpt(text: &str, query: &str) -> String {
    let clean = crate::rag::scrub(text);
    let needle = query.trim().to_lowercase();
    if needle.is_empty() {
        return plain_excerpt(&clean);
    }
    let lower = clean.to_lowercase();
    let Some(start) = lower.find(&needle) else {
        return plain_excerpt(&clean);
    };
    let end = start + needle.len();
    let mut normalized = 0;
    let mut original_start = None;
    let mut original_end = None;
    for (offset, character) in clean.char_indices() {
        let next = normalized + character.to_lowercase().map(char::len_utf8).sum::<usize>();
        if normalized <= start && start < next {
            original_start = Some(offset);
        }
        if normalized < end && end <= next {
            original_end = Some(offset + character.len_utf8());
            break;
        }
        normalized = next;
    }
    let (Some(start), Some(end)) = (original_start, original_end) else {
        return plain_excerpt(&clean);
    };
    bounded_highlight(&format!(
        "{}\u{1}{}\u{2}{}",
        &clean[..start],
        &clean[start..end],
        &clean[end..]
    ))
}

#[derive(Clone, Copy)]
enum Tokenizer {
    Words,
    Trigrams,
}

impl Tokenizer {
    fn table(self) -> &'static str {
        match self {
            Self::Words => "session_search_fts",
            Self::Trigrams => "session_search_trigrams",
        }
    }
}

struct Candidate {
    message_no: u64,
    role: String,
    score: f64,
    marked: String,
}

fn message_rank_expression(_table: &str) -> String {
    // The local byte length includes NUL and requires no marked text or corpus
    // statistics. All query terms have already matched this same message.
    "1.0 * length(CAST(m.content AS BLOB))".into()
}

fn message_query_sql() -> String {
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

fn query_messages(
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

fn neighbors(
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

fn literal_terms(query: &str) -> Result<Vec<&str>, Error> {
    if query.chars().count() > 1024 || query.contains('\0') {
        return Err(Error::InvalidQuery);
    }
    let terms: Vec<_> = query
        .split_whitespace()
        .filter(|term| term.chars().any(char::is_alphanumeric))
        .collect();
    if terms.is_empty() || terms.len() > 32 {
        return Err(Error::InvalidQuery);
    }
    Ok(terms)
}
fn quote(term: &str) -> String {
    format!("\"{}\"", term.replace('"', "\"\""))
}

fn plain_excerpt(text: &str) -> String {
    let mut chars: Vec<_> = text.chars().take(SNIPPET_CHARS + 1).collect();
    if chars.len() > SNIPPET_CHARS {
        chars.truncate(SNIPPET_CHARS - 1);
        chars.push('…');
    }
    chars.into_iter().collect()
}

/// Crop around an actual FTS hit, counting Unicode scalar values and preserving
/// balanced highlight markers, even when a surrounding token is very long.
fn bounded_highlight(marked: &str) -> String {
    let mut active = false;
    let chars: Vec<_> = marked
        .chars()
        .filter_map(|ch| match ch {
            '\u{1}' => {
                active = true;
                None
            }
            '\u{2}' => {
                active = false;
                None
            }
            _ => Some((ch, active)),
        })
        .collect();
    let anchor = chars.iter().position(|(_, marked)| *marked).unwrap_or(0);
    let start = anchor.saturating_sub((SNIPPET_CHARS - 4) / 3);
    let mut output = String::new();
    let mut count = 0;
    if start > 0 {
        output.push('…');
        count += 1;
    }
    let mut highlighted = false;
    let mut consumed = start;
    for &(ch, marked) in &chars[start..] {
        let toggle = usize::from(marked != highlighted);
        let reserve = usize::from(marked) + usize::from(consumed + 1 < chars.len());
        if count + toggle + 1 + reserve > SNIPPET_CHARS {
            break;
        }
        if marked != highlighted {
            output.push(if marked { '‹' } else { '›' });
            count += 1;
            highlighted = marked;
        }
        output.push(ch);
        count += 1;
        consumed += 1;
    }
    if highlighted {
        output.push('›');
    }
    if consumed < chars.len() {
        output.push('…');
    }
    output
}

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

fn global_plain_terms(query: &str) -> rusqlite::Result<Vec<String>> {
    let terms=query.split_whitespace().filter(|term| term.chars().any(char::is_alphanumeric))
        .map(quote).collect::<BTreeSet<_>>();
    if terms.is_empty() { return Err(rusqlite::Error::InvalidQuery); }
    Ok(terms.into_iter().collect())
}

fn global_parse_error(error: query::ParseError) -> rusqlite::Error {
    match error {
        query::ParseError::Limit => rusqlite::Error::InvalidParameterName(QUERY_LIMIT_CODE.into()),
        query::ParseError::Syntax => rusqlite::Error::InvalidQuery,
    }
}

fn global_plan(query: &str) -> rusqlite::Result<query::Plan> {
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

fn global_ctes(plan: &query::Plan, scored: bool) -> String {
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
        .execute_batch(include_str!("../store/migration_v4_v5.sql"))
        .unwrap();
    connection
}

#[cfg(test)]
mod tests {
    use super::*;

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

    #[test]
    fn stale_complete_observation_cannot_remove_a_newer_committed_tail() {
        let mut connection = test_connection();
        let first = vec![message(1, "first")];
        upsert_complete_messages(&mut connection, "session-a", &first).unwrap();
        let old_read = observation_revision(&connection, "session-a").unwrap();
        let new_read = old_read.clone();
        upsert_observation(
            &mut connection,
            "session-a",
            &[message(1, "first"), message(2, "new tail")],
            true,
            false,
            Some(&new_read),
        )
        .unwrap();
        let saved = observation_revision(&connection, "session-a").unwrap();
        assert!(matches!(
            upsert_observation(
                &mut connection,
                "session-a",
                &first,
                true,
                false,
                Some(&old_read)
            ),
            Err(Error::StaleObservation)
        ));
        assert_eq!(
            observation_revision(&connection, "session-a").unwrap(),
            saved
        );
        assert_eq!(
            last_assistant(&connection, "session-a")
                .unwrap()
                .unwrap()
                .message_no,
            2
        );
    }

    #[test]
    fn invalid_observation_keeps_coverage_revision_and_rows_atomic() {
        let mut connection = test_connection();
        upsert_complete_messages(
            &mut connection,
            "session-a",
            &[message(1, "first"), message(2, "second")],
        )
        .unwrap();
        let saved = observation_revision(&connection, "session-a").unwrap();
        let mut collision = message(3, "rollbackmarker");
        collision.message_no = 2;
        for rows in [
            vec![message(3, "duplicate"), message(3, "duplicate")],
            vec![collision],
        ] {
            assert!(matches!(
                upsert_observation(&mut connection, "session-a", &rows, false, true, None),
                Err(Error::InvalidMessage)
            ));
            assert_eq!(
                observation_revision(&connection, "session-a").unwrap(),
                saved
            );
            let (count, partial): (i64, bool) = connection.query_row("SELECT (SELECT count(*) FROM session_search_messages WHERE session_ref='session-a'),content_truncated FROM session_search_state WHERE session_ref='session-a'", [], |row| Ok((row.get(0)?, row.get(1)?))).unwrap();
            assert_eq!((count, partial), (2, false));
            assert!(
                search(&connection, "session-a", "rollbackmarker", 5, 0)
                    .unwrap()
                    .is_empty()
            );
        }
    }

    #[test]
    fn partial_normalized_rows_never_inherit_legacy_or_empty_completeness() {
        for empty_base in [false, true] {
            let mut connection = test_connection();
            if empty_base {
                upsert_complete_messages(&mut connection, "session-a", &[]).unwrap();
            } else {
                update_legacy_snapshot(
                    &mut connection,
                    "session-a",
                    "legacy-full",
                    "legacy text",
                    false,
                )
                .unwrap();
            }
            upsert_messages(&mut connection, "session-a", &[message(1, "observed tail")]).unwrap();
            assert!(connection.query_row("SELECT content_truncated FROM session_search_state WHERE session_ref='session-a'", [], |row| row.get::<_, bool>(0)).unwrap());
        }
        let mut connection = test_connection();
        let rows = [message(1, "known full")];
        upsert_complete_messages(&mut connection, "session-a", &rows).unwrap();
        let saved = observation_revision(&connection, "session-a").unwrap();
        assert_eq!(
            upsert_messages(&mut connection, "session-a", &rows)
                .unwrap()
                .changed(),
            0
        );
        assert_eq!(
            observation_revision(&connection, "session-a").unwrap(),
            saved
        );
        let first_empty = upsert_complete_messages(&mut connection, "session-a", &[]).unwrap();
        assert_eq!(first_empty.deleted, 1);
        assert!(first_empty.changed() > 0);
        assert_eq!(
            upsert_complete_messages(&mut connection, "session-a", &[])
                .unwrap()
                .changed(),
            0
        );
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

    #[test]
    fn finds_russian_english_and_identifier_in_200_messages() {
        let mut connection = test_connection();
        let stats = upsert_complete_messages(&mut connection, "session-a", &corpus()).unwrap();
        assert_eq!(stats.inserted, 200);
        for (query, expected) in [
            ("восстановление", 37),
            ("durable persistence", 112),
            ("cafe", 112),
            ("load_session_cache_entry", 173),
            ("ssion_ca", 173),
        ] {
            let hits = search(&connection, "session-a", query, 5, 1).unwrap();
            assert_eq!(hits.len(), 1, "query {query}");
            assert_eq!(hits[0].message_no, expected, "query {query}");
            assert!(hits[0].snippet.contains('‹'));
            assert!(hits[0].snippet.chars().count() <= SNIPPET_CHARS);
            assert!(hits[0].score.is_finite());
            assert_eq!(hits[0].context.len(), 2);
        }
    }

    #[test]
    fn message_terms_combine_word_and_substring_hits_before_limiting() {
        let mut connection = test_connection();
        let mut rows = (1..=40)
            .map(|number| message(number, "go go go go go"))
            .collect::<Vec<_>>();
        rows.push(message(41, "go xx_cache_suffix"));
        rows.push(message(42, "xx_cache_suffix only"));
        upsert_complete_messages(&mut connection, "session-a", &rows).unwrap();
        for limit in [1, 5, 20] {
            let hits = search(&connection, "session-a", "go che_suf", limit, 0).unwrap();
            assert_eq!(
                hits.iter().map(|hit| hit.message_no).collect::<Vec<_>>(),
                [41]
            );
        }
        upsert_complete_messages(
            &mut connection,
            "split",
            &[message(1, "go"), message(2, "xx_cache_suffix")],
        )
        .unwrap();
        assert!(
            search(&connection, "split", "go che_suf", 5, 0)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn repeated_boolean_terms_do_not_multiply_scored_evidence() {
        let mut connection = test_connection();
        upsert_complete_messages(&mut connection, "session-a", &[message(1, "alpha beta")])
            .unwrap();
        let count = |query: &str| {
            let plan = global_plan(query).unwrap();
            let encoded = serde_json::to_string(&plan.terms).unwrap();
            connection
                .query_row(
                    &format!(
                        "{} SELECT count(*) FROM candidates",
                        global_ctes(&plan, true)
                    ),
                    params![encoded, "[\"session-a\"]"],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap()
        };
        let single = count("alpha");
        assert!(single > 0);
        for repeats in [2, 4, 40] {
            assert_eq!(count(&vec!["alpha"; repeats].join(" OR ")), single);
        }
        assert!(
            count("alpha OR beta") > single,
            "distinct positive terms keep evidence"
        );
        assert_eq!(
            count("alpha NOT beta"),
            0,
            "negative branches cannot supply evidence"
        );
    }

    #[test]
    fn normalized_dated_excerpt_scrubs_before_highlighting_and_cropping() {
        let mut connection = test_connection();
        let synthetic = "fixture_secret_value";
        let text = format!(
            "{} password={synthetic} needle retained",
            "prefix ".repeat(100)
        );
        let mut item = message(1, &text);
        item.timestamp_ms = Some(1500);
        upsert_complete_messages(&mut connection, "session-a", &[item]).unwrap();
        let excerpt = dated_excerpt(&connection, "session-a", "needle", Some(1000), Some(2000))
            .unwrap()
            .unwrap();
        assert!(excerpt.contains("‹needle›"), "{excerpt}");
        assert!(excerpt.contains("[redacted]"), "{excerpt}");
        assert!(!excerpt.contains(synthetic));
        assert!(excerpt.chars().count() <= SNIPPET_CHARS);
        let secret_match =
            dated_excerpt(&connection, "session-a", synthetic, Some(1000), Some(2000))
                .unwrap()
                .unwrap();
        assert!(!secret_match.contains(synthetic));
        assert_eq!(
            scrubbed_dated_excerpt("İstanbul NEEDLE", "needle"),
            "İstanbul ‹NEEDLE›"
        );
    }

    #[test]
    fn final_answer_skips_intermediate_tool_and_empty_messages() {
        let mut connection = test_connection();
        let mut rows = vec![
            message(1, "Finished first answer"),
            message(2, "Still thinking"),
            message(3, "Tool output"),
            message(4, "   "),
            message(5, "Final without source timestamp"),
            message(6, "More commentary"),
        ];
        rows[1].is_final = false;
        rows[2].role = "tool".into();
        rows[4].finished_at = None;
        rows[5].is_final = false;
        upsert_messages(&mut connection, "session-a", &rows).unwrap();
        assert_eq!(
            last_assistant(&connection, "session-a").unwrap(),
            Some(LastAssistant {
                message_no: 5,
                text: "Final without source timestamp".into(),
                finished_at: None
            })
        );
        assert_eq!(last_assistant(&connection, "missing").unwrap(), None);
        let plan: Vec<String> = connection.prepare("EXPLAIN QUERY PLAN SELECT message_no,content,finished_at FROM session_search_messages WHERE session_ref=?1 AND message_no>0 AND role='assistant' AND is_final=1 AND length(trim(content))>0 ORDER BY message_no DESC LIMIT 1").unwrap()
            .query_map(["session-a"], |row| row.get(3)).unwrap().collect::<rusqlite::Result<_>>().unwrap();
        assert!(
            plan.iter()
                .any(|line| line.contains("session_search_last_assistant"))
        );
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

    #[test]
    fn unchanged_and_metadata_only_updates_do_not_rewrite_fts() {
        let mut connection = test_connection();
        let mut rows = corpus();
        upsert_complete_messages(&mut connection, "session-a", &rows).unwrap();
        let changes = connection.total_changes();
        let words = fts_data(&connection, "session_search_fts");
        let trigrams = fts_data(&connection, "session_search_trigrams");
        let stats = upsert_complete_messages(&mut connection, "session-a", &rows).unwrap();
        assert_eq!(
            stats,
            IndexUpdate {
                inserted: 0,
                updated: 0,
                unchanged: 200,
                ..IndexUpdate::default()
            }
        );
        assert_eq!(connection.total_changes(), changes);
        rows[198].finished_at = None;
        let stats = upsert_messages(&mut connection, "session-a", &rows[198..199]).unwrap();
        assert_eq!(stats.updated, 1);
        assert_eq!(fts_data(&connection, "session_search_fts"), words);
        assert_eq!(fts_data(&connection, "session_search_trigrams"), trigrams);
        rows[198].text = "brandnewneedle".into();
        upsert_messages(&mut connection, "session-a", &rows[198..199]).unwrap();
        assert_eq!(
            search(&connection, "session-a", "brandnewneedle", 5, 0).unwrap()[0].message_no,
            199
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT count(*) FROM session_search_messages WHERE session_ref='session-a'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            200
        );
    }

    #[test]
    fn full_snapshot_can_renumber_without_fts_rewrites_and_remove_deleted_rows() {
        let mut connection = test_connection();
        let mut rows = vec![message(1, "first"), message(2, "second")];
        upsert_messages(&mut connection, "session-a", &rows).unwrap();
        let words = fts_data(&connection, "session_search_fts");
        rows[0].message_no = 2;
        rows[1].message_no = 1;
        upsert_complete_messages(&mut connection, "session-a", &rows).unwrap();
        assert_eq!(fts_data(&connection, "session_search_fts"), words);
        assert_eq!(
            last_assistant(&connection, "session-a")
                .unwrap()
                .unwrap()
                .text,
            "first"
        );
        upsert_complete_messages(&mut connection, "session-a", &rows[0..1]).unwrap();
        assert!(
            search(&connection, "session-a", "second", 5, 0)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn legacy_snapshot_is_never_returned_as_a_message() {
        let mut connection = test_connection();
        connection.execute("INSERT INTO session_search_messages(session_ref,message_id,message_no,role,content,is_final) VALUES('session-a','@legacy',0,'legacy','private legacy marker',0)", []).unwrap();
        assert!(matches!(
            search(&connection, "session-a", "legacy", 5, 0),
            Err(Error::IndexEmpty)
        ));
        upsert_messages(
            &mut connection,
            "session-a",
            &[message(1, "normal message")],
        )
        .unwrap();
        assert!(
            search(&connection, "session-a", "legacy", 5, 0)
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            connection
                .query_row(
                    "SELECT count(*) FROM session_search_messages WHERE message_no=0",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            1
        );
        upsert_complete_messages(
            &mut connection,
            "session-a",
            &[message(1, "normal message")],
        )
        .unwrap();
        assert_eq!(
            connection
                .query_row(
                    "SELECT count(*) FROM session_search_messages WHERE message_no=0",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            0
        );
    }

    #[test]
    fn snippets_and_neighbors_are_bounded_and_keep_unicode_match() {
        let mut connection = test_connection();
        let long = format!("{} find_needle {}", "я".repeat(900), "я".repeat(900));
        upsert_messages(
            &mut connection,
            "session-a",
            &[message(1, &long), message(2, &long), message(3, &long)],
        )
        .unwrap();
        let hits = search(&connection, "session-a", "find_needle", 1, 3).unwrap();
        assert_eq!(hits.len(), 1);
        assert!(hits[0].snippet.contains("find"));
        assert!(hits[0].snippet.contains('‹'));
        assert!(hits[0].snippet.chars().count() <= SNIPPET_CHARS);
        assert!(
            hits[0]
                .context
                .iter()
                .all(|row| row.snippet.chars().count() <= SNIPPET_CHARS)
        );
        assert!(
            search(&connection, "session-a", "missing", 5, 0)
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn malformed_query_is_literal_and_sessions_stay_isolated() {
        let mut connection = test_connection();
        upsert_messages(&mut connection, "session-a", &[message(1, "safe marker")]).unwrap();
        upsert_messages(
            &mut connection,
            "session-b",
            &[message(1, "private secret")],
        )
        .unwrap();
        assert!(
            search(&connection, "session-a", "secret", 5, 0)
                .unwrap()
                .is_empty()
        );
        for query in ["\" OR secret", "* -", "NEAR(foo)", "{content}:secret"] {
            let result = search(&connection, "session-a", query, 5, 0);
            assert!(
                matches!(result, Ok(ref rows) if rows.is_empty())
                    || matches!(result, Err(Error::InvalidQuery))
            );
        }
        assert!(matches!(
            search(&connection, "session-a", " ", 5, 0),
            Err(Error::InvalidQuery)
        ));
        assert!(matches!(
            search(&connection, "session-a", "safe", 0, 0),
            Err(Error::InvalidBounds)
        ));
        assert!(matches!(
            search(&connection, "session-a", "safe", 5, 4),
            Err(Error::InvalidBounds)
        ));
    }

    #[test]
    fn duplicate_ids_or_numbers_are_rejected_atomically() {
        let mut connection = test_connection();
        let first = message(1, "first");
        let mut second = message(2, "second");
        second.message_no = 1;
        assert!(matches!(
            upsert_messages(
                &mut connection,
                "session-a",
                &[first.clone(), second.clone()]
            ),
            Err(Error::InvalidMessage)
        ));
        second.message_no = 2;
        second.message_id = first.message_id.clone();
        assert!(matches!(
            upsert_messages(&mut connection, "session-a", &[first, second]),
            Err(Error::InvalidMessage)
        ));
        assert_eq!(
            connection
                .query_row("SELECT count(*) FROM session_search_messages", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            0
        );
    }

    #[test]
    fn global_search_counts_sessions_and_plain_and_can_cross_messages() {
        let mut connection = test_connection();
        upsert_complete_messages(
            &mut connection,
            "session-a",
            &[
                message(1, "alpha first"),
                message(2, "beta second"),
                message(3, "alpha repeated"),
            ],
        )
        .unwrap();
        upsert_complete_messages(&mut connection, "session-b", &[message(1, "alpha only")])
            .unwrap();
        upsert_complete_messages(
            &mut connection,
            "hidden",
            &[message(1, "alpha beta private")],
        )
        .unwrap();
        let allowed = vec!["session-a".into(), "session-b".into()];
        let (hits, total) = global_page(&connection, "alpha beta", &allowed, 0, 5, || {}).unwrap();
        assert_eq!(total, 1);
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].0, "session-a");
        assert!(hits[0].1.contains('‹'));
        assert_eq!(
            global_page(&connection, "alpha", &allowed, 0, 1, || {})
                .unwrap()
                .1,
            2
        );
        assert_eq!(
            global_page(&connection, "alpha OR beta", &allowed, 0, 5, || {})
                .unwrap()
                .1,
            2
        );
        assert_eq!(
            global_page(&connection, "\"alpha beta\"", &allowed, 0, 5, || {})
                .unwrap()
                .1,
            0
        );
        let (hits, total) =
            global_page(&connection, "alpha AND beta", &allowed, 0, 5, || {}).unwrap();
        assert_eq!(total, 1);
        assert_eq!(hits[0].0, "session-a");
        let (hits, total) =
            global_page(&connection, "alpha NOT beta", &allowed, 0, 5, || {}).unwrap();
        assert_eq!(total, 1);
        assert_eq!(hits[0].0, "session-b");
        let (hits, total) = global_page(
            &connection,
            "(alpha OR gamma) AND beta",
            &allowed,
            0,
            5,
            || {},
        )
        .unwrap();
        assert_eq!(total, 1);
        assert_eq!(hits[0].0, "session-a");
    }

    #[test]
    fn global_boolean_sets_match_document_reference_and_keep_positive_snippets() {
        let mut connection = test_connection();
        connection.execute_batch("CREATE VIRTUAL TABLE expected_global USING fts5(session_ref UNINDEXED, content, tokenize='unicode61 remove_diacritics 2')").unwrap();
        let corpus: &[(&str, &[&str])] = &[
            (
                "session-a",
                &["alpha first", "beta second", "error occurred", "rollback"],
            ),
            ("session-b", &["alpha only"]),
            ("session-c", &["gamma first", "beta second"]),
            ("session-d", &["alpha", "gamma", "delta"]),
            ("session-e", &["error occurred rollback"]),
            ("session-f", &["alpha", "beta", "gamma"]),
            ("hidden", &["alpha beta gamma delta"]),
        ];
        for (session, texts) in corpus {
            let rows = texts
                .iter()
                .enumerate()
                .map(|(index, text)| message(index as u64 + 1, text))
                .collect::<Vec<_>>();
            upsert_complete_messages(&mut connection, session, &rows).unwrap();
            connection
                .execute(
                    "INSERT INTO expected_global(session_ref,content) VALUES(?1,?2)",
                    params![session, texts.join("\n")],
                )
                .unwrap();
        }
        let allowed = corpus
            .iter()
            .filter(|(session, _)| *session != "hidden")
            .map(|(session, _)| (*session).to_owned())
            .collect::<Vec<_>>();
        let encoded = serde_json::to_string(&allowed).unwrap();
        for query in [
            "alpha AND beta",
            "alpha NOT beta",
            "(alpha OR gamma) AND beta",
            "alpha OR gamma AND beta",
            "alpha NOT beta gamma",
            "alpha AND beta NOT gamma",
            "(alpha OR gamma) NOT (beta OR delta)",
            "alpha NOT (beta NOT gamma)",
            "alpha NOT beta NOT gamma",
            "\"error occurred\" rollback",
            "\"error\" + \"occurred\" AND rollback",
            "content:(alpha AND beta)",
            "{content}:(alpha OR gamma) NOT -session_ref:beta",
            "alp* AND beta",
            "\"AND\" OR gamma",
            "(alpha AND beta) OR (gamma NOT delta)",
        ] {
            let mut statement = connection.prepare(
                "SELECT session_ref FROM expected_global WHERE expected_global MATCH ?1 AND session_ref IN (SELECT value FROM json_each(?2))",
            ).unwrap();
            let expected = statement
                .query_map(params![query, encoded], |row| row.get::<_, String>(0))
                .unwrap()
                .collect::<rusqlite::Result<BTreeSet<_>>>()
                .unwrap();
            let (hits, total) = global_page(&connection, query, &allowed, 0, 20, || {}).unwrap();
            assert_eq!(total, expected.len(), "query {query}");
            assert_eq!(
                hits.into_iter()
                    .map(|(session, _)| session)
                    .collect::<BTreeSet<_>>(),
                expected,
                "query {query}"
            );
        }
        let (hits, _) = global_page(
            &connection,
            "(alpha NOT beta) OR gamma",
            &allowed,
            0,
            20,
            || {},
        )
        .unwrap();
        let snippet = &hits
            .iter()
            .find(|(session, _)| session == "session-f")
            .unwrap()
            .1;
        assert!(snippet.contains("‹gamma›"), "{snippet}");
        assert!(
            !snippet.contains("alpha") && !snippet.contains("beta"),
            "{snippet}"
        );
        let (first, total) =
            global_page(&connection, "alpha AND beta", &allowed, 0, 1, || {}).unwrap();
        let (second, next_total) =
            global_page(&connection, "alpha AND beta", &allowed, 1, 1, || {}).unwrap();
        assert_eq!((total, next_total), (2, 2));
        assert_eq!(first.len(), 1);
        assert_eq!(second.len(), 1);
        assert_ne!(first[0].0, second[0].0);
    }

    #[test]
    fn global_phrase_and_near_remain_message_local_and_parser_is_bounded() {
        let mut connection = test_connection();
        upsert_complete_messages(
            &mut connection,
            "split",
            &[message(1, "alpha"), message(2, "beta")],
        )
        .unwrap();
        upsert_complete_messages(&mut connection, "together", &[message(1, "alpha beta")]).unwrap();
        let allowed = vec!["split".into(), "together".into()];
        for query in ["\"alpha beta\"", "NEAR(alpha beta, 2)", "alpha + beta"] {
            let (hits, total) = global_page(&connection, query, &allowed, 0, 5, || {}).unwrap();
            assert_eq!(total, 1, "query {query}");
            assert_eq!(hits[0].0, "together", "query {query}");
        }
        for query in ["alpha AND".to_owned(), "a OR ".repeat(128)] {
            assert!(
                matches!(
                    global_page(&connection, &query, &allowed, 0, 5, || {}),
                    Err(rusqlite::Error::InvalidQuery)
                ),
                "{query}"
            );
        }
        let nested = format!("{}alpha{}", "(".repeat(65), ")".repeat(65));
        assert!(
            matches!(
                global_page(&connection, &nested, &allowed, 0, 5, || {}),
                Err(rusqlite::Error::InvalidParameterName(code)) if code == QUERY_LIMIT_CODE
            ),
            "nesting must retain the distinct resource-limit error"
        );
    }

    #[test]
    fn migrated_snapshot_ids_remain_opaque_even_with_a_v5_complete_prefix() {
        use rusqlite::functions::FunctionFlags;
        use super::super::index::IndexOutcome;
        let mut connection = Connection::open_in_memory().unwrap();
        connection.create_scalar_function(
            "herder_writer_version", 0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(4_i32),
        ).unwrap();
        connection.execute_batch("PRAGMA user_version=3;").unwrap();
        connection.execute_batch(include_str!("../store/migration_v3_v4.sql")).unwrap();
        let sources = [
            "messages:v2:complete:legacy",
            "opaque:v1:[\"source\",\"token\"]",
            "legacy\0with\"quote",
        ];
        for (number, source) in sources.iter().enumerate() {
            let session = format!("legacy-{number}");
            connection.execute(
                "INSERT INTO session_search_fts(session_ref,content) VALUES(?1,'oldraw')",
                [&session],
            ).unwrap();
            connection.execute(
                "INSERT INTO session_search_state VALUES(?1,?2,0)",
                params![session, source],
            ).unwrap();
        }
        let migration = connection.transaction().unwrap();
        migration.execute_batch(include_str!("../store/migration_v4_v5.sql")).unwrap();
        migration.commit().unwrap();
        connection.create_scalar_function(
            "herder_writer_version", 0,
            FunctionFlags::SQLITE_UTF8 | FunctionFlags::SQLITE_DETERMINISTIC,
            |_| Ok(5_i32),
        ).unwrap();
        for (number, source) in sources.iter().enumerate() {
            let session = format!("legacy-{number}");
            let saved = observation_revision(&connection, &session).unwrap();
            let revision = saved.snapshot_id.as_deref().unwrap();
            assert!(revision.starts_with(OPAQUE_REVISION), "v4 ID must be encoded as opaque");
            assert!(opaque_source_matches(revision, source), "source ID must round-trip");
            assert_eq!(update_legacy_snapshot_outcome(
                &mut connection, &session, source, "oldraw", false,
            ).unwrap(), IndexOutcome::Unchanged);
            assert_eq!(update_legacy_snapshot_outcome(
                &mut connection, &session, source, "newraw", false,
            ).unwrap(), IndexOutcome::Updated);
            assert_eq!(global_page(&connection, "oldraw", &[session.clone()], 0, 20, || {}).unwrap().1, 0);
            assert_eq!(global_page(&connection, "newraw", &[session], 0, 20, || {}).unwrap().1, 1);
        }
        upsert_complete_messages(&mut connection, "empty-v5", &[]).unwrap();
        let revision = observation_revision(&connection, "empty-v5").unwrap();
        assert_eq!(update_legacy_snapshot_outcome(
            &mut connection, "empty-v5", "messages:v2:complete:legacy", "stale", false,
        ).unwrap(), IndexOutcome::Skipped);
        assert_eq!(observation_revision(&connection, "empty-v5").unwrap(), revision);
    }

    #[test]
    fn message_rank_counts_bytes_after_nul_and_keeps_plain_text_control() {
        let mut connection = test_connection();
        let texts = ["ab\0cd alpha tail", "ab cd alpha tail", "alpha tail", "я alpha"];
        let rows = texts.iter().enumerate()
            .map(|(index, text)| message(index as u64 + 1, text)).collect::<Vec<_>>();
        upsert_complete_messages(&mut connection, "own", &rows).unwrap();
        let hits = search(&connection, "own", "alpha", 20, 0).unwrap();
        assert_eq!(hits.len(), texts.len());
        for hit in &hits {
            assert_eq!(hit.score, texts[hit.message_no as usize - 1].len() as f64,
                "rank must include the complete UTF-8 message, including NUL");
        }
        assert_eq!(hits.iter().map(|hit| hit.message_no).collect::<Vec<_>>(), [4, 3, 1, 2]);
    }

    #[test]
    fn message_rank_plan_intersects_before_scoring_and_never_highlights_candidates() {
        let sql = message_query_sql();
        for operation in ["highlight(", "snippet(", "bm25("] {
            assert!(!sql.contains(operation), "candidate ranking must not call {operation}");
        }
        assert!(sql.contains("count(DISTINCT term_id)=?3"));
        assert!(sql.find("AS score").unwrap() > sql.find("eligible AS").unwrap(),
            "score only complete term intersections");
        for tokenizer in [Tokenizer::Words, Tokenizer::Trigrams] {
            assert_eq!(message_rank_expression(tokenizer.table()),
                "1.0 * length(CAST(m.content AS BLOB))");
        }
    }

    #[test]
    fn global_explicit_and_uses_the_same_unique_term_limit_as_plain_and() {
        for count in [31, 32, 33] {
            let terms = (0..count).map(|number| format!("term{number}")).collect::<Vec<_>>();
            for separator in [" ", " AND "] {
                let result = global_plan(&terms.join(separator));
                if count <= 32 {
                    assert_eq!(result.unwrap().terms.len(), count);
                } else {
                    assert!(matches!(result,
                        Err(rusqlite::Error::InvalidParameterName(code)) if code == QUERY_LIMIT_CODE),
                        "both AND spellings must reject 33 unique terms");
                }
            }
        }
        for separator in [" ", " AND ", " OR "] {
            assert_eq!(global_plan(&vec!["same"; 33].join(separator)).unwrap().terms.len(), 1);
        }
    }

    #[test]
    fn legacy_snapshot_updates_cannot_overwrite_normalized_corpus() {
        let mut connection = test_connection();
        assert!(
            update_legacy_snapshot(&mut connection, "session-a", "old", "oldraw", false).unwrap()
        );
        upsert_messages(
            &mut connection,
            "session-a",
            &[message(1, "new normalized")],
        )
        .unwrap();
        let revision = observation_revision(&connection, "session-a").unwrap();
        assert_eq!(
            update_legacy_snapshot_outcome(&mut connection, "session-a", "next", "newraw", false)
                .unwrap(),
            super::super::index::IndexOutcome::Skipped
        );
        assert_eq!(
            observation_revision(&connection, "session-a").unwrap(),
            revision
        );
        assert!(
            !update_legacy_snapshot(&mut connection, "session-a", "next", "newraw", false).unwrap()
        );
        assert_eq!(
            search(&connection, "session-a", "normalized", 5, 0)
                .unwrap()
                .len(),
            1
        );
        assert_eq!(
            global_page(&connection, "oldraw", &["session-a".into()], 0, 5, || {})
                .unwrap()
                .1,
            1
        );
        upsert_complete_messages(
            &mut connection,
            "session-a",
            &[message(1, "new normalized")],
        )
        .unwrap();
        assert_eq!(
            global_page(&connection, "oldraw", &["session-a".into()], 0, 5, || {})
                .unwrap()
                .1,
            0
        );
    }
    #[test]
    fn complete_empty_observation_clears_index_but_partial_empty_does_nothing() {
        let mut connection = test_connection();
        let initial_changes = connection.total_changes();
        assert_eq!(
            upsert_messages(&mut connection, "session-a", &[]).unwrap(),
            IndexUpdate::default()
        );
        assert_eq!(connection.total_changes(), initial_changes);
        upsert_messages(&mut connection, "session-a", &[message(1, "old content")]).unwrap();
        upsert_complete_messages(&mut connection, "session-a", &[]).unwrap();
        assert!(matches!(
            search(&connection, "session-a", "old", 5, 0),
            Err(Error::IndexEmpty)
        ));
        assert_eq!(last_assistant(&connection, "session-a").unwrap(), None);
        let truncated: bool = connection
            .query_row(
                "SELECT content_truncated FROM session_search_state WHERE session_ref='session-a'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!truncated);
        let changes = connection.total_changes();
        upsert_complete_messages(&mut connection, "session-a", &[]).unwrap();
        assert_eq!(connection.total_changes(), changes);
    }
    #[test]
    fn dated_excerpt_filters_native_message_time_before_ranking() {
        let mut connection = test_connection();
        let mut rows = vec![
            message(1, "needle before window"),
            message(2, "needle in window"),
            message(3, "needle at upper boundary"),
            message(4, "needle tool"),
            message(5, "needle unknown time"),
        ];
        rows[0].timestamp_ms = Some(999);
        rows[1].timestamp_ms = Some(1000);
        rows[2].timestamp_ms = Some(2000);
        rows[3].timestamp_ms = Some(1500);
        rows[3].role = "tool".into();
        upsert_complete_messages(&mut connection, "session-a", &rows).unwrap();
        let excerpt = dated_excerpt(&connection, "session-a", "needle", Some(1000), Some(2000))
            .unwrap()
            .unwrap();
        assert!(excerpt.contains("in window"));
        assert!(!excerpt.contains("upper boundary"));
        assert!(
            dated_excerpt(&connection, "session-a", "needle", Some(2001), Some(3000))
                .unwrap()
                .is_none()
        );
        let words = fts_data(&connection, "session_search_fts");
        rows[1].timestamp_ms = Some(2500);
        upsert_messages(&mut connection, "session-a", &rows[1..2]).unwrap();
        assert_eq!(fts_data(&connection, "session_search_fts"), words);
        assert!(
            dated_excerpt(&connection, "session-a", "needle", Some(1000), Some(2000))
                .unwrap()
                .is_none()
        );
    }
}
