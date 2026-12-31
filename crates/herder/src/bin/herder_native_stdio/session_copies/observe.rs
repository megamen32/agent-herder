//! A bounded background read of registered, authorized sessions. Prefer recent
//! deliveries, but leave room for sessions changed outside Herder.
use super::{owner_reads, BoundOwner};
use herder::{
    adapters::profiles::{self, ArchiveRead},
    domain::address::{InstanceRef, SessionRef},
    mcp::catalog::{Access, Dispatched, Request, Session},
};
use rusqlite::{params, Connection};
use std::{collections::HashMap, path::PathBuf, sync::Arc};

const FAIR: usize = 2;
const RECENT: usize = 3;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Read {
    CapturedTurn,
    History,
}

fn read_kind(harness: &str, available: bool) -> Option<Read> {
    if !available {
        return None;
    }
    match profiles::profile(harness).archive_read {
        ArchiveRead::CapturedTurn => Some(Read::CapturedTurn),
        ArchiveRead::History => Some(Read::History),
        ArchiveRead::IndexedOnly => None,
    }
}

fn request(kind: Read, reference: &SessionRef) -> Dispatched {
    let session_ref = reference.0.clone();
    let action = match kind {
        Read::CapturedTurn => Session::ObserveForArchive { session_ref },
        Read::History => Session::Messages {
            session_ref,
            cursor: None,
            last: Some(200),
        },
    };
    Dispatched {
        request: Request::Session(action),
        access: Access::Read,
    }
}

