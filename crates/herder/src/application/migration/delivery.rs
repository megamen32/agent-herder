//! Offline transition between a stopped TS writer's state copy and a staged Rust owner.
use herder::application::{
    human_request::{Question, Scope, Store},
    scoped_stop::ScopedAuthority,
};
use herder::domain::address::{InstanceRef, NodeRef};
use herder::store::{Writer, intents::SettingAdmission};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::Path};
type Result<T> = std::result::Result<T, &'static str>;
const INBOX: &str = "deferred-messages.json";
const RECEIPTS: &str = "codex-delivery-receipts.json";
const AUTOPILOT_RECEIPTS: &str = "autopilot-live/receipts.json";
const HUMAN_REQUESTS: &str = "legacy-human-requests.json";
fn field<'a>(row: &'a Value, name: &str) -> Result<&'a str> {
    row[name]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or("invalid_field")
}
fn read(path: &Path, default: Value) -> Result<Value> {
    match fs::read(path) {
        Ok(v) => serde_json::from_slice(&v).map_err(|_| "invalid_json"),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(default),
        Err(_) => Err("read_failed"),
    }
}
fn publish(path: &Path, v: &Value) -> Result<()> {
    let tmp = path.with_extension(format!("{}.tmp", std::process::id()));
    let mut f = fs::OpenOptions::new()
        .mode(0o600)
        .create_new(true)
        .write(true)
        .open(&tmp)
        .map_err(|_| "stage_failed")?;
    serde_json::to_writer(&mut f, v).map_err(|_| "write_failed")?;
    f.flush()
        .and_then(|_| f.sync_all())
        .and_then(|_| fs::rename(tmp, path))
        .map_err(|_| "publish_failed")
}
fn put(w: &mut Writer, scope: &str, key: &str, v: &Value) -> Result<()> {
    match w
        .put_setting_once(scope, key, &v.to_string(), "migration")
        .map_err(|_| "store_failed")?
    {
        SettingAdmission::Conflict => Err("conflict"),
        _ => Ok(()),
    }
}
fn skip(count: &mut usize, source: &str, index: usize, reason: &str) {
    *count += 1;
    eprintln!("{}", json!({"source":source,"record":index,"skip":reason}));
}
fn source(path: &Path, name: &str, default: Value, skipped: &mut usize) -> Value {
    read(&path.join(name), default.clone()).unwrap_or_else(|reason| {
        skip(skipped, name, 0, reason);
        default
    })
}

fn binding(
    db: &Connection,
    instance: &InstanceRef,
    principal: &str,
    generation: &str,
    native: &str,
) -> Result<(String, String)> {
    db.query_row(
        "SELECT b.session_ref,s.scope_generation FROM session_bindings b JOIN lineage l USING(session_ref)
         JOIN humanstop_sessions s USING(session_ref)
         WHERE b.node_ref=?1 AND b.instance_id=?2 AND b.native_session_id=?3
           AND l.creator_ref=?4 AND s.authority_generation=?5",
        params![
            instance.node.0,
            instance.instance_id,
            native,
            principal,
            generation
        ],
        |r| Ok((r.get(0)?, r.get(1)?)),
    )
    .map_err(|_| "missing_binding")
}

