use super::access::{authorize, binding, v5};
use super::numbering::{later_completed_tail, numbered, reuse_native_ids, sparse_numbered};
use crate::{
    auth::identity::{ConnectionIdentity, Grant},
    domain::address::{InstanceRef, SessionRef},
    search::{
        index::canonical_session_ref,
        messages::{self},
        observation,
    },
};
use crate::application::scoped_stop::{ScopedAuthority, Writer};
use rusqlite::{OptionalExtension, params};
use crate::search::messages::IndexedMessage;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum ReadPlan {
    Sparse,
    Tail,
    None,
}

pub(super) fn read_plan(
    complete: bool,
    enrichment: bool,
    next: u64,
    has_known: bool,
    has_rows: bool,
) -> (ReadPlan, bool) {
    let disconnected = !complete && next > 1 && !has_known && has_rows;
    let plan = if enrichment {
        ReadPlan::Sparse
    } else if disconnected {
        ReadPlan::Tail
    } else {
        ReadPlan::None
    };
    (plan, disconnected)
}

pub(super) enum Evidence {
    Sparse((Vec<IndexedMessage>, bool)),
    Later(bool),
    Ordinary,
}

pub(super) fn number_rows(
    mut rows: Vec<IndexedMessage>,
    known: &BTreeMap<String, u64>,
    next: u64,
    complete: bool,
    evidence: Evidence,
) -> (Vec<IndexedMessage>, bool) {
    match evidence {
        Evidence::Sparse(result) => result,
        Evidence::Later(true) => {
            for (offset, row) in rows.iter_mut().enumerate() {
                row.message_no = next + offset as u64;
            }
            (rows, false)
        }
        Evidence::Later(false) | Evidence::Ordinary => {
            let assigned = numbered(&rows, known, next, complete, false);
            if !complete && !known.is_empty() && assigned.len() < rows.len() {
                // Preserve native order for the transactional planner when
                // a sparse summary may have omitted an interior row.
                for row in &mut rows {
                    row.message_no = known.get(&row.message_id).copied().unwrap_or(0);
                }
                (rows, false)
            } else {
                (assigned, false)
            }
        }
    }
}

pub(super) fn saved_key(row: &IndexedMessage, inferred: bool) -> Option<&str> {
    // Matching text alone cannot identify a completed native item.
    (!inferred).then_some(row.message_id.as_str())
}

type SavedRow = (String, String, bool, Option<String>, Option<i64>);

pub(super) fn inherit(row: &mut IndexedMessage, saved: Option<SavedRow>, unknown: bool) {
    let Some((role, text, is_final, finished_at, timestamp_ms)) = saved else {
        return;
    };
    if role != row.role {
        return;
    }
    row.timestamp_ms = row.timestamp_ms.or(timestamp_ms);
    if text == row.text && (unknown || (row.is_final && is_final)) {
        if unknown {
            row.is_final = is_final;
        }
        row.finished_at = row.finished_at.take().or(finished_at);
    }
}

impl ScopedAuthority {
    #[allow(clippy::too_many_arguments)]
    pub(super) fn observe_messages_inner(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        rows: &[observation::ObservedMessage],
        complete: bool,
        enrichment: bool,
        expected: Option<&messages::ObservationRevision>,
    ) -> Result<usize, &'static str> {
        authorize(identity, grants, session)?;
        let (_gate, mut writer) = self.lock_bounded(Self::INDEX_WAIT).map_err(|_| "index_unavailable")?;
        let address = binding(&writer, session, instance, &self.generation)?;
        v5(writer.connection())?;
        let key = canonical_session_ref(&address).map_err(|_| "index_unavailable")?;
        Self::observe_messages_locked(&mut writer, &key, rows, complete, enrichment, expected).map(|result| result.changed())
    }

    /// The caller already checked ACL, generation, and exact binding while
    /// holding this writer's pinned gate. No gate release/reacquire is needed.
    pub(in crate::application::scoped_stop) fn observe_messages_locked(
        writer: &mut Writer,
        key: &str,
        rows: &[observation::ObservedMessage],
        complete: bool,
        enrichment: bool,
        expected: Option<&messages::ObservationRevision>,
    ) -> Result<messages::IndexUpdate, &'static str> {
        let observed: Vec<_> = rows
            .iter()
            .filter(|row| complete || !row.positional_id)
            .collect();
        let discarded = observed.len() < rows.len();
        let mut rows: Vec<_> = observed.iter().map(|row| row.message.clone()).collect();
        let inferred_ids = if complete {
            reuse_native_ids(writer.connection(), key, &mut rows, &observed.iter().map(|row| row.positional_id).collect::<Vec<_>>())?
        } else {
            BTreeSet::new()
        };
        let unknown_finality: BTreeSet<_> = rows
            .iter()
            .zip(&observed)
            .filter(|(_, observed)| !observed.finality_known)
            .map(|(row, _)| row.message_id.clone())
            .collect();
        let ids = rows
            .iter()
            .map(|row| row.message_id.clone())
            .collect::<Vec<_>>();
        let numbering =
            messages::numbering(writer.connection(), key, &ids).map_err(|e| e.code())?;
        let (plan, disconnected) = read_plan(
            complete, enrichment, numbering.next_message_no,
            !numbering.known.is_empty(), !rows.is_empty(),
        );
        let evidence = match plan {
            ReadPlan::Sparse => Evidence::Sparse(sparse_numbered(
                writer.connection(),
                key,
                &rows,
                &numbering.known,
                numbering.next_message_no,
            )?),
            ReadPlan::Tail => {
                Evidence::Later(later_completed_tail(writer.connection(), key, &rows)?)
            }
            ReadPlan::None => Evidence::Ordinary,
        };
        let (mut rows, sparse_extension) = number_rows(
            rows, &numbering.known, numbering.next_message_no, complete, evidence,
        );
        // A normalized history page can omit terminal metadata retained by an
        // earlier exact turn observation. Equal native IDs and text preserve it.
        for row in &mut rows {
            let Some(id) = saved_key(row, inferred_ids.contains(&row.message_id)) else {
                continue;
            };
            let unknown = unknown_finality.contains(id);
            let saved = writer.connection().query_row(
                "SELECT role,content,is_final,finished_at,timestamp_ms FROM session_search_messages WHERE session_ref=?1 AND message_id=?2",
                params![key, id], |value| Ok((value.get(0)?, value.get(1)?, value.get(2)?, value.get(3)?, value.get(4)?)),
            ).optional().map_err(|_| "index_unavailable")?;
            inherit(row, saved, unknown);
        }
        let upsert = if enrichment {
            messages::upsert_observation
        } else {
            messages::upsert_ordered_observation
        };
        let changed = upsert(
            writer.connection_mut(),
            key,
            &rows,
            complete,
            disconnected || sparse_extension || discarded,
            expected,
        )
        .map_err(|error| error.code())?;
        Ok(changed)
    }
}
