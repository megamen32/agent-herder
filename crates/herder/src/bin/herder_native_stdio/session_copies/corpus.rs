//! The installed session-copy collector and TRAZ share this on-disk corpus.
//! Files are immutable by content; SQLite publishes the current version last.
use super::Revision;
use crate::local_owner::transcript_archive::{hash, open_dir, publish, subdir};
use chrono::{DateTime, Datelike, Utc};
use herder::{
    domain::address::{SessionAddress, SessionRef},
    search::messages::IndexedMessage,
};
use rusqlite::{params, Connection, OpenFlags, OptionalExtension, TransactionBehavior};
use serde_json::{json, Value};
use std::{
    fs::{self, File},
    io,
    os::unix::fs::MetadataExt,
    path::Path,
    time::Duration,
};

const CODEC: &str = "herder";

pub(super) struct Source<'a> {
    pub address: &'a SessionAddress,
    pub session: &'a SessionRef,
    pub harness: &'a str,
}

impl Source<'_> {
    pub fn id(&self) -> String {
        format!(
            "{CODEC}/{}",
            hash(&serde_json::to_vec(&(self.address, self.session, self.harness)).unwrap())
        )
    }
}

pub(super) struct Snapshot<'a> {
    source: Source<'a>,
    revision: &'a Revision,
    rows: &'a [IndexedMessage],
    cwd: Option<&'a str>,
    now: DateTime<Utc>,
}

impl<'a> Snapshot<'a> {
    pub fn new(
        source: Source<'a>,
        revision: &'a Revision,
        rows: &'a [IndexedMessage],
        cwd: Option<&'a str>,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            source,
            revision,
            rows,
            cwd,
            now,
        }
    }

    fn metadata(&self) -> Value {
        json!({
            "format": "herder-observed-messages-v1",
            "source": {
                "kind": "scoped-session-search-index",
                "harness": self.source.harness,
                "address": self.source.address,
                "session_ref": self.source.session.0,
                "revision": self.revision.id,
            },
            "cwd": self.cwd,
            "message_count": self.rows.len(),
            "completion": if super::finished(self.rows) { "confirmed" } else { "unconfirmed" },
            "coverage": if self.revision.complete { "complete-indexed-messages" } else { "partial-indexed-messages" },
            "limitations": ["Only messages observed by Herder; native tool records and unobserved history may be absent."]
        })
    }

    fn encode(&self, metadata: &Value) -> serde_json::Result<Vec<u8>> {
        let mut bytes = serde_json::to_vec(metadata)?;
        bytes.push(b'\n');
        for row in self.rows {
            // TRAZ consumes the session_message envelope for ordered text
            // and filters out roles other than user and assistant.
            let data = match row.role.as_str() {
                "assistant" => json!({"content":[{"type":"text","text":row.text}]}),
                _ => json!({"text":row.text}),
            };
            serde_json::to_writer(
                &mut bytes,
                &json!({
                    "table": "session_message",
                    "row": {
                        "id": row.message_id, "seq": row.message_no, "type": row.role,
                        "data": data, "time_created": row.timestamp_ms,
                        "finished_at": row.finished_at, "is_final": row.is_final,
                    }
                }),
            )?;
            bytes.push(b'\n');
        }
        Ok(bytes)
    }

    fn month(&self) -> String {
        self.rows
            .iter()
            .find_map(|row| {
                row.timestamp_ms
                    .and_then(DateTime::<Utc>::from_timestamp_millis)
                    .filter(|date| (2000..2100).contains(&date.year()))
            })
            .unwrap_or(self.now)
            .format("%Y-%m")
            .to_string()
    }
}

pub(super) struct Corpus {
    dir: File,
    index: Connection,
}

fn private(meta: &fs::Metadata) -> bool {
    // SAFETY: geteuid has no arguments or preconditions.
    meta.mode() & 0o077 == 0 && meta.uid() == unsafe { libc::geteuid() }
}

