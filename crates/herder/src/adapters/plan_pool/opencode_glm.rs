//! GLM credentials OpenCode already holds, including inactive credentials.
//! Their active flag is irrelevant to quota; never write to the login store.
use crate::application::plan_credentials::{Entry, MAX_ACCOUNTS};
use crate::application::router_quota::{backend_id, path};
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(super) const CHINA_QUOTA: &str = "https://open.bigmodel.cn/api/monitor/usage/quota/limit";

/// Canonicalize duplicates by token. The international provider comes first when
/// both OpenCode provider IDs store the same key.
fn entries(rows: Vec<(String, String)>) -> (Vec<Entry>, BTreeSet<String>) {
    let mut keys = BTreeMap::new();
    for (provider, raw) in rows {
        let Some(token) = serde_json::from_str::<Value>(&raw).ok()
            .and_then(|row| row["key"].as_str().map(str::trim).filter(|key| !key.is_empty()).map(str::to_owned))
        else { continue };
        keys.entry(token).and_modify(|china| *china &= provider == "zhipuai-coding-plan")
            .or_insert(provider == "zhipuai-coding-plan");
    }
    let mut regional = BTreeSet::new();
    let entries = keys.into_iter().map(|(token, china)| {
        let id = backend_id("key", &token);
        if china { regional.insert(id.clone()); }
        Entry { id, token: Some(token), account: None }
    }).collect();
    (entries, regional)
}

fn load(db: &Connection) -> rusqlite::Result<Vec<(String, String)>> {
    let mut query = db.prepare(
        "SELECT integration_id,value FROM credential
         WHERE integration_id IN ('zai-coding-plan','zhipuai-coding-plan')
         ORDER BY integration_id, time_created LIMIT ?1",
    )?;
    let rows = query.query_map([MAX_ACCOUNTS as i64], |row| Ok((row.get(0)?, row.get(1)?)))?;
    rows.collect()
}

pub(super) async fn read() -> (Vec<Entry>, BTreeSet<String>) {
    tokio::task::spawn_blocking(|| {
        let file = path("OPENCODE_DATA_DIR", ".local/share/opencode", "opencode.db")?;
        let db = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY).ok()?;
        db.busy_timeout(std::time::Duration::from_millis(150)).ok()?;
        Some(entries(load(&db).ok()?))
    }).await.ok().flatten().unwrap_or_default()
}

#[test]
fn the_same_key_is_read_once_and_only_regional_keys_use_the_regional_endpoint() {
    let rows = [
        ("zhipuai-coding-plan", r#"{"key":"both"}"#),
        ("zhipuai-coding-plan", r#"{"key":"cn"}"#),
        ("zai-coding-plan", r#"{"key":" both "}"#),
        ("zai-coding-plan", r#"{"key":"global"}"#),
        ("zai-coding-plan", "{}"),
    ].map(|(provider, raw)| (provider.to_owned(), raw.to_owned()));
    let (keys, regional) = entries(rows.to_vec());
    assert_eq!(keys.len(), 3);
    assert_eq!(regional, BTreeSet::from([backend_id("key", "cn")]));
}
