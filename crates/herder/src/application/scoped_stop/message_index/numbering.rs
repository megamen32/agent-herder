use crate::search::messages::IndexedMessage;
use rusqlite::{Connection, OptionalExtension};
use std::collections::{BTreeMap, BTreeSet};

/// Assign observed positions without appending an unrelated or older partial
/// window after newer cached messages. A complete snapshot supplies true order.
pub(super) fn numbered(
    rows: &[IndexedMessage],
    known: &BTreeMap<String, u64>,
    next: u64,
    complete: bool,
    enrichment: bool,
) -> Vec<IndexedMessage> {
    let known_positions: Vec<_> = rows
        .iter()
        .enumerate()
        .filter_map(|(offset, row)| known.get(&row.message_id).map(|number| (offset, *number)))
        .collect();
    let anchors: Vec<_> = known_positions
        .iter()
        .map(|(offset, number)| i128::from(*number) - *offset as i128)
        .collect();
    let anchor = anchors
        .first()
        .copied()
        .filter(|first| anchors.iter().all(|other| other == first));
    // Omitted reasoning can make known message numbers non-contiguous. A
    // strictly ordered window ending at the saved maximum still proves where
    // its new tail belongs; unknown rows before that point remain unassigned.
    let tail_anchor = known_positions
        .last()
        .copied()
        .filter(|(_, number)| number.checked_add(1) == Some(next))
        .filter(|_| known_positions.windows(2).all(|pair| pair[0].1 < pair[1].1))
        .map(|(offset, _)| offset);
    rows.iter()
        .enumerate()
        .filter_map(|(offset, row)| {
            let number = if complete {
                Some((offset + 1) as u64)
            } else if let Some(number) = known.get(&row.message_id) {
                Some(*number)
            } else if enrichment {
                None
            } else if let Some(start) = anchor {
                u64::try_from(start + offset as i128)
                    .ok()
                    .filter(|n| *n > 0)
            } else if let Some(tail) = tail_anchor.filter(|tail| offset > *tail) {
                u64::try_from(offset - tail - 1)
                    .ok()
                    .and_then(|offset| next.checked_add(offset))
            } else if next == 1 {
                Some((offset + 1) as u64)
            } else {
                None
            }?;
            let mut row = row.clone();
            row.message_no = number;
            Some(row)
        })
        .collect()
}

pub(super) fn later_completed_tail(
    connection: &Connection,
    session: &str,
    rows: &[IndexedMessage],
) -> Result<bool, &'static str> {
    let saved: Option<String> = connection.query_row(
        "SELECT finished_at FROM session_search_messages WHERE session_ref=?1 AND role='assistant' AND is_final=1 ORDER BY message_no DESC LIMIT 1",
        [session], |row| row.get(0),
    ).optional().map_err(|_| "index_unavailable")?.flatten();
    let Some(saved) = saved.and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok())
    else {
        return Ok(false);
    };
    let terminal: Vec<_> = rows.iter().filter(|row| row.is_final).collect();
    Ok(!terminal.is_empty()
        && terminal.iter().all(|row| {
            row.finished_at
                .as_ref()
                .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                .is_some_and(|time| time > saved)
        }))
}

pub(super) fn sparse_numbered(
    connection: &Connection,
    session: &str,
    rows: &[IndexedMessage],
    known: &BTreeMap<String, u64>,
    next: u64,
) -> Result<(Vec<IndexedMessage>, bool), &'static str> {
    let saved: Option<String> = connection.query_row("SELECT finished_at FROM session_search_messages WHERE session_ref=?1 AND role='assistant' AND is_final=1 ORDER BY message_no DESC LIMIT 1", [session], |row| row.get(0)).optional().map_err(|_| "index_unavailable")?.flatten();
    let saved = saved.and_then(|value| chrono::DateTime::parse_from_rfc3339(&value).ok());
    let latest_anchor = rows.iter().position(|row| {
        known
            .get(&row.message_id)
            .is_some_and(|number| *number == next - 1)
    });
    let mut next_number = next;
    let mut result = Vec::new();
    for (offset, row) in rows.iter().enumerate() {
        let number = if let Some(number) = known.get(&row.message_id) {
            *number
        } else if row.is_final
            && (next == 1
                || latest_anchor.is_some_and(|anchor| offset > anchor)
                || saved.as_ref().is_some_and(|saved| {
                    row.finished_at
                        .as_ref()
                        .and_then(|value| chrono::DateTime::parse_from_rfc3339(value).ok())
                        .is_some_and(|time| time > *saved)
                }))
        {
            let number = next_number;
            next_number += 1;
            number
        } else {
            continue;
        };
        let mut row = row.clone();
        row.message_no = number;
        result.push(row);
    }
    Ok((result, next_number > next))
}

/// A textual match can retain an unambiguous ID, but cannot prove finality.
/// Reserve native IDs already present in the incoming observation first.
pub(super) fn reuse_unique_native_ids(
    rows: &mut [IndexedMessage],
    positional: &[bool],
    saved: &[(String, String, String)],
) -> BTreeSet<String> {
    let reserved: BTreeSet<_> = rows
        .iter()
        .zip(positional)
        .filter(|(_, positional)| !**positional)
        .map(|(row, _)| row.message_id.clone())
        .collect();
    let mut incoming = BTreeMap::<(String, String), usize>::new();
    for (row, _) in rows.iter().zip(positional).filter(|(_, positional)| **positional)
    {
        *incoming
            .entry((row.role.clone(), row.text.clone()))
            .or_default() += 1;
    }
    let mut available = BTreeMap::<(String, String), Vec<String>>::new();
    for (id, role, content) in saved {
        if !reserved.contains(id) {
            available
                .entry((role.clone(), content.clone()))
                .or_default()
                .push(id.clone());
        }
    }
    let mut inferred = BTreeSet::new();
    for (row, positional) in rows.iter_mut().zip(positional) {
        if !positional {
            continue;
        }
        let key = (row.role.clone(), row.text.clone());
        if incoming.get(&key) != Some(&1) {
            continue;
        }
        if let Some(ids) = available.get(&key)
            && let [id] = ids.as_slice()
        {
            row.message_id = id.clone();
            inferred.insert(id.clone());
        }
    }
    inferred
}

pub(super) fn reuse_native_ids(
    connection: &Connection,
    session: &str,
    rows: &mut [IndexedMessage],
    positional: &[bool],
) -> Result<BTreeSet<String>, &'static str> {
    if !positional.iter().any(|value| *value) {
        return Ok(BTreeSet::new());
    }
    let mut statement = connection.prepare("SELECT message_id,role,content FROM session_search_messages WHERE session_ref=?1 AND message_no>0 ORDER BY message_no,rowid").map_err(|_| "index_unavailable")?;
    let entries = statement
        .query_map([session], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .map_err(|_| "index_unavailable")?;
    let saved = entries
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|_| "index_unavailable")?;
    Ok(reuse_unique_native_ids(rows, positional, &saved))
}
