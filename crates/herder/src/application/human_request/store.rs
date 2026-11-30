use super::{Question, Record, Result, Scope};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::path::Path;

pub struct Store(Connection);

impl Store {
    /// Independent package database alongside the protected owner authority.
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path).map_err(|_| "human_request_store_unavailable")?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS requests (
            id TEXT PRIMARY KEY, scope TEXT NOT NULL, creation_key TEXT NOT NULL,
            question TEXT NOT NULL, resolution TEXT, receipt TEXT,
            UNIQUE(scope, creation_key))",
        )
        .map_err(|_| "human_request_store_unavailable")?;
        Ok(Self(db))
    }

    pub fn create(&self, scope: &Scope, key: &str, question: &Question) -> Result<Record> {
        if key.is_empty()
            || key.len() > 4096
            || question.question.trim().is_empty()
            || question.question.len() > 4096
        {
            return Err("invalid_request");
        }
        let namespace = serde_json::to_string(scope).map_err(|_| "invalid_scope")?;
        let body = serde_json::to_string(question).map_err(|_| "invalid_question")?;
        let tx = self
            .0
            .unchecked_transaction()
            .map_err(|_| "store_unavailable")?;
        let id: String = tx
            .query_row(
                "INSERT INTO requests(id,scope,creation_key,question)
             VALUES(lower(hex(randomblob(4))||'-'||hex(randomblob(2))||'-4'||substr(hex(randomblob(2)),2)||'-8'||substr(hex(randomblob(2)),2)||'-'||hex(randomblob(6))),?1,?2,?3)
             ON CONFLICT(scope,creation_key) DO UPDATE SET creation_key=excluded.creation_key
             WHERE question=excluded.question RETURNING id",
                params![namespace, key, body],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| "store_unavailable")?
            .ok_or("idempotency_conflict")?;
        tx.commit().map_err(|_| "store_unavailable")?;
        self.get(scope, &id)
    }

    pub fn get(&self, scope: &Scope, id: &str) -> Result<Record> {
        let namespace = serde_json::to_string(scope).map_err(|_| "invalid_scope")?;
        let (body, resolution, receipt): (String, Option<String>, Option<String>) = self
            .0
            .query_row(
                "SELECT question,resolution,receipt FROM requests WHERE scope=?1 AND id=?2",
                params![namespace, id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
            )
            .optional()
            .map_err(|_| "store_unavailable")?
            .ok_or("request_not_found")?;
        Ok(Record {
            request_id: id.into(),
            question: serde_json::from_str(&body).map_err(|_| "store_unavailable")?,
            status: if receipt.is_some() {
                "resumed"
            } else if resolution.is_some() {
                "resuming"
            } else {
                "pending"
            }
            .into(),
            resolution_ref: resolution,
            receipt: receipt
                .map(|s| serde_json::from_str(&s))
                .transpose()
                .map_err(|_| "store_unavailable")?,
        })
    }

    /// Commit the first opaque reference before attempting keyed delivery.
    pub fn admit(&self, scope: &Scope, id: &str, reference: &str) -> Result<Record> {
        if reference.trim().is_empty()
            || reference.len() > 512
            || reference.chars().any(char::is_control)
        {
            return Err("invalid_resolution_ref");
        }
        let namespace = serde_json::to_string(scope).map_err(|_| "invalid_scope")?;
        self.0
            .execute(
                "UPDATE requests SET resolution=?3 WHERE scope=?1 AND id=?2 AND resolution IS NULL",
                params![namespace, id, reference],
            )
            .map_err(|_| "store_unavailable")?;
        self.get(scope, id)
    }

    pub fn confirm(&self, scope: &Scope, id: &str, receipt: &Value) -> Result<Record> {
        let namespace = serde_json::to_string(scope).map_err(|_| "invalid_scope")?;
        self.0.execute("UPDATE requests SET receipt=?3 WHERE scope=?1 AND id=?2 AND resolution IS NOT NULL AND receipt IS NULL",
            params![namespace,id,receipt.to_string()]).map_err(|_| "store_unavailable")?;
        self.get(scope, id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::application::human_request::Kind;
    use serde_json::json;
    #[test]
    fn first_answer_and_exact_receipt_survive_restart_and_foreign_reads() {
        let path = std::env::temp_dir().join(format!(
            "herder-human-test-{}-{}.sqlite",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let scope = Scope {
            principal: "alice".into(),
            generation: "g".into(),
            instance: "i".into(),
            session_ref: "s".into(),
            native_session_id: "n".into(),
        };
        let question = Question {
            kind: Kind::User,
            question: "Continue?".into(),
            incident_ref: Some("test-incident".into()),
        };
        let store = Store::open(&path).unwrap();
        let id = store.create(&scope, "key", &question).unwrap().request_id;
        assert_eq!(
            store.create(&scope, "key", &question).unwrap().request_id,
            id
        );
        let mut changed = question.clone();
        changed.question = "Other?".into();
        assert_eq!(
            store.create(&scope, "key", &changed).unwrap_err(),
            "idempotency_conflict"
        );
        let canonical = "6944969d-ac29-5003-fba0-a545f0c2891c";
        store.admit(&scope, &id, canonical).unwrap();
        drop(store);
        let store = Store::open(&path).unwrap();
        let foreign = Scope {
            principal: "bob".into(),
            ..scope.clone()
        };
        assert_eq!(store.get(&foreign, &id).unwrap_err(), "request_not_found");
        assert_eq!(
            store.admit(&foreign, &id, "different").unwrap_err(),
            "request_not_found"
        );
        let pending = store.admit(&scope, &id, "different").unwrap();
        assert_eq!(pending.status, "resuming");
        assert_eq!(pending.resolution_ref.as_deref(), Some(canonical));
        let receipt = json!({"native_id":"native-input","target":"n"});
        store.confirm(&scope, &id, &receipt).unwrap();
        drop(store);
        let final_record = Store::open(&path).unwrap().get(&scope, &id).unwrap();
        assert_eq!(final_record.status, "resumed");
        assert_eq!(final_record.receipt, Some(receipt));
        assert_eq!(final_record.question, question);
        std::fs::remove_file(path).unwrap();
    }
}