impl Corpus {
    pub fn open(root: &Path) -> io::Result<Self> {
        let dir = open_dir(root)?;
        let path = root.join("index.sqlite");
        let meta = fs::symlink_metadata(&path)?;
        if !private(&dir.metadata()?) || !meta.is_file() || meta.nlink() != 1 || !private(&meta) {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "corpus must be private and owner-owned",
            ));
        }
        let index = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )
        .map_err(io::Error::other)?;
        index
            .busy_timeout(Duration::from_millis(100))
            .map_err(io::Error::other)?;
        Ok(Self { dir, index })
    }

    pub fn has(&self, key: &str, mark: &str) -> rusqlite::Result<bool> {
        self.index.query_row(
            "SELECT EXISTS(SELECT 1 FROM sessions WHERE key=?1 AND mark=?2)",
            [key, mark],
            |r| r.get(0),
        )
    }

    pub fn save(&self, key: &str, snapshot: Snapshot<'_>) -> io::Result<bool> {
        let metadata = snapshot.metadata();
        let mark = &snapshot.revision.id;
        let confirmed = super::finished(snapshot.rows);
        if !can_publish(&self.index, key, mark, confirmed).map_err(io::Error::other)? {
            return Ok(false);
        }
        let data = snapshot.encode(&metadata).map_err(io::Error::other)?;
        let packed = ruzstd::encoding::compress_to_vec(
            data.as_slice(),
            ruzstd::encoding::CompressionLevel::Fastest,
        );
        let sha = hash(&packed);
        let month = snapshot.month();
        let name = format!("{sha}.jsonl.zst");
        let relative = format!("{CODEC}/{month}/{name}");
        let directory = subdir(&self.dir, CODEC)?;
        let month_dir = subdir(&directory, &month)?;
        // The archive path is content-addressed. A crash or index lock after
        // publication leaves only an unreferenced file, reused on retry.
        publish(&month_dir, &name, &packed)?;
        month_dir.sync_all()?;
        directory.sync_all()?;
        self.dir.sync_all()?;
        let tx = rusqlite::Transaction::new_unchecked(&self.index, TransactionBehavior::Immediate)
            .map_err(io::Error::other)?;
        if !can_publish(&tx, key, mark, confirmed).map_err(io::Error::other)? {
            return Ok(false);
        }
        tx.execute(
            "INSERT INTO sessions(key,host,harness,session,mark,path,stored_sha,stored_bytes,raw_bytes,meta,copied_at)
             VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(key) DO UPDATE SET mark=excluded.mark,path=excluded.path,
               stored_sha=excluded.stored_sha,stored_bytes=excluded.stored_bytes,
               raw_bytes=excluded.raw_bytes,meta=excluded.meta,copied_at=excluded.copied_at",
            params![key, snapshot.source.address.instance.node.0, CODEC, snapshot.source.session.0,
                mark, relative, sha, packed.len(), data.len(), metadata.to_string(), snapshot.now.to_rfc3339()],
        ).map_err(io::Error::other)?;
        tx.commit().map_err(io::Error::other)?;
        Ok(true)
    }
}

/// Older Herder copies predate `completion`, but were written only after a
/// confirmed reply. Keep the last confirmed copy while a new turn is in flight.
fn can_publish(db: &Connection, key: &str, mark: &str, confirmed: bool) -> rusqlite::Result<bool> {
    db.query_row(
        "SELECT mark IS NOT ?2
          AND (?3 OR json_extract(meta, '$.completion') IS 'unconfirmed')
         FROM sessions WHERE key=?1",
        params![key, mark, confirmed],
        |r| r.get(0),
    )
    .optional()
    .map(|result| result.unwrap_or(true))
}

#[cfg(test)]
mod tests {
    use super::*;
    use herder::domain::address::{InstanceRef, NodeRef};
    use std::{io::Read, os::unix::fs::PermissionsExt};

    fn fixture() -> (
        SessionAddress,
        SessionRef,
        Revision,
        [IndexedMessage; 2],
        DateTime<Utc>,
    ) {
        let address = SessionAddress {
            instance: InstanceRef {
                node: NodeRef("test-node".into()),
                instance_id: "one-account".into(),
            },
            native_session_id: "native-id".into(),
        };
        let session = SessionRef("session-ref".into());
        let revision = Revision {
            id: "messages:v2:partial:fixture".into(),
            complete: false,
        };
        let rows = [
            super::super::test_row(1, "user", "find the failure", false),
            super::super::test_row(2, "assistant", "recovered using a durable receipt", true),
        ];
        (
            address,
            session,
            revision,
            rows,
            DateTime::from_timestamp(1_798_500_000, 0).unwrap(),
        )
    }