fn candidates(
    db: &Connection,
    instance: &InstanceRef,
    principal: &str,
    since: i64,
    after: &mut String,
) -> rusqlite::Result<Vec<SessionRef>> {
    let mut statement = db.prepare(
        "SELECT session_ref FROM session_bindings
         WHERE node_ref=?1 AND instance_id=?2 AND session_ref>?3
         ORDER BY session_ref LIMIT ?4",
    )?;
    let fair = statement
        .query_map(
            params![instance.node.0, instance.instance_id, after.as_str(), FAIR],
            |row| row.get::<_, String>(0).map(SessionRef),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    let next = if fair.len() < FAIR {
        String::new()
    } else {
        fair.last().unwrap().0.clone()
    };
    let mut statement = db.prepare(
        "SELECT b.session_ref FROM session_bindings b JOIN intents d
           ON d.target=b.session_ref AND d.principal=?3
         WHERE b.node_ref=?1 AND b.instance_id=?2
           AND d.state IN ('admitted','confirmed')
           AND d.updated_at>=strftime('%Y-%m-%dT%H:%M:%S',?4,'unixepoch')
         GROUP BY b.session_ref ORDER BY max(d.updated_at) DESC, b.session_ref LIMIT ?5",
    )?;
    let mut selected = statement
        .query_map(
            params![
                instance.node.0,
                instance.instance_id,
                principal,
                since,
                RECENT
            ],
            |row| row.get::<_, String>(0).map(SessionRef),
        )?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for target in fair {
        if !selected.contains(&target) {
            selected.push(target);
        }
    }
    *after = next;
    Ok(selected)
}

pub(super) struct Batch {
    owner: Arc<BoundOwner>,
    kind: Read,
    targets: Vec<SessionRef>,
}

impl Batch {
    async fn read(self) -> (Arc<BoundOwner>, Vec<SessionRef>) {
        for target in &self.targets {
            // Call through the ordinary per-owner read admission and ACL. The
            // read updates the index; the response body is neither kept nor logged.
            let _ = self
                .owner
                .server
                .panel_call(request(self.kind, target))
                .await;
        }
        (self.owner, self.targets)
    }
}

#[derive(Default)]
pub(super) struct Cursor(HashMap<(PathBuf, InstanceRef), String>);

impl Cursor {
    pub(super) fn plan(&mut self, owners: &[Arc<BoundOwner>], since: i64) -> Vec<Batch> {
        owners
            .iter()
            .filter_map(|owner| {
                let kind = read_kind(&owner.harness, owner.adapter_available)?;
                let after = self
                    .0
                    .entry((owner.policy.db.clone(), owner.instance.clone()))
                    .or_default();
                let targets = match owner_reads::read_store(&owner.policy).and_then(|db| {
                    candidates(
                        &db,
                        &owner.instance,
                        &owner.policy.principal.0,
                        since,
                        after,
                    )
                    .map_err(|_| "index_unavailable")
                }) {
                    Ok(targets) if targets.is_empty() => return None,
                    Ok(targets) => targets,
                    Err(code) => {
                        super::report(owner, code);
                        return None;
                    }
                };
                Some(Batch {
                    owner: owner.clone(),
                    kind,
                    targets,
                })
            })
            .collect()
    }
}

pub(super) async fn refresh(batches: Vec<Batch>) -> Vec<(Arc<BoundOwner>, Vec<SessionRef>)> {
    let mut reads = tokio::task::JoinSet::new();
    for batch in batches {
        reads.spawn(batch.read());
    }
    let mut done = Vec::new();
    while let Some(joined) = reads.join_next().await {
        match joined {
            Ok(batch) => done.push(batch),
            Err(_) => herder::application::log_queue::line(
                "session copies: archive read task failed".to_owned(),
            ),
        }
    }
    done
}

#[cfg(test)]
mod tests {
    use super::*;
    use herder::domain::address::NodeRef;

    #[test]
    fn only_the_captured_turn_path_is_used_for_browser_sessions() {
        for (harness, available, expected) in [
            ("chatgpt", true, Some(Read::CapturedTurn)),
            ("chatgpt", false, None),
            ("deepseek", true, None),
            ("zai", true, None),
            ("browser-chat", true, None),
            ("fast-agent", true, Some(Read::History)),
            ("hermes", true, Some(Read::History)),
        ] {
            assert_eq!(read_kind(harness, available), expected);
        }
        let session = SessionRef("session:sample".into());
        let planned = request(Read::CapturedTurn, &session);
        assert_eq!(planned.access, Access::Read);
        assert!(
            matches!(planned.request, Request::Session(Session::ObserveForArchive { session_ref }) if session_ref == session.0)
        );
        assert!(matches!(
            request(Read::History, &session).request,
            Request::Session(Session::Messages {
                last: Some(200),
                ..
            })
        ));
    }

    #[test]
    fn recent_delivery_does_not_starve_the_fair_cursor() {
        let db = Connection::open_in_memory().unwrap();
        db.execute_batch(
            "CREATE TABLE session_bindings (session_ref TEXT, node_ref TEXT, instance_id TEXT);
             CREATE TABLE intents (target TEXT, principal TEXT, state TEXT, updated_at TEXT);
             INSERT INTO session_bindings VALUES
               ('a','node','one'),('b','node','one'),('c','node','one'),('d','node','one'),
               ('elsewhere','other','one');
             INSERT INTO intents VALUES
               ('elsewhere','me','confirmed','2026-12-30T00:01:00Z'),
               ('b','unrelated','confirmed','2026-12-30T00:01:00Z'),
               ('d','me','confirmed','2026-12-30T00:00:01Z');",
        )
        .unwrap();
        let instance = InstanceRef {
            node: NodeRef("node".into()),
            instance_id: "one".into(),
        };
        let since = chrono::DateTime::parse_from_rfc3339("2026-12-30T00:00:00Z")
            .unwrap()
            .timestamp();
        let mut after = String::new();
        for expected in [
            vec!["d", "a", "b"],
            vec!["d", "c"],
            vec!["d"],
            vec!["d", "a", "b"],
        ] {
            let targets = candidates(&db, &instance, "me", since, &mut after).unwrap();
            assert_eq!(
                targets
                    .into_iter()
                    .map(|session| session.0)
                    .collect::<Vec<_>>(),
                expected
            );
        }
    }
}
