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
use std::collections::BTreeSet;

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
        let disconnected = !complete
            && numbering.next_message_no > 1
            && numbering.known.is_empty()
            && !rows.is_empty();
        let later =
            disconnected && !enrichment && later_completed_tail(writer.connection(), key, &rows)?;
        let (mut rows, sparse_extension) = if enrichment {
            sparse_numbered(
                writer.connection(),
                key,
                &rows,
                &numbering.known,
                numbering.next_message_no,
            )?
        } else if later {
            (
                rows.into_iter()
                    .enumerate()
                    .map(|(offset, mut row)| {
                        row.message_no = numbering.next_message_no + offset as u64;
                        row
                    })
                    .collect(),
                false,
            )
        } else {
            let assigned = numbered(
                &rows,
                &numbering.known,
                numbering.next_message_no,
                complete,
                enrichment,
            );
            if !complete && !numbering.known.is_empty() && assigned.len() < rows.len() {
                // Inconsistent offsets can mean a sparse summary omitted an
                // interior row. Keep the entire native ID order for the
                // transactional planner; zero marks an unassigned position.
                for row in &mut rows {
                    row.message_no = numbering.known.get(&row.message_id).copied().unwrap_or(0);
                }
                (rows, false)
            } else {
                (assigned, false)
            }
        };
        // A normalized history page can omit terminal metadata retained by an
        // earlier exact turn observation. Equal native IDs and text preserve it.
        for row in &mut rows {
            if inferred_ids.contains(&row.message_id) {
                // Matching text is not proof that this is the completed native item.
                continue;
            }
            let saved = writer.connection().query_row(
                "SELECT role,content,is_final,finished_at,timestamp_ms FROM session_search_messages WHERE session_ref=?1 AND message_id=?2",
                params![key, row.message_id], |value| Ok((value.get::<_, String>(0)?, value.get::<_, String>(1)?, value.get::<_, bool>(2)?, value.get::<_, Option<String>>(3)?, value.get::<_, Option<i64>>(4)?)),
            ).optional().map_err(|_| "index_unavailable")?;
            if let Some((role, text, is_final, finished_at, timestamp_ms)) = saved
                && role == row.role
            {
                row.timestamp_ms = row.timestamp_ms.or(timestamp_ms);
                if text == row.text && unknown_finality.contains(&row.message_id) {
                    row.is_final = is_final;
                    row.finished_at = row.finished_at.take().or(finished_at);
                } else if text == row.text && row.is_final && is_final {
                    row.finished_at = row.finished_at.take().or(finished_at);
                }
            }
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