pub fn transfer(copy: &Path, profile: &Path, reverse: bool) -> Result<Value> {
    let p = read(profile, Value::Null)?;
    let owner = &p["owner"];
    let kind = field(owner, "kind")?;
    let principal = field(owner, "principal")?;
    let dbpath = Path::new(field(&p, "database")?);
    let generation = field(&p, "generation")?;
    let instance = InstanceRef {
        node: NodeRef(field(owner, "node")?.into()),
        instance_id: field(owner, "instance")?.into(),
    };
    ScopedAuthority::new(dbpath.into(), field(&p, "gate")?.into(), generation.into())
        .map_err(|_| "invalid_authority")?
        .migration_decision(&instance, None, None)
        .map_err(|_| "authority_unavailable")?;
    let mut writer = Writer::open_file(dbpath).map_err(|_| "store_unavailable")?;
    let db = Connection::open_with_flags(dbpath, OpenFlags::SQLITE_OPEN_READ_ONLY)
        .map_err(|_| "store_unavailable")?;
    let scope = format!(
        "migration:delivery:{}",
        super::digest(
            json!([generation, principal, instance, kind])
                .to_string()
                .as_bytes()
        )
    );
    let inbox_path = copy.join(INBOX);
    let (mut pending, mut receipts, mut skipped, mut settled) = (0, 0, 0, 0);
    let (mut human_requests, mut autopilot_receipts) = (0, 0);
    let empty_inbox = json!({"version":1,"messages":[]});
    let mut inbox = if reverse {
        read(&inbox_path, empty_inbox.clone())?
    } else {
        source(copy, INBOX, empty_inbox.clone(), &mut skipped)
    };
    if inbox["version"] != 1 || !inbox["messages"].is_array() {
        if reverse {
            return Err("invalid_inbox");
        }
        skip(&mut skipped, INBOX, 0, "invalid_inbox");
        inbox = empty_inbox;
    }
    let messages = inbox["messages"].as_array_mut().unwrap();
    if !reverse {
        let legacy = source(
            copy,
            HUMAN_REQUESTS,
            json!({"version":1,"requests":[]}),
            &mut skipped,
        );
        if let Some(rows) = legacy["requests"]
            .as_array()
            .filter(|_| legacy["version"] == 1)
        {
            let store = Store::open(&dbpath.with_extension("human-requests.sqlite"))?;
            for (index, row) in rows.iter().enumerate() {
                let result = (|| {
                    match field(row, "status")? {
                        "pending" => (),
                        "resuming" | "resumed" | "resume_failed" | "cancelled" => return Ok(false),
                        _ => return Err("invalid_status"),
                    }
                    let id = field(row, "requestId")?;
                    let target = &row["target"];
                    if field(target, "harness")? != kind {
                        return Err("other_harness");
                    }
                    if field(row, "continuation")? != "resume" {
                        return Err("invalid_continuation");
                    }
                    let native = field(target, "sessionId")?;
                    let question = Question {
                        kind: serde_json::from_value(row["kind"].clone())
                            .map_err(|_| "invalid_kind")?,
                        // The TS registry retains metadata, while Notice owns the question text.
                        question: String::new(),
                        incident_ref: None,
                    };
                    let (session_ref, scope_generation) =
                        binding(&db, &instance, principal, generation, native)?;
                    store.import_pending(
                        &Scope {
                            principal: principal.into(),
                            generation: scope_generation,
                            instance: instance.instance_id.clone(),
                            session_ref,
                            native_session_id: native.into(),
                        },
                        id,
                        &question,
                    )?;
                    Ok(true)
                })();
                match result {
                    Ok(true) => human_requests += 1,
                    Ok(false) => (),
                    Err(reason) => skip(&mut skipped, HUMAN_REQUESTS, index, reason),
                }
            }
        } else {
            skip(&mut skipped, HUMAN_REQUESTS, 0, "invalid_registry");
        }
        let legacy_receipts = source(copy, AUTOPILOT_RECEIPTS, json!({}), &mut skipped);
        if let Some(map) = legacy_receipts.as_object() {
            for (index, (key, row)) in map.iter().enumerate() {
                let result = if !key.is_empty()
                    && matches!(
                        row["kind"].as_str(),
                        Some("continue" | "done" | "human" | "choice")
                    ) {
                    // Stop-hook decisions are separate from native Codex input admissions.
                    put(
                        &mut writer,
                        &scope,
                        &format!("autopilot-receipt:{}", super::digest(key.as_bytes())),
                        &json!({"key":key,"row":row}),
                    )
                } else {
                    Err("invalid_receipt")
                };
                match result {
                    Ok(()) => autopilot_receipts += 1,
                    Err(reason) => skip(&mut skipped, AUTOPILOT_RECEIPTS, index, reason),
                }
            }
        } else {
            skip(&mut skipped, AUTOPILOT_RECEIPTS, 0, "invalid_map");
        }
        for (index, row) in messages.iter().enumerate() {
            let result = (|| {
                let id = field(row, "id")?;
                let native = field(row, "sessionId")?;
                let turn = row.get("activeTurn");
                if field(turn.unwrap_or(row), "harness")? != kind {
                    return Err("other_harness");
                }
                if turn.is_some() {
                    let t = turn.unwrap();
                    field(t, "inputId")?;
                    field(t, "identity")?;
                    field(t, "state")?;
                }
                row["message"].as_str().ok_or("missing_message")?;
                let (reference, _) = binding(&db, &instance, principal, generation, native)?;
                put(
                    &mut writer,
                    &scope,
                    &format!("input:{}", super::digest(id.as_bytes())),
                    &json!({"session_ref":reference,"row":row}),
                )
            })();
            match result {
                Ok(()) => pending += 1,
                Err(e) => skip(&mut skipped, INBOX, index, e),
            }
        }
        let directory = copy.join(format!("{RECEIPTS}.buckets"));
        let mut paths = vec![copy.join(RECEIPTS)];
        if directory.is_dir() {
            for entry in fs::read_dir(directory).map_err(|_| "bucket_directory_unavailable")? {
                let path = entry.map_err(|_| "bucket_unavailable")?.path();
                if path.extension().is_some_and(|e| e == "json") {
                    paths.push(path);
                }
            }
        }
        for path in paths {
            let value = match read(&path, json!({})) {
                Ok(v) => v,
                Err(e) => {
                    skip(&mut skipped, RECEIPTS, 0, e);
                    continue;
                }
            };
            let Some(map) = value.as_object() else {
                skip(&mut skipped, RECEIPTS, 0, "invalid_map");
                continue;
            };
            for (index, (key, row)) in map.iter().enumerate() {
                if key.len() != 64
                    || !key
                        .bytes()
                        .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c))
                    || !row["result"]["ok"].is_boolean()
                    || !row["at"].is_number()
                {
                    skip(&mut skipped, RECEIPTS, index, "invalid_receipt");
                    continue;
                }
                match put(&mut writer, &scope, &format!("receipt:{key}"), row) {
                    Ok(()) => receipts += 1,
                    Err(e) => skip(&mut skipped, RECEIPTS, index, e),
                }
            }
        }
    } else {
        for (_, raw) in writer
            .list_settings(&scope, "input:")
            .map_err(|_| "input_read_failed")?
        {
            let record: Value = serde_json::from_str(&raw).map_err(|_| "invalid_stored_input")?;
            let row = &record["row"];
            let id = field(row, "id")?;
            let native = field(row, "sessionId")?;
            let key = row
                .pointer("/activeTurn/inputId")
                .and_then(Value::as_str)
                .unwrap_or(id);
            let plan = herder::domain::adapter::DispatchPlan {
                target: herder::domain::address::SessionAddress {
                    instance: instance.clone(),
                    native_session_id: native.into(),
                },
                mode: if row.get("activeTurn").is_some() {
                    herder::domain::adapter::SendMode::Current
                } else {
                    herder::domain::adapter::SendMode::Queue
                },
                expected_turn: row
                    .pointer("/activeTurn/identity")
                    .and_then(Value::as_str)
                    .map(String::from),
            };
            let payload = herder::application::reconcile::dispatch_payload_binding(
                &plan,
                row["message"].as_str().unwrap_or(""),
            );
            let delivered:bool=db.query_row("SELECT EXISTS(SELECT 1 FROM intents WHERE principal=?1 AND target=?2 AND request_key=?3 AND payload_hash=?4 AND state IN ('confirmed','admitted') AND json_extract(native_receipt,'$.native_id') IS NOT NULL)",params![principal,field(&record,"session_ref")?,key,payload],|r|r.get(0)).map_err(|_|"journal_read_failed")?;
            let pos = messages.iter().position(|r| r["id"] == id);
            if pos.is_some_and(|idx| messages[idx] != *row) {
                skip(&mut skipped, INBOX, pending, "concurrent_change");
                continue;
            }
            let mut restored = row.clone();
            if delivered {
                settled += 1;
                if restored.get("activeTurn").is_some() {
                    restored["activeTurn"]["state"] = json!("offered");
                } else {
                    if let Some(idx) = pos {
                        messages.remove(idx);
                    }
                    continue;
                }
            }
            if let Some(idx) = pos {
                messages[idx] = restored
            } else {
                messages.push(restored)
            }
            pending += 1;
        }
        let directory = copy.join(format!("{RECEIPTS}.buckets"));
        fs::create_dir_all(&directory).map_err(|_| "bucket_create_failed")?;
        let mut buckets = std::collections::BTreeMap::new();
        for (key, raw) in writer
            .list_settings(&scope, "receipt:")
            .map_err(|_| "receipt_read_failed")?
        {
            let key = &key["receipt:".len()..];
            let row: Value = serde_json::from_str(&raw).map_err(|_| "invalid_stored_receipt")?;
            buckets
                .entry(key[..2].to_owned())
                .or_insert_with(Vec::new)
                .push((key.to_owned(), row));
        }
        for (prefix, rows) in buckets {
            let path = directory.join(format!("{prefix}.json"));
            let mut value = read(&path, json!({}))?;
            let map = value.as_object_mut().ok_or("invalid_bucket")?;
            for (key, row) in rows {
                if map.get(&key).is_some_and(|old| old != &row) {
                    skip(&mut skipped, RECEIPTS, receipts, "concurrent_change");
                    continue;
                }
                map.insert(key, row);
                receipts += 1;
            }
            publish(&path, &value)?;
        }
        publish(&inbox_path, &inbox)?;
    }
    Ok(
        json!({"inputs":pending,"receipts":receipts,"settled":settled,"skipped":skipped,
        "human_requests":human_requests,"autopilot_receipts":autopilot_receipts}),
    )
}
