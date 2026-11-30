use super::{Error, Result, Store, decode, required};
use rusqlite::OptionalExtension;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize)]
#[serde(
    tag = "action",
    rename_all = "snake_case",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
enum Request {
    Read {
        project: String,
    },
    Write {
        project: String,
        if_match: u64,
        text: String,
    },
}

impl Store {
    pub fn memory(&self, args: Value) -> Result<Value> {
        let request: Request = decode(args)?;
        let project = required(
            match &request {
                Request::Read { project } | Request::Write { project, .. } => project,
            },
            512,
        )?;
        self.transaction(|db| {
            // Match the existing coordinator table so migrated revisions retain their identity.
            db.execute_batch("CREATE TABLE IF NOT EXISTS memory(project TEXT PRIMARY KEY,revision INTEGER NOT NULL,body TEXT NOT NULL)")?;
            let (revision, body): (u64, String) = db.query_row(
                "SELECT revision,body FROM memory WHERE project=?", [project],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()?.unwrap_or_default();
            let Request::Write { if_match, text, .. } = &request else {
                return Ok(json!({"ok":true,"revision":revision,"text":body}));
            };
            if text.encode_utf16().count() > 128_000 {
                return Err(Error("invalid_arguments"));
            }
            if revision != *if_match {
                return Ok(json!({"ok":false,"error":"revision_conflict","revision":revision}));
            }
            let revision = revision + 1;
            db.execute("INSERT OR REPLACE INTO memory VALUES(?,?,?)", rusqlite::params![project,revision,text])?;
            Ok(json!({"ok":true,"revision":revision}))
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stale_write_and_restart() {
        let path = super::super::fixture_path();
        let store = Store::new(&path);
        assert_eq!(
            store
                .memory(json!({"project":"A","action":"write","ifMatch":0,"text":"one"}))
                .unwrap()["revision"],
            1
        );
        assert_eq!(
            store
                .memory(json!({"project":"A","action":"write","ifMatch":0,"text":"stale"}))
                .unwrap()["error"],
            "revision_conflict"
        );
        let reopened = Store::new(&path);
        assert_eq!(
            reopened
                .memory(json!({"project":"A","action":"read"}))
                .unwrap()["text"],
            "one"
        );
        assert_eq!(
            reopened
                .memory(json!({"project":"A/B","action":"read"}))
                .unwrap()["revision"],
            0
        );
        std::fs::remove_file(path).unwrap();
    }
}
