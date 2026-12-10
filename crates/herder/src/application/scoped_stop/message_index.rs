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
use std::collections::{BTreeMap, BTreeSet, VecDeque};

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
    let anchors: Vec<_> = rows
        .iter()
        .enumerate()
        .filter_map(|(offset, row)| {
            known
                .get(&row.message_id)
                .map(|number| i128::from(*number) - offset as i128)
        })
        .collect();
    let anchor = anchors
        .first()
        .copied()
        .filter(|first| anchors.iter().all(|other| other == first));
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

/// JSONL sometimes omits item IDs. Reuse an already indexed native ID for an
/// identical observed message before falling back to its source position.
fn reuse_native_ids(
    connection: &Connection,
    session: &str,
    rows: &mut [IndexedMessage],
) -> Result<(), &'static str> {
    if !rows
        .iter()
        .any(|row| row.message_id.starts_with("position:"))
    {
        return Ok(());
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
    let mut ids: BTreeMap<(String, String), VecDeque<String>> = BTreeMap::new();
    for entry in entries {
        let (id, role, content) = entry.map_err(|_| "index_unavailable")?;
        ids.entry((role, content)).or_default().push_back(id);
    }
    for row in rows {
        if row.message_id.starts_with("position:")
            && let Some(id) = ids
                .get_mut(&(row.role.clone(), row.text.clone()))
                .and_then(VecDeque::pop_front)
        {
            row.message_id = id;
        }
    }
    Ok(())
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
        self.observe_messages_inner(identity, grants, session, instance, &rows, complete, false)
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
        self.observe_messages_inner(identity, grants, session, instance, rows, complete, false)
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
        self.observe_messages_inner(identity, grants, session, instance, &rows, false, true)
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
    ) -> Result<usize, &'static str> {
        authorize(identity, grants, session)?;
        let (_gate, mut writer) = self.lock().map_err(|_| "index_unavailable")?;
        let address = binding(&writer, session, instance, &self.generation)?;
        v5(writer.connection())?;
        let key = canonical_session_ref(&address).map_err(|_| "index_unavailable")?;
        let observed: Vec<_> = rows
            .iter()
            .filter(|row| complete || !row.positional_id)
            .collect();
        let mut rows: Vec<_> = observed.iter().map(|row| row.message.clone()).collect();
        if complete {
            reuse_native_ids(writer.connection(), &key, &mut rows)?;
        }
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
            messages::numbering(writer.connection(), &key, &ids).map_err(|e| e.code())?;
        let disconnected = !complete
            && numbering.next_message_no > 1
            && numbering.known.is_empty()
            && !rows.is_empty();
        let later =
            disconnected && !enrichment && later_completed_tail(writer.connection(), &key, &rows)?;
        let (mut rows, sparse_extension) = if enrichment {
            sparse_numbered(
                writer.connection(),
                &key,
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
            (
                numbered(
                    &rows,
                    &numbering.known,
                    numbering.next_message_no,
                    complete,
                    enrichment,
                ),
                false,
            )
        };
        if disconnected || sparse_extension {
            // This proves only a later observed window, never continuous coverage.
            writer
                .connection()
                .execute(
                    "UPDATE session_search_state SET content_truncated=1 WHERE session_ref=?1",
                    [&key],
                )
                .map_err(|_| "index_unavailable")?;
        }
        if rows.is_empty() && !complete {
            return Ok(0);
        }
        // A normalized history page can omit terminal metadata retained by an
        // earlier exact turn observation. Equal native IDs and text preserve it.
        for row in &mut rows {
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
        let changed = if complete {
            messages::upsert_complete_messages(writer.connection_mut(), &key, &rows)
        } else {
            messages::upsert_messages(writer.connection_mut(), &key, &rows)
        }
        .map_err(|e| e.code())?;
        Ok(changed.inserted + changed.updated)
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
        let observed = observation::transcript_observation(bytes);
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
mod tests {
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
        path::PathBuf,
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
        root: PathBuf,
        authority: ScopedAuthority,
        instance: InstanceRef,
        identity: ConnectionIdentity,
        session: SessionRef,
        grants: Vec<Grant>,
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
    impl Fixture {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let root = std::env::temp_dir().join(format!(
                "herder-message-index-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&root).unwrap();
            fs::set_permissions(&root, fs::Permissions::from_mode(0o700)).unwrap();
            let db = root.join("state.db");
            let gate = root.join("gate");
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
            fn read_index_observation(&mut self, _: &SessionAddress) -> Result<Option<Value>, ()> {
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
        let second = payload(app.call(&fixture.identity, read()).await.unwrap());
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
}
