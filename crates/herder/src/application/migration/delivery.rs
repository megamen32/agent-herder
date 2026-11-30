//! Offline transition between a stopped TS writer's state copy and a staged Rust owner.
use herder::application::scoped_stop::ScopedAuthority;
use herder::domain::address::{InstanceRef, NodeRef};
use herder::store::{Writer, intents::SettingAdmission};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};
use std::{fs, io::Write, os::unix::fs::OpenOptionsExt, path::Path};
type Result<T> = std::result::Result<T, &'static str>;
const INBOX: &str = "deferred-messages.json";
const RECEIPTS: &str = "codex-delivery-receipts.json";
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
    let mut inbox = read(&inbox_path, json!({"version":1,"messages":[]}))?;
    if inbox["version"] != 1 {
        return Err("unsupported_inbox");
    }
    let messages = inbox["messages"].as_array_mut().ok_or("invalid_inbox")?;
    let (mut pending, mut receipts, mut skipped, mut settled) = (0, 0, 0, 0);
    if !reverse {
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
                let reference:String=db.query_row("SELECT b.session_ref FROM session_bindings b JOIN lineage l USING(session_ref) JOIN humanstop_sessions s USING(session_ref) WHERE b.node_ref=?1 AND b.instance_id=?2 AND b.native_session_id=?3 AND l.creator_ref=?4 AND s.authority_generation=?5",params![instance.node.0,instance.instance_id,native,principal,generation],|r|r.get(0)).map_err(|_|"missing_binding")?;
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
                    || !row["result"].is_object()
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
    Ok(json!({"inputs":pending,"receipts":receipts,"settled":settled,"skipped":skipped}))
}
