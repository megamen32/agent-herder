use super::{Question, Record, Result, Scope};
use rusqlite::{Connection, OptionalExtension, params};
use serde_json::Value;
use std::path::Path;

pub struct Store(Connection);

impl Store {
    pub(crate) fn resumed_for_key(&self,scope:&Scope,key:&str)->Result<bool>{
        let namespace=serde_json::to_string(scope).map_err(|_|"invalid_scope")?;
        self.0.query_row("SELECT EXISTS(SELECT 1 FROM requests WHERE scope=?1 AND creation_key=?2 AND receipt IS NOT NULL AND resolution IS NOT NULL)",params![namespace,key],|r|r.get(0)).map_err(|_|"store_unavailable")
    }
    pub fn pending(&self, scope:&Scope)->Result<Record>{
        let namespace=serde_json::to_string(scope).map_err(|_|"invalid_scope")?;
        let id:String=self.0.query_row(
            "SELECT id FROM requests WHERE scope=?1 AND receipt IS NULL AND NOT EXISTS
             (SELECT 1 FROM request_waits WHERE request_id=id AND timed_out=1) ORDER BY rowid LIMIT 1",
            [namespace],|r|r.get(0)).optional().map_err(|_|"store_unavailable")?.ok_or("request_not_found")?;
        self.get(scope,&id)
    }
    /// Background/panel listing must not create a request DB or migrate it.
    pub fn open_for_panel(path: &Path) -> Result<Option<Self>> {
        match std::fs::metadata(path) {
            Ok(_) => Connection::open_with_flags(path,rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map(|db|Some(Self(db))).map_err(|_|"human_request_store_unavailable"),
            Err(error) if error.kind()==std::io::ErrorKind::NotFound => Ok(None),
            Err(_) => Err("human_request_store_unavailable"),
        }
    }

    /// The owner adapter must reauthorize every returned scope against its
    /// current registry generation before displaying it. Never return answers.
    pub fn pending_for_panel(&self, principal: &str, instance: &str, limit: usize) -> Result<(Vec<(Scope, Record)>, bool)> {
        let limit = limit.clamp(1, 500);
        let mut statement = self.0.prepare(
            "SELECT scope,id FROM requests WHERE json_extract(scope,'$.principal')=?1
             AND json_extract(scope,'$.instance')=?2 AND resolution IS NULL AND receipt IS NULL
             AND NOT EXISTS(SELECT 1 FROM request_waits w WHERE w.request_id=requests.id AND w.timed_out=1)
             ORDER BY rowid LIMIT ?3"
        ).map_err(|_| "store_unavailable")?;
        let rows = statement.query_map(params![principal, instance, (limit+1) as i64], |r| {
            Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?))
        }).map_err(|_| "store_unavailable")?;
        let mut pending = Vec::new();
        let mut partial = false;
        for (index,row) in rows.enumerate() {
            if index >= limit { partial=true;break; }
            let (scope,id) = row.map_err(|_| "store_unavailable")?;
            let scope: Scope = serde_json::from_str(&scope).map_err(|_| "store_unavailable")?;
            let record = self.get(&scope,&id)?;
            if record.status == "pending" {
                pending.push((scope,record));
            }
        }
        Ok((pending,partial))
    }

    pub fn has_outstanding(&self, scope: &Scope) -> Result<bool> {
        self.0.query_row(
            "SELECT EXISTS(SELECT 1 FROM requests r WHERE json_extract(r.scope,'$.generation')=?1 AND json_extract(r.scope,'$.instance')=?2 AND json_extract(r.scope,'$.session_ref')=?3 AND json_extract(r.scope,'$.native_session_id')=?4 AND r.receipt IS NULL AND NOT EXISTS(SELECT 1 FROM request_waits w WHERE w.request_id=r.id AND w.timed_out=1))",
            params![scope.generation, scope.instance, scope.session_ref, scope.native_session_id], |r| r.get(0),
        ).map_err(|_| "human_request_store_unavailable")
    }
    /// Independent package database alongside the protected owner authority.
    pub fn open(path: &Path) -> Result<Self> {
        let db = Connection::open(path).map_err(|_| "human_request_store_unavailable")?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS requests (
            id TEXT PRIMARY KEY, scope TEXT NOT NULL, creation_key TEXT NOT NULL,
            question TEXT NOT NULL, resolution TEXT, receipt TEXT,
            UNIQUE(scope, creation_key));
            CREATE TABLE IF NOT EXISTS request_waits(
                request_id TEXT PRIMARY KEY, wait_id TEXT NOT NULL, timed_out INTEGER NOT NULL DEFAULT 0)",
        )
        .map_err(|_| "human_request_store_unavailable")?;
        Ok(Self(db))
    }

    pub fn create(&self, scope: &Scope, key: &str, question: &Question) -> Result<Record> {
        self.create_replacing(scope,key,question,None)
    }

    pub fn supersede(&self,scope:&Scope,old:&str,key:&str,question:&Question)->Result<Record>{
        self.create_replacing(scope,key,question,Some(old))
    }

    fn create_replacing(&self,scope:&Scope,key:&str,question:&Question,old:Option<&str>)->Result<Record>{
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
        if let Some(old)=old {
            let receipt=serde_json::json!({"bound":false,"superseded_by":id});
            let changed=tx.execute("UPDATE requests SET receipt=?3 WHERE scope=?1 AND id=?2 AND id!=?4 AND resolution IS NOT NULL AND receipt IS NULL",
                params![namespace,old,receipt.to_string(),id]).map_err(|_|"store_unavailable")?;
            if changed!=1 {return Err("resolution_changed");}
        }
        tx.commit().map_err(|_| "store_unavailable")?;
        crate::mcp::catalog_watch::question_changed();
        self.get(scope, &id)
    }

    /// Preserve the TS identity and any resolution already made in Rust.
    pub fn import_pending(&self, scope: &Scope, id: &str, question: &Question) -> Result<()> {
        let namespace = serde_json::to_string(scope).map_err(|_| "invalid_scope")?;
        let body = serde_json::to_string(question).map_err(|_| "invalid_question")?;
        let changed = self
            .0
            .execute(
                "INSERT INTO requests(id,scope,creation_key,question) VALUES(?1,?2,?3,?4)
             ON CONFLICT(id) DO UPDATE SET creation_key=excluded.creation_key
             WHERE scope=excluded.scope AND creation_key=excluded.creation_key
               AND question=excluded.question",
                params![id, namespace, format!("legacy-ts:{id}"), body],
            )
            .map_err(|_| "store_unavailable")?;
        if changed != 1 {
            return Err("idempotency_conflict");
        }
        crate::mcp::catalog_watch::question_changed();
        Ok(())
    }

    pub fn get(&self, scope: &Scope, id: &str) -> Result<Record> {
        let namespace = serde_json::to_string(scope).map_err(|_| "invalid_scope")?;
        let (body, resolution, receipt, expired): (String, Option<String>, Option<String>,bool) = self
            .0
            .query_row(
                "SELECT question,resolution,receipt,EXISTS(SELECT 1 FROM request_waits WHERE request_id=id AND timed_out=1) FROM requests WHERE scope=?1 AND id=?2",
                params![namespace, id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()
            .map_err(|_| "store_unavailable")?
            .ok_or("request_not_found")?;
        Ok(Record {
            request_id: id.into(),
            question: serde_json::from_str(&body).map_err(|_| "store_unavailable")?,
            status: if expired || receipt.as_deref().is_some_and(|raw| raw.contains(r#""withdrawn":true"#)) {
                "cancelled"
            } else if receipt.is_some() {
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
                "UPDATE requests SET resolution=?3 WHERE scope=?1 AND id=?2 AND resolution IS NULL AND NOT EXISTS(SELECT 1 FROM request_waits WHERE request_id=?2 AND timed_out=1)",
                params![namespace, id, reference],
            )
            .map_err(|_| "store_unavailable")?;
        crate::mcp::catalog_watch::question_changed();
        let record = self.get(scope, id)?;
        if record.status == "cancelled" {
            return Err("request_cancelled");
        }
        Ok(record)
    }

    /// Automation binds an exact scoped wait before it can claim a timeout.
    pub fn bind_wait(&self, scope: &Scope, id: &str, wait: &str) -> Result<()> {
        if wait.is_empty() {
            return Err("invalid_wait");
        }
        let namespace = serde_json::to_string(scope).map_err(|_| "invalid_scope")?;
        let changed=self.0.execute("INSERT INTO request_waits(request_id,wait_id)
            SELECT id,?3 FROM requests WHERE scope=?1 AND id=?2
            ON CONFLICT(request_id) DO UPDATE SET wait_id=excluded.wait_id WHERE wait_id=excluded.wait_id",
            params![namespace,id,wait]).map_err(|_|"store_unavailable")?;
        if changed != 1 {
            return Err("wait_binding_conflict");
        }
        Ok(())
    }

    /// Returns true only when this wait owns the timeout, including its replay.
    pub fn timeout_wait(&self, scope: &Scope, id: &str, wait: &str) -> Result<bool> {
        let namespace = serde_json::to_string(scope).map_err(|_| "invalid_scope")?;
        let tx = self
            .0
            .unchecked_transaction()
            .map_err(|_| "store_unavailable")?;
        tx.execute(
            "UPDATE request_waits SET timed_out=1 WHERE request_id=?2 AND wait_id=?3
            AND EXISTS(SELECT 1 FROM requests WHERE scope=?1 AND id=?2 AND resolution IS NULL)",
            params![namespace, id, wait],
        )
        .map_err(|_| "store_unavailable")?;
        let won = tx
            .query_row(
                "SELECT w.timed_out FROM request_waits w JOIN requests r ON r.id=w.request_id
            WHERE r.scope=?1 AND r.id=?2 AND w.wait_id=?3",
                params![namespace, id, wait],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| "store_unavailable")?
            .ok_or("wait_not_bound")?;
        tx.commit().map_err(|_| "store_unavailable")?;
        if won {crate::mcp::catalog_watch::question_changed();}
        Ok(won)
    }

    /// Creation keys of the chat's questions that still wait for a human and were
    /// created under `prefix` (an automation's namespace).
    pub fn open_keys(&self, scope: &Scope, prefix: &str) -> Result<Vec<String>> {
        let namespace = serde_json::to_string(scope).map_err(|_| "invalid_scope")?;
        let mut stmt = self
            .0
            .prepare(
                "SELECT creation_key FROM requests WHERE scope=?1 AND receipt IS NULL AND resolution IS NULL
                 AND substr(creation_key,1,length(?2))=?2 ORDER BY rowid",
            )
            .map_err(|_| "store_unavailable")?;
        let keys = stmt
            .query_map(params![namespace, prefix], |row| row.get::<_, String>(0))
            .map_err(|_| "store_unavailable")?
            .collect::<std::result::Result<Vec<_>, _>>()
            .map_err(|_| "store_unavailable")?;
        Ok(keys)
    }

    /// The automation that asked no longer needs an answer (the chat moved on
    /// without it). Only a question nobody has answered yet is withdrawn.
    pub fn withdraw(&self, scope: &Scope, key: &str) -> Result<bool> {
        let namespace = serde_json::to_string(scope).map_err(|_| "invalid_scope")?;
        let changed = self
            .0
            .execute(
                "UPDATE requests SET receipt=?3 WHERE scope=?1 AND creation_key=?2 AND receipt IS NULL AND resolution IS NULL",
                params![namespace, key, r#"{"withdrawn":true}"#],
            )
            .map_err(|_| "store_unavailable")?;
        if changed==1 {crate::mcp::catalog_watch::question_changed();}
        Ok(changed == 1)
    }

    /// The owner's own answer from the inbox. The first answer wins; the
    /// caller compares the stored one to tell a replay from a lost race.
    pub fn admit_owner(&self, scope: &Scope, id: &str, text: &str) -> Result<Record> {
        if text.trim().is_empty() || text.len() > 8192 || text.chars().any(char::is_control) {
            return Err("invalid_resolution_ref");
        }
        let namespace = serde_json::to_string(scope).map_err(|_| "invalid_scope")?;
        self.0
            .execute(
                "UPDATE requests SET resolution=?3 WHERE scope=?1 AND id=?2 AND resolution IS NULL AND receipt IS NULL AND NOT EXISTS(SELECT 1 FROM request_waits WHERE request_id=?2 AND timed_out=1)",
                params![namespace, id, super::choices::owner_resolution(text)],
            )
            .map_err(|_| "store_unavailable")?;
        crate::mcp::catalog_watch::question_changed();
        self.get(scope, id)
    }

    /// Owner answers kept but not yet confirmed in the asking chat. After a
    /// restart they are delivered again under the same key, so at most once.
    pub fn undelivered_owner_answers(&self, principal: &str, instance: &str) -> Result<Vec<(Scope, Record)>> {
        let mut statement = self.0.prepare(
            "SELECT scope,id FROM requests WHERE json_extract(scope,'$.principal')=?1
             AND json_extract(scope,'$.instance')=?2 AND receipt IS NULL AND resolution LIKE 'owner-answer:%'
             ORDER BY rowid LIMIT 50"
        ).map_err(|_| "store_unavailable")?;
        let rows = statement.query_map(params![principal, instance], |r| {
            Ok((r.get::<_,String>(0)?, r.get::<_,String>(1)?))
        }).map_err(|_| "store_unavailable")?;
        let mut out = Vec::new();
        for row in rows {
            let (scope, id) = row.map_err(|_| "store_unavailable")?;
            let scope: Scope = serde_json::from_str(&scope).map_err(|_| "store_unavailable")?;
            let record = self.get(&scope, &id)?;
            out.push((scope, record));
        }
        Ok(out)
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
    fn withdraw_closes_only_an_unanswered_question_of_that_chat() {
        let temp = |label: &str| {
            std::env::temp_dir().join(format!(
                "herder-human-request-withdraw-{label}-{}-{}.sqlite",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap()
                    .as_nanos()
            ))
        };
        let scope = Scope {
            principal: "alice".into(),
            generation: "g".into(),
            instance: "i".into(),
            session_ref: "session:a".into(),
            native_session_id: "native-a".into(),
        };
        let question = Question {
            kind: Kind::User,
            question: "Нажать кнопку?".into(),
            incident_ref: None,
            choices: Default::default(),
        };

        let path = temp("open");
        let store = Store::open(&path).unwrap();
        let record = store.create(&scope, "handoff:1", &question).unwrap();
        assert!(!store.withdraw(&scope, "handoff:other").unwrap());
        assert!(store.has_outstanding(&scope).unwrap(), "another key leaves the question open");
        assert_eq!(store.open_keys(&scope, "handoff:").unwrap(), vec!["handoff:1".to_owned()], "only this automation's open questions");
        assert!(store.open_keys(&scope, "stall:").unwrap().is_empty());
        assert!(store.withdraw(&scope, "handoff:1").unwrap());
        assert!(!store.has_outstanding(&scope).unwrap());
        assert_eq!(store.get(&scope, &record.request_id).unwrap().status, "cancelled", "a withdrawn question never reads as resumed");
        assert!(!store.withdraw(&scope, "handoff:1").unwrap(), "nothing left to withdraw");
        assert!(store.open_keys(&scope, "handoff:").unwrap().is_empty());
        drop(store);

        let path_answered = temp("answered");
        let store = Store::open(&path_answered).unwrap();
        let record = store.create(&scope, "handoff:2", &question).unwrap();
        store.admit(&scope, &record.request_id, "answer-in-flight").unwrap();
        assert!(!store.withdraw(&scope, "handoff:2").unwrap(), "an admitted answer is still delivered");
        assert!(store.open_keys(&scope, "handoff:").unwrap().is_empty(), "an admitted answer is no longer an open question");
        assert!(store.has_outstanding(&scope).unwrap());
        drop(store);
        let _ = (std::fs::remove_file(&path), std::fs::remove_file(&path_answered));
    }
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
            choices: Default::default(),
        };
        let store = Store::open(&path).unwrap();
        let id = store.create(&scope, "key", &question).unwrap().request_id;
        assert_eq!(store.pending(&scope).unwrap().request_id,id);
        assert!(store.pending(&Scope{principal:"other".into(),..scope.clone()}).is_err());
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
        store.bind_wait(&scope, &id, "wait-a").unwrap();
        assert_eq!(
            store.bind_wait(&scope, &id, "foreign").unwrap_err(),
            "wait_binding_conflict"
        );
        let expired = store
            .create(&scope, "second", &question)
            .unwrap()
            .request_id;
        store.bind_wait(&scope, &expired, "wait-b").unwrap();
        assert!(store.timeout_wait(&scope, &expired, "wait-b").unwrap());
        assert!(store.timeout_wait(&scope, &expired, "wait-b").unwrap());
        assert_eq!(
            store.admit(&scope, &expired, "late").unwrap_err(),
            "request_cancelled"
        );
        let canonical = "6944969d-ac29-5003-fba0-a545f0c2891c";
        store.admit(&scope, &id, canonical).unwrap();
        assert!(!store.timeout_wait(&scope, &id, "wait-a").unwrap());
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
        assert!(!store.resumed_for_key(&scope,"key").unwrap());
        assert_eq!(pending.resolution_ref.as_deref(), Some(canonical));
        let receipt = json!({"native_id":"native-input","target":"n"});
        store.confirm(&scope, &id, &receipt).unwrap();
        assert!(store.resumed_for_key(&scope,"key").unwrap());
        assert!(!store.resumed_for_key(&foreign,"key").unwrap());
        assert!(store.supersede(&scope,&id,"orphan",&changed).is_err());
        assert!(store.pending(&scope).is_err());
        let old=store.create(&scope,"old",&question).unwrap();
        store.admit(&scope,&old.request_id,"answer").unwrap();
        let next=store.supersede(&scope,&old.request_id,"new",&changed).unwrap();
        assert_eq!(store.pending(&scope).unwrap().request_id,next.request_id);
        assert_eq!(store.get(&scope,&old.request_id).unwrap().receipt.unwrap()["superseded_by"],next.request_id);
        drop(store);
        let final_record = Store::open(&path).unwrap().get(&scope, &id).unwrap();
        assert_eq!(final_record.status, "resumed");
        assert_eq!(final_record.receipt, Some(receipt));
        assert_eq!(final_record.question, question);
        std::fs::remove_file(path).unwrap();
    }
}

#[cfg(test)]
mod panel_tests {
    use super::*;
    use crate::application::human_request::Kind;
    #[test]
    fn panel_lists_only_unanswered_owner_instance_requests_without_creating_a_database() {
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("requests.sqlite3");
        assert!(Store::open_for_panel(&path).unwrap().is_none());
        assert!(!path.exists());
        let store=Store::open(&path).unwrap();
        let scope=Scope{principal:"owner".into(),generation:"g".into(),instance:"local".into(),
            session_ref:"session".into(),native_session_id:"native".into()};
        let q=Question{kind:Kind::User,question:"Which?".into(),incident_ref:None,choices:Default::default()};
        let first=store.create(&scope,"one",&q).unwrap();
        let answer=store.create(&scope,"answered",&q).unwrap();
        let expired=store.create(&scope,"expired",&q).unwrap();
        store.admit(&scope,&answer.request_id,"opaque").unwrap();
        store.bind_wait(&scope,&expired.request_id,"wait").unwrap();
        store.timeout_wait(&scope,&expired.request_id,"wait").unwrap();
        let other=Scope{principal:"other".into(),..scope.clone()};
        store.create(&other,"foreign",&q).unwrap();
        let remote=Scope{instance:"remote".into(),..scope.clone()};
        store.create(&remote,"remote",&q).unwrap();
        let second=store.create(&scope,"two",&q).unwrap();
        drop(store);
        let read=Store::open_for_panel(&path).unwrap().unwrap();
        let (rows,partial)=read.pending_for_panel("owner","local",1).unwrap();
        assert!(partial);
        assert_eq!(rows[0].0,scope);
        assert_eq!(rows[0].1.request_id,first.request_id);
        let (rows,partial)=read.pending_for_panel("owner","local",500).unwrap();
        assert!(!partial);
        assert_eq!(rows.iter().map(|(_,r)|r.request_id.as_str()).collect::<Vec<_>>(),
            vec![first.request_id.as_str(),second.request_id.as_str()]);
        assert!(rows.iter().all(|(_,r)|r.resolution_ref.is_none()&&r.receipt.is_none()));
    }

    #[test]
    fn an_owner_answer_is_kept_once_and_waits_for_its_delivery_receipt() {
        let dir=tempfile::tempdir().unwrap();
        let path=dir.path().join("owner.sqlite3");
        let store=Store::open(&path).unwrap();
        let scope=Scope{principal:"owner".into(),generation:"g".into(),instance:"local".into(),
            session_ref:"session".into(),native_session_id:"native".into()};
        let q=Question{kind:Kind::User,question:"Which?".into(),incident_ref:None,choices:Default::default()};
        let id=store.create(&scope,"pick",&q).unwrap().request_id;
        let first=store.admit_owner(&scope,&id,"Ответ владельца на вопрос \"Which?\": A").unwrap();
        let second=store.admit_owner(&scope,&id,"Ответ владельца на вопрос \"Which?\": B").unwrap();
        assert_eq!(first.resolution_ref,second.resolution_ref,"the first answer wins");
        assert_eq!(crate::application::human_request::choices::owner_text(second.resolution_ref.as_deref()),
            Some("Ответ владельца на вопрос \"Which?\": A"));
        assert!(store.pending_for_panel("owner","local",500).unwrap().0.is_empty(),"an answered question leaves the inbox");
        drop(store);
        let store=Store::open(&path).unwrap(); // a restart before the delivery receipt
        let waiting=store.undelivered_owner_answers("owner","local").unwrap();
        assert_eq!(waiting.iter().map(|(_,r)|r.request_id.as_str()).collect::<Vec<_>>(),vec![id.as_str()]);
        assert!(store.undelivered_owner_answers("other","local").unwrap().is_empty());
        store.confirm(&scope,&id,&json!({"native_id":"m1"})).unwrap();
        assert!(store.undelivered_owner_answers("owner","local").unwrap().is_empty(),"a confirmed delivery is not repeated");
        let notice=store.create(&scope,"notice",&q).unwrap().request_id;
        store.admit(&scope,&notice,"opaque").unwrap();
        assert!(store.undelivered_owner_answers("owner","local").unwrap().is_empty(),"a Notice Place answer keeps its own path");
    }
}
