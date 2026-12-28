//! Read-only local usage inputs for the worker model settings.
mod codex;
use super::quota_providers::model_plan;
use crate::application::router_quota::{backend_id, path};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    time::Duration,
};

pub(crate) type Tokens = [f64; 4];
pub(crate) struct Usage {
    pub model: String,
    pub tokens: Tokens,
    pub item: bool,
}

pub(crate) fn defaults(provider: &str) -> Value {
    match provider {
        "codex" => json!({"plus":1,"prolite":5,"pro":20}),
        "claude" => json!({"pro":1,"max":5,"ultra":10}),
        "glm" => json!({"lite":1,"pro":6,"max":14}),
        "minimax" => json!({"go":1,"explore":3,"build":7.5,"scale":11.5}),
        _ => json!({}),
    }
}

pub(crate) fn model_id(model: &str) -> Option<&str> {
    let (_, id) = model.split_once('/')?;
    match id.split('#').next()? {
        // OpenCode's worker alias has modelID main/gpt-6-luna.
        "gpt-6-luna-worker" => Some("gpt-6-luna"),
        id => Some(id),
    }
}

pub(crate) fn price(prices: &Value, model: &str) -> Option<Tokens> {
    let id = model_id(model)?;
    let vendor = match model_plan(model) {
        "codex" => "openai",
        "glm" => "zhipuai",
        "minimax" => "minimax",
        "claude" => "anthropic",
        _ => return None,
    };
    let key = format!("{vendor}/{id}");
    let cost = &prices["models"][&key]["models_dev"]["model"]["cost"];
    let input = cost["input"].as_f64()?;
    let output = cost["output"].as_f64()?;
    (input + output > 0.).then(|| {
        [
            input,
            output,
            cost["cache_read"].as_f64().unwrap_or(input),
            cost["cache_write"].as_f64().unwrap_or(input),
        ]
    })
}

pub(crate) fn load(path: &Path) -> Value {
    fs::read(path)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}
pub(crate) fn save(path: &Path, value: &Value) {
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("new");
    if let Ok(file) = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .create(true)
        .mode(0o600)
        .open(&tmp)
        && serde_json::to_writer(file, value).is_ok()
    {
        let _ = fs::rename(tmp, path);
    }
}
pub(crate) fn fresh(path: &Path, seconds: u64) -> bool {
    path.metadata()
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age.as_secs() < seconds)
}

pub(crate) async fn prices(root: &Path) -> Value {
    let file = root.join("worker-prices.json");
    let attempt = root.join("worker-prices.checked");
    if !fresh(&attempt, 86400) {
        save(&attempt, &json!(true));
        if let Ok(response) = reqwest::Client::new()
            .get("https://megamen32.github.io/models-supplement/supplement.json")
            .timeout(Duration::from_secs(15))
            .send()
            .await
            .and_then(|r| r.error_for_status())
            && let Ok(value) = response.json::<Value>().await
            && value["models"].as_object().is_some_and(|m| !m.is_empty())
        {
            save(&file, &value);
            return value;
        }
    }
    load(&file)
}

fn opencode(db: &Connection, start: i64) -> rusqlite::Result<Vec<Usage>> {
    let mut query=db.prepare("SELECT model, coalesce(title LIKE 'hand-out %',0),tokens_input,tokens_output+tokens_reasoning,tokens_cache_read,tokens_cache_write
        FROM session_v2 WHERE time_created>=?1 AND model IS NOT NULL
        UNION ALL
        SELECT coalesce(json_extract(m.data,'$.model'),s.model,'{}'),0,
        json_extract(m.data,'$.tokens.input'),coalesce(json_extract(m.data,'$.tokens.output'),0)+coalesce(json_extract(m.data,'$.tokens.reasoning'),0),
        json_extract(m.data,'$.tokens.cache.read'),json_extract(m.data,'$.tokens.cache.write')
        FROM session_message m JOIN session_v2 s ON s.id=m.session_id
        WHERE s.time_created<?1 AND m.time_created>=?1 AND m.type='assistant'")?;
    let rows = query.query_map([start * 1000], |r| {
        let raw: String = r.get(0)?;
        let model: Value = serde_json::from_str(&raw).unwrap_or_default();
        let model = format!(
            "{}/{}",
            model["providerID"].as_str().unwrap_or_default(),
            model["id"].as_str().unwrap_or_default()
        );
        Ok(Usage {
            model,
            item: r.get(1)?,
            tokens: std::array::from_fn(|i| r.get::<_, f64>(i + 2).unwrap_or_default()),
        })
    })?;
    rows.collect()
}

pub(crate) fn usage(root: &Path, provider: &str, resets: &[i64]) -> Vec<Usage> {
    let Some(first) = resets.iter().min() else {
        return vec![];
    };
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return vec![];
    };
    let Ok(db) = Connection::open_with_flags(
        home.join(".local/share/opencode/opencode.db"),
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    ) else {
        return vec![];
    };
    let mut all = opencode(&db, first - 604800).unwrap_or_default();
    all.retain(|r| model_plan(&r.model) == provider);
    if provider == "codex" {
        all.extend(codex::read(&home, root, resets));
    }
    all
}

pub(crate) fn router_plans() -> Option<BTreeMap<String, String>> {
    let db = Connection::open_with_flags(
        path("OMNIROUTE_HOME", ".omniroute", "storage.sqlite")?,
        OpenFlags::SQLITE_OPEN_READ_ONLY,
    )
    .ok()?;
    let mut stmt=db.prepare("SELECT id, coalesce(nullif(access_token,''),api_key,''),json_extract(provider_specific_data,'$.workspacePlanType') FROM provider_connections WHERE is_active=1 AND json_valid(provider_specific_data) AND json_extract(provider_specific_data,'$.workspacePlanType') IS NOT NULL").ok()?;
    let mut plans = BTreeMap::new();
    let mut rows = stmt.query([]).ok()?;
    while let Some(row) = rows.next().ok()? {
        let plan: String = row.get(2).ok()?;
        plans.insert(
            backend_id("omni", &row.get::<_, String>(0).ok()?),
            plan.clone(),
        );
        plans.insert(backend_id("key", &row.get::<_, String>(1).ok()?), plan);
    }
    Some(plans)
}

#[test]
fn only_new_messages_of_old_sessions_contribute() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(r#"CREATE TABLE session_v2(id,title,model,time_created,tokens_input,tokens_output,tokens_reasoning,tokens_cache_read,tokens_cache_write);
        CREATE TABLE session_message(session_id,type,data,time_created);
        INSERT INTO session_v2 VALUES(1,NULL,'{"providerID":"opencodex","id":"a"}',0,900,0,0,0,0);
        INSERT INTO session_message VALUES(1,'assistant','{"tokens":{"input":50}}',1),(1,'assistant','{"tokens":{"input":2}}',2000);"#).unwrap();
    let rows = opencode(&db, 1).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].tokens[0], 2.);
}

pub(crate) async fn extra_plan() -> Option<Value> {
    crate::application::plan_accounts::read("claude").await
}
