//! Isolated building blocks for a future resource-wait transport integration.
//! These do not start a subscription, dispatcher, or workflow continuation.
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, PartialEq, Eq)]
pub enum Action {
    Subscribe,
    Read,
    Idle,
    Complete,
    Unsubscribe,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ResourceWait {
    pub owner: String,
    pub run: String,
    pub position: String,
    pub target: String,
    pub uri: String,
    pub deadline_ms: u64,
    pub cursor: Option<String>,
    subscribed: bool,
    reading: bool,
    dirty: bool,
    completed: bool,
}

impl ResourceWait {
    pub fn new(
        owner: &str,
        run: &str,
        position: &str,
        target: &str,
        uri: &str,
        deadline_ms: u64,
    ) -> Self {
        Self {
            owner: owner.into(),
            run: run.into(),
            position: position.into(),
            target: target.into(),
            uri: uri.into(),
            deadline_ms,
            cursor: None,
            subscribed: false,
            reading: false,
            dirty: false,
            completed: false,
        }
    }

    pub fn acknowledge(&mut self, nonempty: bool) -> Result<Action, &'static str> {
        if !nonempty {
            return Err("empty subscription acknowledgement");
        }
        self.subscribed = true;
        self.reading = true;
        Ok(Action::Read)
    }

    pub fn notify(&mut self) -> Action {
        if !self.subscribed || self.completed {
            return Action::Idle;
        }
        if self.reading {
            self.dirty = true;
            Action::Idle
        } else {
            self.reading = true;
            Action::Read
        }
    }

    pub fn read_complete(&mut self, matched: bool, cursor: Option<String>) -> Action {
        if !self.reading {
            return Action::Idle;
        }
        self.cursor = cursor;
        if matched {
            self.completed = true;
            self.reading = false;
            return Action::Complete;
        }
        if self.dirty {
            self.dirty = false;
            return Action::Read;
        }
        self.reading = false;
        Action::Idle
    }

    pub fn recover(&mut self) -> Action {
        self.subscribed = false;
        self.reading = false;
        self.dirty = false;
        if self.completed {
            Action::Complete
        } else {
            Action::Subscribe
        }
    }

    pub fn cancel(&mut self) -> Action {
        let subscribed = std::mem::replace(&mut self.subscribed, false);
        self.reading = false;
        self.dirty = false;
        if subscribed {
            Action::Unsubscribe
        } else {
            Action::Idle
        }
    }
}

#[derive(Clone, Copy)]
pub struct JobKey<'a> {
    pub owner: &'a str,
    pub target: &'a str,
    pub browser_id: &'a str,
    pub queue_id: &'a str,
    pub message_id: &'a str,
}

pub struct Admission(Connection);

impl Admission {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(5))?;
        db.execute_batch("CREATE TABLE IF NOT EXISTS browser_jobs (owner TEXT NOT NULL, target TEXT NOT NULL, browser_id TEXT NOT NULL, queue_id TEXT NOT NULL, message_id TEXT NOT NULL, conversation_id TEXT NOT NULL, reply_id TEXT NOT NULL, PRIMARY KEY(owner,target,browser_id,queue_id,message_id)); CREATE TABLE IF NOT EXISTS resource_waits (owner TEXT NOT NULL, run TEXT NOT NULL, position TEXT NOT NULL, state TEXT NOT NULL, PRIMARY KEY(owner,run,position))")?;
        Ok(Self(db))
    }

    pub fn admit(
        &self,
        key: &JobKey<'_>,
        conversation: &str,
        reply_id: &str,
    ) -> rusqlite::Result<bool> {
        self.0
            .execute(
                "INSERT OR IGNORE INTO browser_jobs VALUES (?1,?2,?3,?4,?5,?6,?7)",
                params![
                    key.owner,
                    key.target,
                    key.browser_id,
                    key.queue_id,
                    key.message_id,
                    conversation,
                    reply_id
                ],
            )
            .map(|rows| rows == 1)
    }

    pub fn route(&self, key: &JobKey<'_>) -> rusqlite::Result<Option<(String, String)>> {
        self.0.query_row("SELECT conversation_id,reply_id FROM browser_jobs WHERE owner=?1 AND target=?2 AND browser_id=?3 AND queue_id=?4 AND message_id=?5", params![key.owner,key.target,key.browser_id,key.queue_id,key.message_id], |row| Ok((row.get(0)?,row.get(1)?))).optional()
    }

    pub fn save_wait(&self, wait: &ResourceWait) -> rusqlite::Result<()> {
        let state = serde_json::to_string(wait)
            .map_err(|error| rusqlite::Error::ToSqlConversionFailure(Box::new(error)))?;
        self.0.execute("INSERT INTO resource_waits VALUES (?1,?2,?3,?4) ON CONFLICT(owner,run,position) DO UPDATE SET state=excluded.state", params![wait.owner,wait.run,wait.position,state])?;
        Ok(())
    }

    pub fn load_wait(
        &self,
        owner: &str,
        run: &str,
        position: &str,
    ) -> rusqlite::Result<Option<ResourceWait>> {
        let state: Option<String> = self
            .0
            .query_row(
                "SELECT state FROM resource_waits WHERE owner=?1 AND run=?2 AND position=?3",
                params![owner, run, position],
                |row| row.get(0),
            )
            .optional()?;
        state
            .map(|state| {
                serde_json::from_str(&state).map_err(|error| {
                    rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        Box::new(error),
                    )
                })
            })
            .transpose()
    }
}

