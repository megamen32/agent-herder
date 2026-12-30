//! Archive finished conversation snapshots the owner has already observed.
//! This pass never opens a browser, calls a harness, or requests an export.
use super::{owner_opencode::BoundOwner, owner_reads};
use corpus::Corpus;
use herder::{
    domain::address::{InstanceRef, SessionAddress, SessionRef},
    search::{index::canonical_session_ref, messages::IndexedMessage},
};
use rusqlite::{Connection, OptionalExtension, params};
use std::{collections::HashMap, path::PathBuf, sync::Arc};

#[path = "session_copies/corpus.rs"]
mod corpus;

const BATCH: usize = 256;
const WRITE_BUDGET: usize = 8;

#[derive(Default)]
struct Sweep {
    after: HashMap<(PathBuf, String), String>,
}

#[derive(PartialEq, Eq)]
struct Revision {
    id: String,
    complete: bool,
}

#[derive(Default)]
pub(super) struct Worker(Option<tokio::task::JoinHandle<Sweep>>);

impl Worker {
    /// Share the owner's existing periodic scan. Archive work cannot delay
    /// either the next scan or the callbacks dispatched by this one.
    pub(super) async fn kick(&mut self, owners: Arc<Vec<Arc<BoundOwner>>>) {
        let Some(root) = std::env::var_os("HERDER_SESSION_COPY_CORPUS") else {
            return;
        };
        let mut sweep = match self.0.take() {
            Some(job) if job.is_finished() => job.await.unwrap_or_default(),
            Some(job) => {
                self.0 = Some(job);
                return;
            }
            None => Sweep::default(),
        };
        self.0 = Some(tokio::task::spawn_blocking(move || {
            sweep.run(&owners, &PathBuf::from(root));
            sweep
        }));
    }
}

impl Sweep {
    fn run(&mut self, owners: &[Arc<BoundOwner>], root: &std::path::Path) {
        let corpus = match Corpus::open(root) {
            Ok(corpus) => corpus,
            Err(error) => {
                herder::application::log_queue::line(format!(
                    "session copies: corpus unavailable: {error}"
                ));
                return;
            }
        };
        for owner in owners {
            let after = self
                .after
                .entry((owner.policy.db.clone(), owner.instance.instance_id.clone()))
                .or_default();
            if let Err(code) = collect(owner, &corpus, after) {
                herder::application::log_queue::line(format!(
                    "session copies: instance={} cause={code}",
                    owner.instance.instance_id
                ));
            }
        }
    }
}

fn candidates(
    db: &Connection,
    instance: &InstanceRef,
    after: &str,
) -> rusqlite::Result<Vec<(SessionRef, SessionAddress)>> {
    let mut statement = db.prepare(
        "SELECT session_ref,native_session_id FROM session_bindings
         WHERE node_ref=?1 AND instance_id=?2 AND session_ref>?3
         ORDER BY session_ref LIMIT ?4",
    )?;
    statement
        .query_map(
            params![instance.node.0, instance.instance_id, after, BATCH],
            |row| {
                Ok((
                    SessionRef(row.get(0)?),
                    SessionAddress {
                        instance: instance.clone(),
                        native_session_id: row.get(1)?,
                    },
                ))
            },
        )?
        .collect()
}

fn revision(db: &Connection, key: &str) -> rusqlite::Result<Option<Revision>> {
    db.query_row(
        "SELECT snapshot_id, NOT content_truncated FROM session_search_state
         WHERE session_ref=?1 AND snapshot_id GLOB 'messages:v2:*'",
        [key],
        |row| {
            Ok(Revision {
                id: row.get(0)?,
                complete: row.get(1)?,
            })
        },
    )
    .optional()
}

fn messages(db: &Connection, key: &str) -> rusqlite::Result<Vec<IndexedMessage>> {
    let mut statement = db.prepare(
        "SELECT message_id, message_no, role, content, finished_at, timestamp_ms, is_final
         FROM session_search_messages
         WHERE session_ref=?1 AND message_no>0
         ORDER BY message_no",
    )?;
    statement
        .query_map([key], |row| {
            Ok(IndexedMessage {
                message_id: row.get(0)?,
                message_no: row.get(1)?,
                role: row.get(2)?,
                text: row.get(3)?,
                finished_at: row.get(4)?,
                timestamp_ms: row.get(5)?,
                is_final: row.get(6)?,
            })
        })?
        .collect()
}