    #[test]
    fn wire_records_keep_order_provenance_and_coverage() {
        let (address, session, revision, rows, now) = fixture();
        let source = Source {
            address: &address,
            session: &session,
            harness: "fast-agent",
        };
        assert_eq!(
            source.id(),
            Source {
                address: &address,
                session: &session,
                harness: "fast-agent"
            }
            .id()
        );
        assert_ne!(
            source.id(),
            Source {
                address: &address,
                session: &session,
                harness: "chatgpt"
            }
            .id()
        );
        let snapshot = Snapshot::new(source, &revision, &rows, Some("/tmp/project"), now);
        let metadata = snapshot.metadata();
        assert_eq!(
            metadata["source"]["address"]["native_session_id"],
            "native-id"
        );
        assert_eq!(metadata["source"]["session_ref"], "session-ref");
        assert_eq!(metadata["source"]["harness"], "fast-agent");
        assert_eq!(metadata["coverage"], "partial-indexed-messages");
        assert_eq!(metadata["message_count"], 2);
        assert_eq!(snapshot.month(), now.format("%Y-%m").to_string());
        let bytes = snapshot.encode(&metadata).unwrap();
        let parsed: Vec<Value> = serde_json::Deserializer::from_slice(&bytes)
            .into_iter()
            .map(Result::unwrap)
            .collect();
        assert_eq!(parsed[0], metadata);
        assert_eq!(parsed[1]["row"]["data"]["text"], "find the failure");
        assert_eq!(
            parsed[2]["row"]["data"]["content"][0]["text"],
            "recovered using a durable receipt"
        );
    }

    #[test]
    fn completed_copy_is_registered_decompressible_and_repeatable() {
        let dir = tempfile::tempdir().unwrap();
        fs::set_permissions(dir.path(), fs::Permissions::from_mode(0o700)).unwrap();
        let path = dir.path().join("index.sqlite");
        let db = Connection::open(&path).unwrap();
        db.execute_batch(
            "CREATE TABLE sessions (key TEXT PRIMARY KEY, host TEXT, harness TEXT,
            session TEXT, mark TEXT, path TEXT, stored_sha TEXT, stored_bytes INTEGER,
            raw_bytes INTEGER, meta TEXT, copied_at TEXT);",
        )
        .unwrap();
        drop(db);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
        let (address, session, revision, rows, now) = fixture();
        let source_db = Connection::open_in_memory().unwrap();
        source_db.execute_batch(
            "CREATE TABLE session_search_state(session_ref TEXT, snapshot_id TEXT, content_truncated INTEGER);
             CREATE TABLE session_search_messages(session_ref TEXT, message_id TEXT, message_no INTEGER,
                 role TEXT, content TEXT, finished_at TEXT, timestamp_ms INTEGER, is_final INTEGER);",
        ).unwrap();
        let address_key = herder::search::index::canonical_session_ref(&address).unwrap();
        source_db
            .execute(
                "INSERT INTO session_search_state VALUES(?1,?2,1)",
                params![address_key, revision.id],
            )
            .unwrap();
        for row in rows {
            source_db
                .execute(
                    "INSERT INTO session_search_messages VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                    params![
                        address_key,
                        row.message_id,
                        row.message_no,
                        row.role,
                        row.text,
                        row.finished_at,
                        row.timestamp_ms,
                        row.is_final
                    ],
                )
                .unwrap();
        }
        let revision = super::super::revision(&source_db, &address_key)
            .unwrap()
            .unwrap();
        let rows = super::super::messages(&source_db, &address_key).unwrap();
        let snapshot = || {
            Snapshot::new(
                Source {
                    address: &address,
                    session: &session,
                    harness: "fast-agent",
                },
                &revision,
                &rows,
                None,
                now,
            )
        };
        let key = snapshot().source.id();
        let corpus = Corpus::open(&dir.path().canonicalize().unwrap()).unwrap();
        assert!(!corpus.has(&key, &revision.id).unwrap());
        let unconfirmed_revision = Revision {
            id: "messages:v2:partial:later".into(),
            complete: false,
        };
        let open_turn = || {
            Snapshot::new(
                Source {
                    address: &address,
                    session: &session,
                    harness: "fast-agent",
                },
                &unconfirmed_revision,
                &rows[..1],
                None,
                now,
            )
        };
        assert!(corpus.save(&key, open_turn()).unwrap());
        assert!(corpus.has(&key, &unconfirmed_revision.id).unwrap());
        assert!(super::super::finished(&rows));
        assert!(corpus.save(&key, snapshot()).unwrap());
        assert!(!corpus.save(&key, open_turn()).unwrap());
        assert!(corpus.has(&key, &revision.id).unwrap());
        assert!(!corpus.save(&key, snapshot()).unwrap());
        let relative: String = corpus.index.query_row(
            "SELECT path FROM sessions WHERE key=?1 AND harness='herder' AND json_extract(meta, '$.source.address.native_session_id')='native-id'",
            [&key], |row| row.get(0),
        ).unwrap();
        let bytes = fs::read(dir.path().join(relative)).unwrap();
        let mut text = String::new();
        ruzstd::decoding::StreamingDecoder::new(bytes.as_slice())
            .unwrap()
            .read_to_string(&mut text)
            .unwrap();
        assert!(text.contains("recovered using a durable receipt"));
    }
}
