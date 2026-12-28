//! Offline OpenCode v2 delivery audit. No send or registry mutation path.
use crate::adapters::opencode::control::recovery_input;
use crate::application::launcher_registry::Registry;
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};

// Launcher DEFAULT_CONTINUATION (formerly TS unfinished-session-launcher.ts). A text match alone
// cannot distinguish two attempts at the same continuation.
const DEFAULT_TEXT: &str = "Продолжи незавершённую задачу с того места, где выполнение было прервано. Сначала проверь текущее состояние и не повторяй уже завершённые действия.";

fn decide(record: &Value, messages: &[Value]) -> &'static str {
    let (Some(sid), Some(key)) = (
        record["sessionId"].as_str(),
        record["dispatchInputId"].as_str(),
    ) else {
        return "unknown";
    };
    if record["deliveryPending"] == true
        && messages.iter().any(|m| {
            m["type"] == "synthetic"
                && m["sessionID"] == sid
                && m["id"] != record["recoveryInputId"]
                && m["metadata"]["agentHerderInputId"] == key
                && m["text"] == DEFAULT_TEXT
                && recovery_input(m, sid)
        })
    {
        "delivered"
    } else {
        // Neither absence nor a queued item proves native rejection.
        "unknown"
    }
}

pub fn execute(args: &[String]) -> Result<Value, String> {
    let [registry, database] = args else {
        return Err("herder reconcile-delivery REGISTRY_JSON OPENCODE_DB (dry run only)".into());
    };
    audit(registry, database).map_err(|e| e.to_string())
}

fn audit(path: &str, database: &str) -> Result<Value, Box<dyn std::error::Error>> {
    let file = Registry::import(serde_json::from_slice(&std::fs::read(path)?)?)?.into_file();
    let mut db = Connection::open_with_flags(database, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let tx = db.transaction()?;
    let mut query = tx.prepare(
        "SELECT id,session_id,type,data FROM session_message
        WHERE session_id=?1 AND type IN ('user','synthetic')",
    )?;
    let mut rows = Vec::new();
    for (index, record) in file["sessions"]
        .as_array()
        .ok_or("missing sessions")?
        .iter()
        .enumerate()
    {
        if !record["harness"].as_str().is_some_and(|id| crate::adapters::profiles::profile(id).delivery_audit) || record["deliveryPending"] != true {
            continue;
        }
        let sid = record["sessionId"].as_str().ok_or("missing session ID")?;
        let mut cursor = query.query([sid])?;
        let mut messages = Vec::new();
        while let Some(row) = cursor.next()? {
            let mut m: Value = serde_json::from_str(&row.get::<_, String>(3)?)?;
            let fields = m.as_object_mut().ok_or("invalid message")?;
            for (i, field) in ["id", "sessionID", "type"].into_iter().enumerate() {
                fields.insert(field.into(), Value::String(row.get(i)?));
            }
            messages.push(m);
        }
        let queued: i64 = tx.query_row(
            "SELECT count(*) FROM session_inbox WHERE session_id=?1",
            [sid],
            |r| r.get(0),
        )?;
        rows.push(
            json!({"registryIndex":index,"decision":decide(record,&messages),
            "priorInputFound":messages.iter().any(|m| m["id"] == record["recoveryInputId"]),
            "defaultTextMatches":messages.iter().filter(|m| m["text"] == DEFAULT_TEXT).count(),
            "inboxItems":queued}),
        );
    }
    let delivered = rows.iter().filter(|r| r["decision"] == "delivered").count();
    Ok(
        json!({"dryRun":true,"delivered":delivered,"safeToRetry":0,"unknown":rows.len()-delivered,"rows":rows}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::adapters::opencode::control::recovery_id;

    #[test]
    fn legacy_recovery_input_is_not_the_dispatch_receipt() {
        let record = json!({"sessionId":"s","recoveryInputId":"old","acceptedAt":"2026-12-01T10:00:00Z",
            "admissionPhase":"accepted_pending","deliveryPending":true});
        let old = json!({"sessionID":"s","id":"old","type":"user","text":DEFAULT_TEXT});
        for messages in [
            vec![],
            vec![old],
            vec![json!({"sessionID":"s","type":"synthetic","text":DEFAULT_TEXT})],
        ] {
            assert_eq!(decide(&record, &messages), "unknown");
        }
    }

    #[test]
    fn only_exact_materialized_continuation_is_a_receipt() {
        let key = "opencode-recovery:test";
        let record = json!({"sessionId":"s","recoveryInputId":"old","dispatchInputId":key,"deliveryPending":true});
        let message = json!({"sessionID":"s","id":recovery_id("s",key).unwrap(),"type":"synthetic",
            "text":DEFAULT_TEXT,"description":"Agent Herder completion","metadata":{"agentHerderInputId":key,
            "agentHerderSessionId":"s","agentHerderContinuation":"synthetic-queue-v1"}});
        assert_eq!(decide(&record, std::slice::from_ref(&message)), "delivered");
        for field in ["id", "type", "sessionID", "text", "metadata", "description"] {
            let mut wrong = message.clone();
            wrong[field] = json!("other");
            assert_eq!(decide(&record, &[wrong]), "unknown");
        }
        let mut stale = record.clone();
        stale["recoveryInputId"] = message["id"].clone();
        assert_eq!(decide(&stale, &[message]), "unknown");
    }
}