pub struct Chunks {
    id: String,
    size: usize,
    bytes: Vec<u8>,
    done: bool,
}

impl Chunks {
    pub fn new(id: &str, size: usize) -> Self {
        Self {
            id: id.into(),
            size,
            bytes: Vec::new(),
            done: false,
        }
    }

    pub fn push(
        &mut self,
        id: &str,
        offset: usize,
        encoded: &str,
        end: bool,
    ) -> Result<Option<String>, &'static str> {
        if self.done || id != self.id || offset != self.bytes.len() {
            return Err("invalid chunk identity or offset");
        }
        let chunk = STANDARD.decode(encoded).map_err(|_| "invalid base64")?;
        if chunk.len() > 16384
            || self
                .bytes
                .len()
                .checked_add(chunk.len())
                .is_none_or(|n| n > self.size || n > 65536)
        {
            return Err("chunk or content too large");
        }
        if end != (self.bytes.len() + chunk.len() == self.size) {
            return Err("invalid end marker");
        }
        self.bytes.extend(chunk);
        if !end {
            return Ok(None);
        }
        let value = String::from_utf8(self.bytes.clone()).map_err(|_| "invalid utf8")?;
        self.done = true;
        Ok(Some(value))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ack_read_race_coalesces_and_restart_reconciles() {
        let mut wait = ResourceWait::new("owner", "run", "call", "target", "uri", 100);
        assert_eq!(
            wait.acknowledge(false),
            Err("empty subscription acknowledgement")
        );
        assert_eq!(wait.acknowledge(true), Ok(Action::Read));
        wait.notify();
        wait.notify();
        assert_eq!(wait.read_complete(false, None), Action::Read);
        assert_eq!(wait.read_complete(false, None), Action::Idle);
        let encoded = serde_json::to_string(&wait).unwrap();
        let mut recovered: ResourceWait = serde_json::from_str(&encoded).unwrap();
        assert_eq!(recovered.recover(), Action::Subscribe);
        assert_eq!(recovered.acknowledge(true), Ok(Action::Read));
        assert_eq!(
            recovered.read_complete(true, Some("cursor".into())),
            Action::Complete
        );
        assert_eq!(recovered.cancel(), Action::Unsubscribe);
        assert_eq!(recovered.recover(), Action::Complete);
    }

    #[test]
    fn admission_is_owner_and_queue_bound_and_durable() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("jobs.sqlite");
        let db = Admission::open(&path).unwrap();
        let key = JobKey {
            owner: "a",
            target: "t",
            browser_id: "b",
            queue_id: "q",
            message_id: "m",
        };
        assert!(db.admit(&key, "conversation", "reply").unwrap());
        assert!(
            !Admission::open(&path)
                .unwrap()
                .admit(&key, "conversation", "reply")
                .unwrap()
        );
        assert_eq!(
            db.route(&key).unwrap(),
            Some(("conversation".into(), "reply".into()))
        );
        assert!(
            db.admit(
                &JobKey {
                    owner: "other",
                    ..key
                },
                "conversation",
                "reply"
            )
            .unwrap()
        );
        assert!(
            db.admit(
                &JobKey {
                    queue_id: "new",
                    ..key
                },
                "conversation",
                "reply"
            )
            .unwrap()
        );
    }

    #[test]
    fn wait_checkpoint_is_durable_and_owner_bound() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("wait.sqlite");
        let db = Admission::open(&path).unwrap();
        let mut wait = ResourceWait::new("owner", "run", "call", "target", "uri", 100);
        wait.acknowledge(true).unwrap();
        db.save_wait(&wait).unwrap();
        let db = Admission::open(&path).unwrap();
        assert!(db.load_wait("other", "run", "call").unwrap().is_none());
        let mut loaded = db.load_wait("owner", "run", "call").unwrap().unwrap();
        assert_eq!(loaded.target, "target");
        assert_eq!(loaded.recover(), Action::Subscribe);
    }

    #[test]
    fn chunks_validate_offsets_and_decode_only_after_end() {
        let mut content = Chunks::new("content", 4);
        assert!(content.push("other", 0, "8J+Y", false).is_err());
        assert!(content.push("content", 1, "8J+Y", false).is_err());
        assert!(content.push("content", 0, "8J+Y", false).unwrap().is_none());
        assert_eq!(
            content.push("content", 3, "gA==", true).unwrap().unwrap(),
            "😀"
        );
        assert!(content.push("content", 4, "", true).is_err());
    }
}
