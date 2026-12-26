use super::{order, revision::*, types::*};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use std::collections::BTreeSet;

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

pub(super) fn validate_messages(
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

// None means the transaction has not looked up the saved state yet.
fn can_end_early(complete: bool, empty: bool, force_partial: bool, has_saved: Option<bool>) -> bool {
    !complete && empty && match has_saved {
        None => !force_partial,
        Some(exists) => !exists,
    }
}

fn needs_order_probe(ordered: bool, complete: bool, empty: bool) -> bool {
    ordered && !complete && !empty
}

fn needs_saved_order(
    unassigned_window: bool,
    occupied: &[(String, u64)],
    messages: &[IndexedMessage],
) -> bool {
    unassigned_window || order::required(occupied, messages)
}

fn counts_as_final(flag: bool, text: &str) -> bool {
    flag && !text.trim().is_empty()
}

struct ClosingState {
    truncated: bool,
    prefix: &'static str,
    state_changed: bool,
}

fn closing_state(
    saved: Option<&(String, bool)>,
    had_normalized_rows: bool,
    inserted: usize,
    complete: bool,
    force_partial: bool,
) -> ClosingState {
    // A legacy or old ambiguous revision cannot establish normalized coverage.
    // A partial page can retain a full base only when it adds no unseen rows.
    // Appended native projections may omit reasoning or other intermediate rows.
    let preserves_full = !force_partial
        && had_normalized_rows
        && inserted == 0
        && saved.is_some_and(|(revision, truncated)| {
            !*truncated && revision.starts_with(COMPLETE_REVISION)
        });
    let truncated = !complete && !preserves_full;
    let prefix = if truncated { PARTIAL_REVISION } else { COMPLETE_REVISION };
    let state_changed = saved.is_none_or(|(revision, old_truncated)| {
        *old_truncated != truncated || !revision.starts_with(prefix)
    });
    ClosingState { truncated, prefix, state_changed }
}

#[cfg(test)]
#[path = "tests/upsert_tests.rs"]
mod upsert_tests;

pub(super) fn upsert_observation_impl(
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
    if can_end_early(complete, messages.is_empty(), force_partial, None) {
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
    if can_end_early(complete, messages.is_empty(), force_partial, Some(saved.is_some())) {
        return Ok(IndexUpdate::default());
    }
    let order_plan = if needs_order_probe(ordered, complete, messages.is_empty()) {
        let numbers = serde_json::to_string(&messages.iter().map(|message| message.message_no).collect::<Vec<_>>())
            .map_err(|_| Error::InvalidMessage)?;
        let mut statement = transaction.prepare(
            "SELECT message_id,message_no FROM session_search_messages WHERE session_ref=?1 \
             AND message_no IN (SELECT value FROM json_each(?2))")?;
        let occupied = statement.query_map(params![session_ref, numbers], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<Vec<(String, u64)>>>()?;
        if needs_saved_order(unassigned_window, &occupied, messages) {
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
        let is_final = counts_as_final(message.is_final, &message.text);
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
    let ClosingState { truncated, prefix, state_changed } = closing_state(
        saved.as_ref(), had_normalized_rows, stats.inserted, complete, force_partial,
    );
    stats.deleted = deleted;
    stats.state_changed = state_changed;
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