fn finished(rows: &[IndexedMessage]) -> bool {
    rows.iter()
        .rfind(|row| matches!(row.role.as_str(), "user" | "assistant"))
        .is_some_and(|row| row.role == "assistant" && row.is_final && !row.text.trim().is_empty())
}

fn collect(owner: &BoundOwner, corpus: &Corpus, after: &mut String) -> Result<(), &'static str> {
    let policy = &owner.policy;
    let (candidates, exhausted) = {
        let db = owner_reads::read_store(policy)?;
        let version: i64 = db
            .pragma_query_value(None, "user_version", |row| row.get(0))
            .map_err(|_| "index_unavailable")?;
        if version != 5 {
            return Ok(());
        }
        let bindings = candidates(&db, &owner.instance, after).map_err(|_| "index_unavailable")?;
        let exhausted = bindings.len() < BATCH;
        let mut candidates = Vec::new();
        for (reference, address) in bindings {
            let key = canonical_session_ref(&address).map_err(|_| "invalid_source")?;
            let observed = revision(&db, &key).map_err(|_| "index_unavailable")?;
            candidates.push((reference, address, key, observed));
        }
        (candidates, exhausted)
    };
    let mut written = 0;
    for (session, address, address_key, observed) in candidates {
        if let Some(observed) = observed {
            let source = corpus::Source {
                address: &address,
                session: &session,
                harness: &owner.harness,
            };
            match collect_one(owner, corpus, source, &address_key, &observed) {
                Ok(copied) => written += usize::from(copied),
                Err("unauthorized") => {}
                Err(code) => {
                    // A broken source must not starve the rest of the corpus. The
                    // next sweep revisits it from durable evidence.
                    herder::application::log_queue::line(format!(
                        "session copies: instance={} cause={code}",
                        owner.instance.instance_id
                    ));
                }
            }
        }
        *after = session.0;
        if written == WRITE_BUDGET {
            return Ok(());
        }
    }
    if exhausted {
        after.clear();
    }
    Ok(())
}

fn collect_one(
    owner: &BoundOwner,
    corpus: &Corpus,
    source: corpus::Source<'_>,
    address_key: &str,
    observed: &Revision,
) -> Result<bool, &'static str> {
    let source_id = source.id();
    if corpus
        .has(&source_id, &observed.id)
        .map_err(|_| "corpus_unavailable")?
    {
        return Ok(false);
    }
    let policy = &owner.policy;
    let session = source.session;
    if &owner_reads::authorize(&owner.identity, policy, &owner.instance, session)? != source.address
    {
        return Err("invalid_source");
    }
    let (rows, workspace) = {
        let db = owner_reads::read_store(policy)?;
        if revision(&db, address_key)
            .map_err(|_| "index_unavailable")?
            .as_ref()
            != Some(observed)
        {
            // The source changed after enumeration; do not copy a mixed revision.
            return Ok(false);
        }
        let rows = messages(&db, address_key).map_err(|_| "index_unavailable")?;
        if !finished(&rows) {
            return Ok(false);
        }
        let workspace =
            herder::application::scoped_stop::registration::read_workspace(&db, session)
                .ok()
                .and_then(|state| state.workspace);
        (rows, workspace)
    };
    let cwd = workspace.as_ref().map(|workspace| workspace.path.as_str());
    let now = chrono::Utc::now();
    let snapshot = corpus::Snapshot::new(source, observed, &rows, cwd, now);
    corpus
        .save(&source_id, snapshot)
        .map_err(|_| "archive_write_failed")
}

#[cfg(test)]
fn test_row(n: u64, role: &str, text: &str, is_final: bool) -> IndexedMessage {
    IndexedMessage {
        message_id: format!("msg-{n}"),
        message_no: n,
        role: role.into(),
        text: text.into(),
        finished_at: None,
        timestamp_ms: None,
        is_final,
    }
}

#[test]
fn unfinished_messages_do_not_hide_or_publish_a_finished_copy() {
    let user = test_row(1, "user", "question", false);
    let partial = test_row(2, "assistant", "streaming", false);
    let done = test_row(2, "assistant", "answer", true);
    for (rows, expected) in [
        (vec![], false),
        (vec![user.clone()], false),
        (vec![user.clone(), partial], false),
        (vec![user.clone(), done.clone()], true),
        (vec![done, user], false),
    ] {
        assert_eq!(finished(&rows), expected);
    }
}
