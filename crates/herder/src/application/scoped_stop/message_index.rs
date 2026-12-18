//! Indexed transcript reads share the authoritative store's existing ACL and gate.
use super::{ScopedAuthority, Writer};
use crate::{
    application::target::SessionRegistry,
    auth::identity::{Action, ConnectionIdentity, Grant, PrivateResource},
    domain::address::{InstanceRef, SessionAddress, SessionRef},
    mcp::catalog,
    search::{
        index::canonical_session_ref,
        messages::{self, IndexedMessage},
        observation,
    },
};
use rmcp::model::CallToolResult;
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
fn failure(code: &'static str) -> CallToolResult {
    let message = match code {
        "session_unavailable" => "The session is missing or is not readable in this owner scope.",
        "index_empty" => {
            "No messages are indexed for this session. A normal transcript read or write populates the index; search never fetches history."
        }
        "no_completed_assistant" => {
            "The indexed messages contain no proven completed assistant answer."
        }
        "invalid_arguments" => "Search limit must be 1..=20 and around must be 0..=3.",
        "invalid_query" => "Search requires a nonempty supported text query.",
        _ => "The transcript index could not complete this read.",
    };
    CallToolResult::structured_error(json!({"code":code,"effect":"none","message":message}))
}
fn authorize(
    identity: &ConnectionIdentity,
    grants: &[Grant],
    session: &SessionRef,
) -> Result<(), &'static str> {
    identity
        .authorize(
            grants,
            &PrivateResource::Session(session.clone()),
            Action::Read,
        )
        .map_err(|_| "session_unavailable")
}
fn binding(
    writer: &Writer,
    session: &SessionRef,
    instance: &InstanceRef,
    generation: &str,
) -> Result<SessionAddress, &'static str> {
    let address = writer
        .resolve(session)
        .map_err(|_| "session_unavailable")?
        .ok_or("session_unavailable")?;
    if &address.instance != instance {
        return Err("session_unavailable");
    }
    let valid: bool = writer.connection().query_row(
        "SELECT EXISTS(SELECT 1 FROM humanstop_sessions WHERE session_ref=?1 AND authority_generation=?2)",
        params![session.0, generation], |row| row.get(0),
    ).map_err(|_| "session_unavailable")?;
    if !valid {
        return Err("session_unavailable");
    }
    Ok(address)
}
fn v5(connection: &Connection) -> Result<(), &'static str> {
    let version: i64 = connection
        .pragma_query_value(None, "user_version", |row| row.get(0))
        .map_err(|_| "index_unavailable")?;
    if version != 5 {
        return Err("index_empty");
    }
    Ok(())
}
/// Assign observed positions without appending an unrelated or older partial
/// window after newer cached messages. A complete snapshot supplies true order.
fn numbered(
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

fn later_completed_tail(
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

fn sparse_numbered(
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
fn reuse_unique_native_ids(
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

fn reuse_native_ids(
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

impl ScopedAuthority {
    /// Cache an observed page, never fetch a provider or change an old tool's result.
    pub fn observe_session_messages(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        rows: &[IndexedMessage],
        complete: bool,
    ) -> Result<usize, &'static str> {
        let rows: Vec<_> = rows
            .iter()
            .cloned()
            .map(|message| observation::ObservedMessage {
                message,
                finality_known: true,
                positional_id: false,
            })
            .collect();
        self.observe_messages_inner(
            identity, grants, session, instance, &rows, complete, false, None,
        )
    }

    pub fn observe_message_observations(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        rows: &[observation::ObservedMessage],
        complete: bool,
    ) -> Result<usize, &'static str> {
        self.observe_messages_inner(
            identity, grants, session, instance, rows, complete, false, None,
        )
    }

    /// Capture the exact index revision before native I/O. Reads do not hold
    /// the writer gate; the subsequent write compares this token under its gate.
    pub fn message_observation_revision(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
    ) -> Result<messages::ObservationRevision, &'static str> {
        authorize(identity, grants, session)?;
        let writer = self.read_snapshot().map_err(|_| "index_unavailable")?;
        writer
            .connection()
            .execute_batch("BEGIN DEFERRED")
            .map_err(|_| "index_unavailable")?;
        let address = binding(&writer, session, instance, &self.generation)?;
        let version: i64 = writer
            .connection()
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|_| "index_unavailable")?;
        if !matches!(version, 4 | 5) {
            return Err("index_unavailable");
        }
        let key = canonical_session_ref(&address).map_err(|_| "index_unavailable")?;
        messages::observation_revision(writer.connection(), &key).map_err(|error| error.code())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn observe_message_observations_at(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        rows: &[observation::ObservedMessage],
        complete: bool,
        expected: &messages::ObservationRevision,
    ) -> Result<usize, &'static str> {
        self.observe_messages_inner(
            identity,
            grants,
            session,
            instance,
            rows,
            complete,
            false,
            Some(expected),
        )
    }

    /// Add terminal metadata from bounded native turns, retaining native IDs.
    /// A proven later answer may extend a sparse observation with partial coverage.
    pub fn enrich_session_messages(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        rows: &[IndexedMessage],
    ) -> Result<usize, &'static str> {
        let rows: Vec<_> = rows
            .iter()
            .cloned()
            .map(|message| observation::ObservedMessage {
                message,
                finality_known: true,
                positional_id: false,
            })
            .collect();
        self.observe_messages_inner(
            identity, grants, session, instance, &rows, false, true, None,
        )
    }

    /// Commit optional enrichment only if its before-I/O revision still holds.
    #[allow(clippy::too_many_arguments)]
    pub fn enrich_session_messages_at(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        rows: &[IndexedMessage],
        expected: &messages::ObservationRevision,
    ) -> Result<usize, &'static str> {
        let rows: Vec<_> = rows
            .iter()
            .cloned()
            .map(|message| observation::ObservedMessage {
                message,
                finality_known: true,
                positional_id: false,
            })
            .collect();
        self.observe_messages_inner(
            identity,
            grants,
            session,
            instance,
            &rows,
            false,
            true,
            Some(expected),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn observe_messages_inner(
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
        let (_gate, mut writer) = self.lock().map_err(|_| "index_unavailable")?;
        let address = binding(&writer, session, instance, &self.generation)?;
        v5(writer.connection())?;
        let key = canonical_session_ref(&address).map_err(|_| "index_unavailable")?;
        Self::observe_messages_locked(&mut writer, &key, rows, complete, enrichment, expected).map(|result| result.changed())
    }

    /// The caller already checked ACL, generation, and exact binding while
    /// holding this writer's pinned gate. No gate release/reacquire is needed.
    pub(super) fn observe_messages_locked(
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

    pub(crate) fn needs_completion_observation(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
    ) -> bool {
        (|| {
            authorize(identity, grants, session).ok()?;
            let writer = self.read_snapshot().ok()?;
            let address = binding(&writer, session, instance, &self.generation).ok()?;
            v5(writer.connection()).ok()?;
            let key = canonical_session_ref(&address).ok()?;
            writer.connection().query_row("SELECT NOT is_final FROM session_search_messages WHERE session_ref=?1 AND role='assistant' AND message_no>0 ORDER BY message_no DESC LIMIT 1", [key], |row| row.get::<_, bool>(0)).optional().ok().flatten()
        })().unwrap_or(false)
    }

    pub fn observe_transcript(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        session: &SessionRef,
        instance: &InstanceRef,
        bytes: &[u8],
        complete: bool,
    ) -> Result<usize, &'static str> {
        let observed = observation::transcript_observation_with_truncation(bytes, !complete);
        if !observed.recognized {
            return Ok(0);
        }
        self.observe_message_observations(
            identity,
            grants,
            session,
            instance,
            &observed.messages,
            complete,
        )
    }

    /// All content comes from one indexed store. Authorization and content share
    /// one read transaction, including checks after a concurrent revocation.
    pub fn indexed_session_call(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        instance: &InstanceRef,
        request: &catalog::Request,
    ) -> Option<CallToolResult> {
        self.indexed_session_call_with_membership(identity, grants, instance, request, |_, _| {
            Ok(true)
        })
    }

    /// Trusted owner membership/provenance is rechecked on the content snapshot.
    pub fn indexed_session_call_with_membership(
        &self,
        identity: &ConnectionIdentity,
        grants: &[Grant],
        instance: &InstanceRef,
        request: &catalog::Request,
        membership: impl FnOnce(&Connection, &SessionRef) -> rusqlite::Result<bool>,
    ) -> Option<CallToolResult> {
        let (reference, query) = match request {
            catalog::Request::Session(catalog::Session::Search {
                session_ref,
                query,
                limit,
                around,
            }) => (
                session_ref,
                Some((query.as_str(), *limit as usize, *around as usize)),
            ),
            catalog::Request::Session(catalog::Session::LastAssistant { session_ref }) => {
                (session_ref, None)
            }
            _ => return None,
        };
        let session = SessionRef(reference.clone());
        let result = (|| {
            authorize(identity, grants, &session)?;
            let writer = self.read_snapshot().map_err(|_| "session_unavailable")?;
            writer
                .connection()
                .execute_batch("BEGIN DEFERRED")
                .map_err(|_| "index_unavailable")?;
            Writer::validate_scoped_schema(writer.connection())
                .map_err(|_| "session_unavailable")?;
            let address = binding(&writer, &session, instance, &self.generation)?;
            if !membership(writer.connection(), &session).map_err(|_| "session_unavailable")? {
                return Err("session_unavailable");
            }
            v5(writer.connection())?;
            let key = canonical_session_ref(&address).map_err(|_| "index_unavailable")?;
            if let Some((query, limit, around)) = query {
                let hits = messages::search(writer.connection(), &key, query, limit, around)
                    .map_err(|e| e.code())?;
                let partial = writer
                    .connection()
                    .query_row(
                        "SELECT content_truncated FROM session_search_state WHERE session_ref=?1",
                        [&key],
                        |row| row.get::<_, bool>(0),
                    )
                    .optional()
                    .map_err(|_| "index_unavailable")?
                    .unwrap_or(true);
                Ok(
                    json!({"session_ref":reference,"matches":hits,"coverage":if partial {"partial"} else {"complete"},"numbering":if partial {"observed"} else {"transcript"}}),
                )
            } else {
                let answer = messages::last_assistant(writer.connection(), &key)
                    .map_err(|e| e.code())?
                    .ok_or("no_completed_assistant")?;
                serde_json::to_value(answer).map_err(|_| "index_unavailable")
            }
        })();
        Some(match result {
            Ok(value) => CallToolResult::structured(value),
            Err(code) => failure(code),
        })
    }
}

#[cfg(test)]
mod tests { #[path = "read_only_tests.rs"] mod read_only_tests;
    use super::*;
    use crate::{
        application::{
            scoped_stop::{
                mcp_read::{ScopedMessageReader, ScopedReadApplication},
                registration::{BoundedSessionProbe, RegistrationRequest},
            },
            target_gate::acquire_pinned,
        },
        auth::identity::{Caller, PrincipalId, VerifiedPrincipal},
        domain::{
            adapter::{SessionActivity, SessionSnapshot},
            address::NodeRef,
        },
        mcp::transport::ApplicationPort,
    };
    use serde_json::Value;
    use std::{
        fs,
        os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
        sync::{
            Arc, Mutex,
            atomic::{AtomicUsize, Ordering},
        },
    };

    fn row(id: &str) -> IndexedMessage {
        IndexedMessage {
            message_id: id.into(),
            message_no: 0,
            role: "user".into(),
            text: id.into(),
            finished_at: None,
            timestamp_ms: None,
            is_final: false,
        }
    }

    #[test]
    fn inferred_ids_reserve_explicit_ids_and_reject_ambiguous_text() {
        let saved = |ids: &[&str]| {
            ids.iter()
                .map(|id| (id.to_string(), "user".into(), "same".into()))
                .collect::<Vec<_>>()
        };
        for (incoming, existing, expected) in [
            (vec!["a", "position:2"], vec!["a"], vec!["a", "position:2"]),
            (vec!["position:1"], vec!["a", "b"], vec!["position:1"]),
            (
                vec!["position:1", "position:2"],
                vec!["a"],
                vec!["position:1", "position:2"],
            ),
            (vec!["position:1"], vec!["a"], vec!["a"]),
        ] {
            let mut rows = incoming
                .iter()
                .map(|id| {
                    let mut value = row(id);
                    value.text = "same".into();
                    value
                })
                .collect::<Vec<_>>();
            let positional: Vec<_> = incoming.iter().map(|id| id.starts_with("position:")).collect();
            reuse_unique_native_ids(&mut rows, &positional, &saved(&existing));
            assert_eq!(
                rows.iter()
                    .map(|row| row.message_id.as_str())
                    .collect::<Vec<_>>(),
                expected
            );
        }
        let mut rows = vec![row("position:native"), row("position:2")];
        for row in &mut rows { row.text = "same".into(); }
        reuse_unique_native_ids(&mut rows, &[false, true], &saved(&["position:native", "position:saved"]));
        assert_eq!(rows[0].message_id, "position:native");
        assert_eq!(rows[1].message_id, "position:saved");
    }

    #[test]
    fn inferred_identity_never_inherits_completion_proof_from_text_alone() {
        let fixture = Fixture::new();
        let mut saved = row("native-answer");
        saved.role = "assistant".into();
        saved.text = "same".into();
        saved.is_final = true;
        fixture
            .authority
            .observe_session_messages(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                &[saved],
                true,
            )
            .unwrap();
        fixture
            .authority
            .observe_transcript(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                br#"[{"role":"assistant","text":"same"}]"#,
                true,
            )
            .unwrap();
        let result = fixture
            .authority
            .indexed_session_call(
                &fixture.identity,
                &fixture.grants,
                &fixture.instance,
                &fixture.last(),
            )
            .unwrap();
        assert_eq!(payload(result)["code"], "no_completed_assistant");
    }

    #[test]
    fn snapshot_deletion_is_reported_once_and_uses_the_checked_writer() {
        let fixture = Fixture::new();
        let index = |snapshot, content| {
            fixture
                .authority
                .index_transcript_snapshot(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    snapshot,
                    content,
                    false,
                )
                .unwrap()
        };
        assert_eq!(
            index("first", r#"[{"id":"a","role":"user","text":"first"}]"#),
            crate::search::index::IndexOutcome::Updated
        );
        assert_eq!(
            index("empty", "[]"),
            crate::search::index::IndexOutcome::Updated
        );
        assert_eq!(
            index("empty-repeat", "[]"),
            crate::search::index::IndexOutcome::Unchanged
        );
    }

    #[test]
    fn idless_partial_snapshot_uses_legacy_only_until_normalized_rows_exist() {
        let fixture = Fixture::new();
        let index = || {
            fixture
                .authority
                .index_transcript_snapshot(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    "partial",
                    r#"{"role":"user","text":"prefixneedle"}"#,
                    true,
                )
                .unwrap()
        };
        assert_eq!(index(), crate::search::index::IndexOutcome::Updated);
        {
            let writer = fixture.authority.read_snapshot().unwrap();
            let hits: i64 = writer.connection().query_row("SELECT count(*) FROM session_search_fts WHERE session_search_fts MATCH 'prefixneedle'", [], |row| row.get(0)).unwrap();
            assert_eq!(hits, 1);
        }
        fixture
            .authority
            .observe_transcript(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                br#"[{"id":"a","role":"user","text":"normalized"}]"#,
                true,
            )
            .unwrap();
        assert_eq!(index(), crate::search::index::IndexOutcome::Skipped);
        let writer = fixture.authority.read_snapshot().unwrap();
        let text: String = writer
            .connection()
            .query_row(
                "SELECT content FROM session_search_messages WHERE message_id='a'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(text, "normalized");
    }

    #[test]
    fn rolling_tail_keeps_native_positions_and_disconnected_tail_is_not_appended() {
        let known = BTreeMap::from([("b".into(), 2), ("c".into(), 3)]);
        let rows = numbered(&[row("b"), row("c"), row("d")], &known, 4, false, false);
        assert_eq!(
            rows.iter().map(|r| r.message_no).collect::<Vec<_>>(),
            [2, 3, 4]
        );
        assert!(numbered(&[row("older")], &known, 4, false, false).is_empty());
        let full = numbered(&[row("older"), row("b"), row("c")], &known, 4, true, false);
        assert_eq!(
            full.iter().map(|r| r.message_no).collect::<Vec<_>>(),
            [1, 2, 3]
        );
    }

    #[test]
    fn sparse_partial_window_preserves_reasoning_gaps_and_appends_only_after_latest_anchor() {
        let known = BTreeMap::from([("u1".into(), 1), ("a1".into(), 3)]);
        let rows = numbered(
            &[row("u1"), row("a1"), row("u2"), row("a2")],
            &known,
            4,
            false,
            false,
        );
        assert_eq!(
            rows.iter()
                .map(|row| (row.message_id.as_str(), row.message_no))
                .collect::<Vec<_>>(),
            [("u1", 1), ("a1", 3), ("u2", 4), ("a2", 5)]
        );
        for (incoming, next) in [
            (vec![row("u1"), row("a1"), row("new")], 5),
            (vec![row("a1"), row("u1"), row("new")], 4),
            (vec![row("new"), row("u1"), row("a1")], 4),
        ] {
            let rows = numbered(&incoming, &known, next, false, false);
            assert!(!rows.iter().any(|row| row.message_id == "new"));
        }
    }

    #[test]
    fn partial_native_turn_after_reasoning_gap_remains_searchable_without_renumbering() {
        let fixture = Fixture::new();
        let observe = |rows: &[IndexedMessage], complete| {
            fixture
                .authority
                .observe_session_messages(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    rows,
                    complete,
                )
                .unwrap()
        };
        observe(&[row("u1"), row("reasoning"), row("a1")], true);
        observe(
            &[row("u1"), row("a1"), row("needle u2"), row("needle a2")],
            false,
        );
        let result = payload(
            fixture
                .authority
                .indexed_session_call(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.instance,
                    &fixture.search(&fixture.session.0),
                )
                .unwrap(),
        );
        let mut numbers = result["matches"]
            .as_array()
            .unwrap()
            .iter()
            .map(|row| row["message_no"].as_u64().unwrap())
            .collect::<Vec<_>>();
        numbers.sort_unstable();
        assert_eq!(numbers, [4, 5]);
        assert_eq!(result["coverage"], "partial");
        let writer = fixture.authority.read_snapshot().unwrap();
        let reasoning: i64 = writer
            .connection()
            .query_row(
                "SELECT message_no FROM session_search_messages WHERE message_id='reasoning'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(reasoning, 2);
    }

    #[test]
    fn sparse_turn_metadata_only_updates_known_ids_without_renumbering() {
        let known = BTreeMap::from([("a".into(), 12), ("c".into(), 19)]);
        let rows = numbered(
            &[row("a"), row("c"), row("unknown")],
            &known,
            20,
            false,
            true,
        );
        assert_eq!(
            rows.iter().map(|r| r.message_no).collect::<Vec<_>>(),
            [12, 19]
        );
    }

    struct Probe(InstanceRef);
    impl BoundedSessionProbe for Probe {
        fn instance(&self) -> &InstanceRef {
            &self.0
        }
        fn harness(&self) -> &str {
            "opencode"
        }
        fn probe_session(&self, native: &str) -> Result<SessionSnapshot, ()> {
            Ok(SessionSnapshot {
                address: SessionAddress {
                    instance: self.0.clone(),
                    native_session_id: native.into(),
                },
                human_stop: false,
                activity: SessionActivity::Idle,
                capabilities: vec![],
            })
        }
    }
    struct Fixture {
        root: tempfile::TempDir,
        authority: ScopedAuthority,
        instance: InstanceRef,
        identity: ConnectionIdentity,
        session: SessionRef,
        grants: Vec<Grant>,
    }
    impl Fixture {
        fn new() -> Self {
            let root = tempfile::Builder::new().permissions(fs::Permissions::from_mode(0o700)).tempdir().unwrap();
            let db = root.path().join("state.db");
            let gate = root.path().join("gate");
            drop(Writer::create_file(&db).unwrap());
            let connection = Connection::open(&db).unwrap();
            connection
                .create_scalar_function(
                    "herder_writer_version",
                    0,
                    rusqlite::functions::FunctionFlags::SQLITE_UTF8,
                    |_| Ok(1),
                )
                .unwrap();
            connection
                .execute_batch(include_str!("../../store/migration_v1_v2.sql"))
                .unwrap();
            connection
                .execute_batch(include_str!("../../store/migration_v2_v3.sql"))
                .unwrap();
            drop(connection);
            let file = fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&gate)
                .unwrap();
            let meta = file.metadata().unwrap();
            let guard = acquire_pinned(&gate, meta.dev(), meta.ino()).unwrap();
            assert!(
                Writer::open_file(&db)
                    .unwrap()
                    .initialize_fresh_stop_authority(&guard, "generation", "now")
                    .unwrap()
            );
            Writer::open_file(&db)
                .unwrap()
                .migrate_search_v4(&guard)
                .unwrap();
            Writer::open_file(&db)
                .unwrap()
                .migrate_search_v5(&guard)
                .unwrap();
            drop(guard);
            let authority = ScopedAuthority::new(db, gate, "generation".into()).unwrap();
            let instance = InstanceRef {
                node: NodeRef("node".into()),
                instance_id: "owner".into(),
            };
            let identity = ConnectionIdentity::new(
                Caller::Principal(VerifiedPrincipal {
                    id: PrincipalId("alice".into()),
                }),
                None,
            );
            let grant = Grant {
                principal: PrincipalId("alice".into()),
                resource: PrivateResource::Resource(format!(
                    "instance:{}",
                    serde_json::to_string(&instance).unwrap()
                )),
                action: Action::Write,
            };
            let registered = authority
                .register_existing(
                    &identity,
                    &[grant],
                    &Probe(instance.clone()),
                    RegistrationRequest {
                        native_session_id: "native",
                        workspace: None,
                        request_key: "register",
                        now: "now",
                    },
                )
                .unwrap();
            let session = SessionRef(registered.session_ref);
            let grants = vec![Grant {
                principal: PrincipalId("alice".into()),
                resource: PrivateResource::Session(session.clone()),
                action: Action::Read,
            }];
            Self {
                root,
                authority,
                instance,
                identity,
                session,
                grants,
            }
        }
        fn search(&self, reference: &str) -> catalog::Request {
            catalog::Request::Session(catalog::Session::Search {
                session_ref: reference.into(),
                query: "needle".into(),
                limit: 5,
                around: 1,
            })
        }
        fn last(&self) -> catalog::Request {
            catalog::Request::Session(catalog::Session::LastAssistant {
                session_ref: self.session.0.clone(),
            })
        }
    }
    struct Reader {
        page: Arc<Mutex<Value>>,
        calls: Arc<AtomicUsize>,
    }
    impl ScopedMessageReader for Reader {
        fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> {
            self.calls.fetch_add(1, Ordering::Relaxed);
            Ok(self.page.lock().unwrap().clone())
        }
    }
    fn payload(result: CallToolResult) -> Value {
        result.structured_content.unwrap()
    }

    #[tokio::test]
    async fn stale_workflow_turn_preserves_a_newer_completed_observation() {
        struct RacingTurnReader {
            authority: ScopedAuthority,
            identity: ConnectionIdentity,
            grants: Vec<Grant>,
            session: SessionRef,
            instance: InstanceRef,
        }
        impl ScopedMessageReader for RacingTurnReader {
            fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> {
                panic!("the workflow turn is already available")
            }
            fn read_workflow_turn(
                &mut self,
                _: &SessionAddress,
                expected: Option<&str>,
            ) -> Result<Option<Value>, crate::workflows::WorkflowReadError> {
                assert_eq!(expected, Some("turn"));
                let mut completed = json!({"turns":[{"id":"turn","status":"completed",
                    "completedAt":1700000000000_i64,"items":[{"id":"answer",
                    "type":"agentMessage","phase":"final_answer","text":"confirmed answer"}]}]});
                self.authority.enrich_session_messages(
                    &self.identity, &self.grants, &self.session, &self.instance,
                    &observation::codex_turns(&completed),
                ).unwrap();
                completed["turns"][0]["status"] = json!("inProgress");
                completed["turns"][0].as_object_mut().unwrap().remove("completedAt");
                Ok(Some(completed))
            }
        }
        let fixture = Fixture::new();
        let app = ScopedReadApplication::new(
            fixture.authority.clone(), fixture.instance.clone(), fixture.grants.clone(),
            RacingTurnReader {
                authority: fixture.authority.clone(), identity: fixture.identity.clone(),
                grants: fixture.grants.clone(), session: fixture.session.clone(),
                instance: fixture.instance.clone(),
            },
        );
        let result = app.call(&fixture.identity, catalog::Request::Session(
            catalog::Session::Messages {
                session_ref: fixture.session.0.clone(),
                cursor: Some(format!("{}:turn", crate::workflows::WORKFLOW_TURN_CURSOR)),
            },
        )).await.unwrap();
        assert_ne!(result.is_error, Some(true));
        assert_eq!(payload(result)["workflow_turn"], "turn");
        let answer = payload(fixture.authority.indexed_session_call(
            &fixture.identity, &fixture.grants, &fixture.instance, &fixture.last(),
        ).unwrap());
        assert_eq!(answer["text"], "confirmed answer");
        assert!(!answer["finished_at"].is_null());
    }

    #[tokio::test]
    async fn stale_native_page_is_returned_without_erasing_a_newer_index_commit() {
        struct RacingReader {
            authority: ScopedAuthority,
            identity: ConnectionIdentity,
            grants: Vec<Grant>,
            session: SessionRef,
            instance: InstanceRef,
        }
        impl ScopedMessageReader for RacingReader {
            fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> {
                self.authority.observe_transcript(&self.identity, &self.grants, &self.session, &self.instance,
                    br#"[{"id":"a","role":"user","text":"first"},{"id":"b","role":"user","text":"needle new"}]"#, true).unwrap();
                Ok(
                    json!({"messages":[{"id":"a","role":"user","text":"first"}],"next_cursor":null,"complete":true}),
                )
            }
        }
        let fixture = Fixture::new();
        let reader = RacingReader {
            authority: fixture.authority.clone(),
            identity: fixture.identity.clone(),
            grants: fixture.grants.clone(),
            session: fixture.session.clone(),
            instance: fixture.instance.clone(),
        };
        let app = ScopedReadApplication::new(
            fixture.authority.clone(),
            fixture.instance.clone(),
            fixture.grants.clone(),
            reader,
        );
        let page = payload(
            app.call(
                &fixture.identity,
                catalog::Request::Session(catalog::Session::Messages {
                    session_ref: fixture.session.0.clone(),
                    cursor: None,
                }),
            )
            .await
            .unwrap(),
        );
        assert_eq!(page["page"]["messages"].as_array().unwrap().len(), 1);
        let result = payload(
            fixture
                .authority
                .indexed_session_call(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.instance,
                    &fixture.search(&fixture.session.0),
                )
                .unwrap(),
        );
        assert_eq!(result["matches"].as_array().unwrap().len(), 1);
        assert_eq!(result["matches"][0]["message_no"], 2);
    }

    #[tokio::test]
    async fn native_fallback_and_continuation_observe_partial_messages() {
        struct PagingReader;
        impl ScopedMessageReader for PagingReader {
            fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> {
                Ok(
                    json!({"messages":[{"id":"a","role":"user","text":"needle first"}],"next_cursor":"next","complete":false}),
                )
            }
            fn supports_native_pagination(&self) -> bool {
                true
            }
            fn read_message_snapshot(
                &mut self,
                _: &SessionAddress,
            ) -> Result<Option<Vec<Value>>, ()> {
                Err(())
            }
            fn read_native_page(
                &mut self,
                _: &SessionAddress,
                cursor: &str,
            ) -> Result<Option<Value>, ()> {
                assert_eq!(cursor, "next");
                Ok(Some(
                    json!({"messages":[{"id":"a","role":"user","text":"needle first"},{"id":"b","role":"user","text":"needle second"}],"next_cursor":null,"complete":true}),
                ))
            }
        }
        let fixture = Fixture::new();
        let app = ScopedReadApplication::new(
            fixture.authority.clone(),
            fixture.instance.clone(),
            fixture.grants.clone(),
            PagingReader,
        );
        let request = |cursor| {
            catalog::Request::Session(catalog::Session::Messages {
                session_ref: fixture.session.0.clone(),
                cursor,
            })
        };
        let first = payload(app.call(&fixture.identity, request(None)).await.unwrap());
        let cursor = first["page"]["next_cursor"].as_str().unwrap().to_owned();
        let second = payload(
            app.call(&fixture.identity, request(Some(cursor)))
                .await
                .unwrap(),
        );
        assert_eq!(second["page"]["messages"].as_array().unwrap().len(), 2);
        let result = payload(
            fixture
                .authority
                .indexed_session_call(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.instance,
                    &fixture.search(&fixture.session.0),
                )
                .unwrap(),
        );
        assert_eq!(result["matches"].as_array().unwrap().len(), 2);
        assert_eq!(result["coverage"], "partial");
        assert_eq!(result["numbering"], "observed");
    }

    #[tokio::test]
    async fn indexed_mcp_reads_never_fetch_history_and_keep_acl_and_error_codes() {
        let fixture = Fixture::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let page = Arc::new(Mutex::new(
            json!({"messages":[],"next_cursor":null,"complete":false}),
        ));
        let app = ScopedReadApplication::new(
            fixture.authority.clone(),
            fixture.instance.clone(),
            fixture.grants.clone(),
            Reader {
                page,
                calls: calls.clone(),
            },
        );
        let search = fixture.search(&fixture.session.0);
        assert_eq!(
            payload(app.call(&fixture.identity, search.clone()).await.unwrap())["code"],
            "index_empty"
        );
        assert_eq!(
            payload(
                app.call(&fixture.identity, fixture.search("missing"))
                    .await
                    .unwrap()
            )["code"],
            "session_unavailable"
        );
        let other = ConnectionIdentity::new(
            Caller::Principal(VerifiedPrincipal {
                id: PrincipalId("bob".into()),
            }),
            None,
        );
        assert_eq!(
            payload(app.call(&other, search).await.unwrap())["code"],
            "session_unavailable"
        );
        assert_eq!(calls.load(Ordering::Relaxed), 0);
    }

    #[tokio::test]
    async fn message_reads_incrementally_feed_search_and_last_without_changing_their_page() {
        let fixture = Fixture::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let first = json!({"messages":[
            {"id":"u","role":"user","text":"needle request"},
            {"id":"a","role":"assistant","text":"first final","phase":"stop","completed":1700000000000_i64},
            {"id":"p","role":"assistant","text":"intermediate","phase":"commentary"}
        ],"next_cursor":null,"complete":false});
        let page = Arc::new(Mutex::new(first.clone()));
        let app = ScopedReadApplication::new(
            fixture.authority.clone(),
            fixture.instance.clone(),
            fixture.grants.clone(),
            Reader {
                page: page.clone(),
                calls: calls.clone(),
            },
        );
        let read = || {
            catalog::Request::Session(catalog::Session::Messages {
                session_ref: fixture.session.0.clone(),
                cursor: None,
            })
        };
        let observed = payload(app.call(&fixture.identity, read()).await.unwrap());
        assert_eq!(observed["page"], first);
        let searched = payload(
            app.call(&fixture.identity, fixture.search(&fixture.session.0))
                .await
                .unwrap(),
        );
        assert_eq!(searched["matches"][0]["message_no"], 1);
        assert_eq!(searched["coverage"], "partial");
        assert_eq!(
            payload(app.call(&fixture.identity, fixture.last()).await.unwrap())["text"],
            "first final"
        );
        assert_eq!(calls.load(Ordering::Relaxed), 1);
        *page.lock().unwrap() = json!({"messages":[
            {"id":"a","role":"assistant","text":"first final"},
            {"id":"p","role":"assistant","text":"intermediate","phase":"commentary"},
            {"id":"z","role":"assistant","text":"second final","phase":"stop","completed":1700000100000_i64}
        ],"next_cursor":null,"complete":false});
        app.call(&fixture.identity, read()).await.unwrap();
        let answer = payload(app.call(&fixture.identity, fixture.last()).await.unwrap());
        assert_eq!(answer["message_no"], 4);
        assert_eq!(answer["text"], "second final");
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        let writer = fixture.authority.read_snapshot().unwrap();
        let count: i64 = writer
            .connection()
            .query_row(
                "SELECT count(*) FROM session_search_messages WHERE message_no>0",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(count, 4, "overlapping tails update existing native IDs");
    }

    #[test]
    fn later_disconnected_tail_advances_last_but_an_older_tail_does_not() {
        let fixture = Fixture::new();
        let observed = |id: &str, stamp: &str| IndexedMessage {
            message_id: id.into(),
            message_no: 1,
            role: "assistant".into(),
            text: id.into(),
            finished_at: Some(stamp.into()),
            timestamp_ms: None,
            is_final: true,
        };
        let observe = |rows: &[IndexedMessage]| {
            fixture
                .authority
                .observe_session_messages(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    rows,
                    false,
                )
                .unwrap()
        };
        observe(&[observed("first", "2026-12-10T10:00:00Z")]);
        observe(&[observed("later", "2026-12-10T11:00:00Z")]);
        observe(&[observed("older", "2026-12-09T10:00:00Z")]);
        let result = fixture
            .authority
            .indexed_session_call(
                &fixture.identity,
                &fixture.grants,
                &fixture.instance,
                &fixture.last(),
            )
            .unwrap();
        assert_eq!(payload(result)["text"], "later");
    }

    #[test]
    fn omitted_finality_preserves_proof_but_explicit_intermediate_revokes_it() {
        let fixture = Fixture::new();
        let observe = |value: Value| {
            fixture
                .authority
                .observe_message_observations(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    &observation::message_observations(&[value]),
                    false,
                )
                .unwrap()
        };
        observe(
            json!({"id":"a","role":"assistant","text":"same","phase":"stop","completed":1700000000000_i64}),
        );
        observe(json!({"id":"a","role":"assistant","text":"same"}));
        let call = || {
            fixture
                .authority
                .indexed_session_call(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.instance,
                    &fixture.last(),
                )
                .unwrap()
        };
        assert_eq!(payload(call())["text"], "same");
        observe(
            json!({"id":"a","role":"assistant","text":"same","phase":"final","completionStatus":"in_progress","endTurn":false}),
        );
        assert_eq!(payload(call())["code"], "no_completed_assistant");
    }

    #[test]
    fn partial_positional_rows_never_replace_old_messages_and_complete_empty_clears() {
        let fixture = Fixture::new();
        let observe = |source: &[u8], complete| {
            fixture
                .authority
                .observe_transcript(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    source,
                    complete,
                )
                .unwrap()
        };
        observe(
            br#"[{"role":"assistant","text":"original","phase":"stop","completed":1700000000000}]"#,
            true,
        );
        observe(br#"[{"role":"assistant","text":"unrelated tail","phase":"stop","completed":1700000100000}]"#,false);
        observe(b"broken {", true);
        let call = || {
            fixture
                .authority
                .indexed_session_call(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.instance,
                    &fixture.last(),
                )
                .unwrap()
        };
        assert_eq!(payload(call())["text"], "original");
        observe(b"[]", true);
        assert_eq!(payload(call())["code"], "no_completed_assistant");
    }

    #[test]
    fn membership_is_rechecked_in_the_content_transaction_after_grant_creation() {
        let fixture = Fixture::new();
        fixture
            .authority
            .observe_session_messages(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                &[row("needle")],
                true,
            )
            .unwrap();
        let result = fixture
            .authority
            .indexed_session_call_with_membership(
                &fixture.identity,
                &fixture.grants,
                &fixture.instance,
                &fixture.search(&fixture.session.0),
                |connection, session| {
                    assert!(!connection.is_autocommit());
                    assert_eq!(session, &fixture.session);
                    Ok(false)
                },
            )
            .unwrap();
        assert_eq!(payload(result)["code"], "session_unavailable");
    }

    #[test]
    fn anchored_partial_window_retains_a_new_message_between_saved_answers() {
        let fixture = Fixture::new();
        let answer = |id: &str, finished: &str| IndexedMessage {
            message_id: id.into(),
            message_no: 0,
            role: "assistant".into(),
            text: id.into(),
            finished_at: Some(finished.into()),
            timestamp_ms: None,
            is_final: true,
        };
        let first = answer("a1", "2026-12-10T00:00:00Z");
        let second = answer("a2", "2026-12-10T00:01:00Z");
        let observe = |rows: &[IndexedMessage], complete| {
            fixture.authority.observe_session_messages(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                rows,
                complete,
            )
        };
        let mut initial: Vec<_> = (1..100).map(|id| row(&format!("old-{id}"))).collect();
        initial.push(first.clone());
        observe(&initial, true).unwrap();
        fixture
            .authority
            .enrich_session_messages(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                &[first.clone(), second.clone()],
            )
            .unwrap();
        let db = Connection::open(fixture.root.path().join("state.db")).unwrap();
        let saved_order = || {
            db.prepare(
                "SELECT message_id,message_no FROM session_search_messages \
                 WHERE message_id IN ('a1','u2','a2') ORDER BY message_no",
            )
            .unwrap()
            .query_map([], |stored| Ok((stored.get::<_, String>(0)?, stored.get::<_, u64>(1)?)))
            .unwrap()
            .collect::<Result<Vec<_>, _>>()
            .unwrap()
        };
        assert_eq!(saved_order(), [("a1".into(), 100), ("a2".into(), 101)]);
        let mut user = row("u2");
        user.text = "needle followup".into();
        let window = [first, user, second];
        let result = observe(&window, false);
        assert!(result.is_ok(), "the anchored partial page must be accepted: {result:?}");
        assert_eq!(
            saved_order(),
            [("a1".into(), 100), ("u2".into(), 101), ("a2".into(), 102)],
            "the full window proves the missing user's place between its saved anchors",
        );
        let search = payload(
            fixture
                .authority
                .indexed_session_call(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.instance,
                    &fixture.search(&fixture.session.0),
                )
                .unwrap(),
        );
        assert_eq!(search["matches"].as_array().unwrap().len(), 1);
        assert!(search["matches"][0]["snippet"].as_str().unwrap().contains("needle"));
        assert_eq!(search["matches"][0]["message_no"], 101);
        assert_eq!(search["coverage"], "partial");
        let last = payload(
            fixture
                .authority
                .indexed_session_call(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.instance,
                    &fixture.last(),
                )
                .unwrap(),
        );
        assert_eq!(last["text"], "a2");
        assert_eq!(last["message_no"], 102);
        assert_eq!(observe(&window, false).unwrap(), 0);
    }

    #[test]
    fn ambiguous_partial_window_preserves_only_confirmed_updates() {
        for anchored in [true, false] {
            let fixture = Fixture::new();
            let observe = |rows: &[IndexedMessage], complete| {
                fixture.authority.observe_session_messages(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    rows,
                    complete,
                )
            };
            observe(&[row("a1"), row("a2"), row("outside")], true).unwrap();
            let mut first = row("a1");
            first.text = "confirmed first update".into();
            let mut second = row("a2");
            second.text = "confirmed second update".into();
            let unknown = row("unplaced");
            let window = if anchored {
                vec![second, unknown, first]
            } else {
                vec![unknown]
            };
            let result = observe(&window, false);
            assert!(result.is_ok(), "confirmed rows remain usable: {result:?}");
            let db = Connection::open(fixture.root.path().join("state.db")).unwrap();
            let saved = db
                .prepare(
                    "SELECT message_id,message_no,content FROM session_search_messages \
                     WHERE message_no>0 ORDER BY message_no",
                )
                .unwrap()
                .query_map([], |stored| {
                    Ok((
                        stored.get::<_, String>(0)?,
                        stored.get::<_, u64>(1)?,
                        stored.get::<_, String>(2)?,
                    ))
                })
                .unwrap()
                .collect::<Result<Vec<_>, _>>()
                .unwrap();
            assert_eq!(
                saved,
                [
                    (
                        "a1".into(),
                        1,
                        if anchored { "confirmed first update" } else { "a1" }.into(),
                    ),
                    (
                        "a2".into(),
                        2,
                        if anchored { "confirmed second update" } else { "a2" }.into(),
                    ),
                    ("outside".into(), 3, "outside".into()),
                ],
                "contradictory anchors or no anchor cannot allocate an unknown row",
            );
        }
    }

    #[test]
    fn ordered_page_restores_a_user_before_a_sparse_completed_answer() {
        let fixture = Fixture::new();
        let final_row = |id: &str, finished: &str| IndexedMessage {
            message_id: id.into(), message_no: 0, role: "assistant".into(),
            text: id.into(), finished_at: Some(finished.into()), timestamp_ms: None,
            is_final: true,
        };
        let first = final_row("a1", "2026-12-10T00:00:00Z");
        let second = final_row("a2", "2026-12-10T00:01:00Z");
        let mut initial: Vec<_> = (1..100).map(|id| row(&format!("old-{id}"))).collect();
        initial.push(first.clone());
        fixture.authority.observe_session_messages(
            &fixture.identity, &fixture.grants, &fixture.session, &fixture.instance,
            &initial, true,
        ).unwrap();
        fixture.authority.enrich_session_messages(
            &fixture.identity, &fixture.grants, &fixture.session, &fixture.instance,
            &[first, second.clone()],
        ).unwrap();
        let mut user = row("u2");
        user.text = "needle followup".into();
        let result = fixture.authority.observe_session_messages(
            &fixture.identity, &fixture.grants, &fixture.session, &fixture.instance,
            &[user, second], false,
        );
        assert!(result.is_ok(), "a native ordered page must restore the omitted user: {result:?}");
        let db = Connection::open(fixture.root.path().join("state.db")).unwrap();
        let saved: Vec<(String, u64)> = db.prepare(
            "SELECT message_id,message_no FROM session_search_messages WHERE message_id IN ('a1','u2','a2') ORDER BY message_no",
        ).unwrap().query_map([], |row| Ok((row.get(0)?, row.get(1)?))).unwrap().collect::<Result<_, _>>().unwrap();
        assert_eq!(saved, [("a1".into(), 100), ("u2".into(), 101), ("a2".into(), 102)]);
        let search = payload(fixture.authority.indexed_session_call(
            &fixture.identity, &fixture.grants, &fixture.instance,
            &fixture.search(&fixture.session.0),
        ).unwrap());
        assert!(search["matches"][0]["snippet"].as_str().unwrap().contains("needle"));
        assert_eq!(search["matches"][0]["message_no"], 101);
        let answer = payload(fixture.authority.indexed_session_call(
            &fixture.identity, &fixture.grants, &fixture.instance, &fixture.last(),
        ).unwrap());
        assert_eq!(answer["text"], "a2");
        assert_eq!(answer["message_no"], 102);
    }

    #[test]
    fn sparse_completed_turns_extend_last_without_inventing_finish_times() {
        let fixture = Fixture::new();
        let final_row = |id: &str| IndexedMessage {
            message_id: id.into(),
            message_no: 1,
            role: "assistant".into(),
            text: id.into(),
            finished_at: None,
            timestamp_ms: None,
            is_final: true,
        };
        let observe = |rows: &[IndexedMessage]| {
            fixture
                .authority
                .enrich_session_messages(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    rows,
                )
                .unwrap()
        };
        assert_eq!(observe(&[row("user"), final_row("first")]), 1);
        assert_eq!(
            observe(&[final_row("first"), row("new user"), final_row("second")]),
            1
        );
        assert_eq!(
            observe(&[final_row("first"), final_row("second")]),
            0,
            "unchanged summaries perform no content updates"
        );
        assert_eq!(
            observe(&[final_row("unanchored older")]),
            0,
            "a disconnected summary cannot prove order without timestamps"
        );
        let result = fixture
            .authority
            .indexed_session_call(
                &fixture.identity,
                &fixture.grants,
                &fixture.instance,
                &fixture.last(),
            )
            .unwrap();
        let last = payload(result);
        assert_eq!(last["text"], "second");
        assert_eq!(last["message_no"], 2);
        assert!(last["finished_at"].is_null());
    }

    #[test]
    fn native_creation_time_survives_text_revision_without_reusing_finality() {
        let fixture = Fixture::new();
        let observe = |value: Value| {
            fixture
                .authority
                .observe_message_observations(
                    &fixture.identity,
                    &fixture.grants,
                    &fixture.session,
                    &fixture.instance,
                    &observation::message_observations(&[value]),
                    false,
                )
                .unwrap()
        };
        observe(
            json!({"id":"a","role":"assistant","text":"old","timestamp":"2026-12-10T12:00:00Z","phase":"stop","completed":1796904000000_i64}),
        );
        observe(json!({"id":"a","role":"assistant","text":"revised","phase":"commentary"}));
        let writer = fixture.authority.read_snapshot().unwrap();
        let (timestamp, finality): (Option<i64>, bool) = writer
            .connection()
            .query_row(
                "SELECT timestamp_ms,is_final FROM session_search_messages WHERE message_id='a'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(timestamp, Some(1796904000000));
        assert!(!finality);
    }

    #[tokio::test]
    async fn unchanged_message_read_reuses_native_finality_without_extra_metadata_rpc() {
        struct MetadataReader {
            calls: Arc<AtomicUsize>,
            metadata: Arc<AtomicUsize>,
        }
        impl ScopedMessageReader for MetadataReader {
            fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> {
                self.calls.fetch_add(1, Ordering::Relaxed);
                Ok(
                    json!({"messages":[{"id":"a","turn_id":"t","role":"assistant","text":"done"}],"next_cursor":null,"complete":false}),
                )
            }
            fn read_index_observation(
                &mut self,
                _: &SessionAddress,
                _: std::time::Instant,
            ) -> Result<Option<Value>, ()> {
                self.metadata.fetch_add(1, Ordering::Relaxed);
                Ok(Some(
                    json!({"turns":[{"id":"t","status":"completed","items":[{"id":"a","type":"agentMessage","phase":"final_answer","text":"done"}]}]}),
                ))
            }
        }
        let fixture = Fixture::new();
        let calls = Arc::new(AtomicUsize::new(0));
        let metadata = Arc::new(AtomicUsize::new(0));
        let app = ScopedReadApplication::new(
            fixture.authority.clone(),
            fixture.instance.clone(),
            fixture.grants.clone(),
            MetadataReader {
                calls: calls.clone(),
                metadata: metadata.clone(),
            },
        );
        let read = || {
            catalog::Request::Session(catalog::Session::Messages {
                session_ref: fixture.session.0.clone(),
                cursor: None,
            })
        };
        let first = payload(app.call(&fixture.identity, read()).await.unwrap());
        app.finish_index_observation().await;
        let second = payload(app.call(&fixture.identity, read()).await.unwrap());
        app.finish_index_observation().await;
        assert_eq!(
            first, second,
            "private terminal metadata cannot change public pages"
        );
        assert_eq!(
            payload(app.call(&fixture.identity, fixture.last()).await.unwrap())["text"],
            "done"
        );
        assert_eq!(calls.load(Ordering::Relaxed), 2);
        assert_eq!(metadata.load(Ordering::Relaxed), 1);
    }

    #[tokio::test]
    async fn ready_page_does_not_wait_for_enrichment_and_late_metadata_cannot_overwrite_a_newer_row()
     {
        struct GatedMetadata {
            entered: Option<tokio::sync::oneshot::Sender<()>>,
            release: std::sync::mpsc::Receiver<()>,
            returned: Arc<AtomicUsize>,
        }
        impl ScopedMessageReader for GatedMetadata {
            fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> {
                Ok(
                    json!({"messages":[{"id":"a","role":"assistant","text":"old"}],"next_cursor":null,"complete":false}),
                )
            }
            fn read_index_observation(
                &mut self,
                _: &SessionAddress,
                _: std::time::Instant,
            ) -> Result<Option<Value>, ()> {
                self.entered.take().unwrap().send(()).unwrap();
                let released = self
                    .release
                    .recv_timeout(std::time::Duration::from_secs(30));
                self.returned.store(1, Ordering::SeqCst);
                released.map_err(|_| ())?;
                Ok(Some(
                    json!({"turns":[{"id":"t","status":"completed","items":[{"id":"a","type":"agentMessage","phase":"final_answer","text":"old"}]}]}),
                ))
            }
        }
        struct SecondApplication(Arc<AtomicUsize>);
        impl ScopedMessageReader for SecondApplication {
            fn read_messages(&mut self, _: &SessionAddress) -> Result<Value, ()> {
                Ok(
                    json!({"messages":[{"id":"a","role":"assistant","text":"old"}],"next_cursor":null,"complete":false}),
                )
            }
            fn read_index_observation(
                &mut self,
                _: &SessionAddress,
                _: std::time::Instant,
            ) -> Result<Option<Value>, ()> {
                self.0.fetch_add(1, Ordering::SeqCst);
                Ok(None)
            }
        }
        let fixture = Fixture::new();
        let slot = crate::application::scoped_stop::mcp_read::IndexObservationSlot::default();
        let (entered, started) = tokio::sync::oneshot::channel();
        let (release, blocked) = std::sync::mpsc::channel();
        let returned = Arc::new(AtomicUsize::new(0));
        let app = ScopedReadApplication::new(
            fixture.authority.clone(),
            fixture.instance.clone(),
            fixture.grants.clone(),
            GatedMetadata {
                entered: Some(entered),
                release: blocked,
                returned: Arc::clone(&returned),
            },
        )
        .with_index_observation_slot(slot.clone());
        let page = payload(
            app.call(
                &fixture.identity,
                catalog::Request::Session(catalog::Session::Messages {
                    session_ref: fixture.session.0.clone(),
                    cursor: None,
                }),
            )
            .await
            .unwrap(),
        );
        assert_eq!(page["page"]["messages"][0]["text"], "old");
        started.await.unwrap();
        assert_eq!(
            returned.load(Ordering::SeqCst),
            0,
            "a ready page must be returned before optional metadata"
        );
        let repeated = Arc::new(AtomicUsize::new(0));
        let next_app = ScopedReadApplication::new(
            fixture.authority.clone(),
            fixture.instance.clone(),
            fixture.grants.clone(),
            SecondApplication(Arc::clone(&repeated)),
        )
        .with_index_observation_slot(slot);
        let second = payload(
            next_app
                .call(
                    &fixture.identity,
                    catalog::Request::Session(catalog::Session::Messages {
                        session_ref: fixture.session.0.clone(),
                        cursor: None,
                    }),
                )
                .await
                .unwrap(),
        );
        assert_eq!(second, page);
        let mut newer = row("a");
        newer.role = "assistant".into();
        newer.text = "new needle".into();
        fixture
            .authority
            .observe_session_messages(
                &fixture.identity,
                &fixture.grants,
                &fixture.session,
                &fixture.instance,
                &[newer],
                false,
            )
            .unwrap();
        release.send(()).unwrap();
        app.finish_index_observation().await;
        next_app.finish_index_observation().await;
        assert_eq!(
            repeated.load(Ordering::SeqCst),
            0,
            "owner slot must survive application recreation"
        );
        let result = payload(
            app.call(&fixture.identity, fixture.search(&fixture.session.0))
                .await
                .unwrap(),
        );
        assert_eq!(result["matches"].as_array().unwrap().len(), 1);
        assert_eq!(
            payload(app.call(&fixture.identity, fixture.last()).await.unwrap())["code"],
            "no_completed_assistant"
        );
    }
}
