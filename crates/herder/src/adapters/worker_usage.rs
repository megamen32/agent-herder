//! Read-only local usage inputs for the worker model settings.
pub(crate) mod codex;
pub mod jobs;
pub(crate) mod hand_out_rating;
mod routes;
use super::quota_providers::model_plan;
use crate::application::read_cache::{self, Memo, sqlite_files};
use crate::application::router_quota::{backend_id, path};
pub(crate) use routes::{Routes, catalog_provider, tier};
use rusqlite::{Connection, OpenFlags};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Duration, Instant},
};

/// Read the effort of a configured OpenCode model at the adapter boundary.
pub fn configured_effort(model: &str) -> Option<String> {
    Routes::read().effort(model)
}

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

#[test]
fn bare_models_follow_release_dates() {
    for family in ["opus", "sonnet", "haiku"] {
        let mut prices = json!({"models":{}});
        for (version, date) in [("9", "2025-01-01"), ("5-6", "2026-01-01")] {
            prices["models"][format!("anthropic/claude-{family}-{version}")] =
                json!({"models_dev":{"model":{"release_date":date,"cost":{"input":1,"output":2}}}});
        }
        let full = format!("claude-{family}-5-6");
        for model in [family, full.as_str()] {
            assert_eq!(model_id(&prices, model), Some(full.as_str()));
            assert_eq!(price(&prices, model), Some([1., 2., 1., 1.]));
        }
    }
}

pub(crate) fn model_id<'a>(prices: &'a Value, model: &'a str) -> Option<&'a str> {
    let id = model
        .split_once('/')
        .map_or(model, |(_, id)| id)
        .split('#')
        .next()?;
    if !matches!(id, "opus" | "sonnet" | "haiku") || model_plan(model) != "claude" {
        return Some(id);
    }
    let prefix = format!("anthropic/claude-{id}-");
    prices["models"]
        .as_object()?
        .iter()
        .filter(|(key, _)| key.starts_with(&prefix))
        .filter_map(|(key, entry)| {
            let date = entry["models_dev"]["model"]["release_date"].as_str()?;
            Some((date, key.strip_prefix("anthropic/")?))
        })
        .max()
        .map(|(_, name)| name)
}

/// The row of the model in the price file.
pub(crate) fn entry<'a>(prices: &'a Value, model: &str) -> Option<&'a Value> {
    let id = model_id(prices, model)?;
    let vendor = match model_plan(model) {
        "codex" => "openai",
        "glm" => "zhipuai",
        "minimax" => "minimax",
        "claude" => "anthropic",
        _ => return None,
    };
    prices["models"].get(format!("{vendor}/{id}"))
}

pub(crate) fn price(prices: &Value, model: &str) -> Option<Tokens> {
    let cost = &entry(prices, model)?["models_dev"]["model"]["cost"];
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

const PRICE_AGE: u64 = 86400;

pub(crate) async fn prices(root: &Path) -> Value {
    let file = root.join("worker-prices.json");
    let attempt = root.join("worker-prices.checked");
    if !fresh(&file, PRICE_AGE) && !fresh(&attempt, 60) {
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
    // OpenCode keeps the requested session model in session_v2, but records the
    // model that actually answered on each assistant message. Prefer the latter
    // whenever it exists: automatic model switching must never charge the
    // requested model. The aggregate session row remains the fallback for a
    // session with no assistant usage row (older/newly-created schema variants).
    let mut query=db.prepare("SELECT model, coalesce(title LIKE 'hand-out %',0),tokens_input,tokens_output+tokens_reasoning,tokens_cache_read,tokens_cache_write
        FROM session_v2 s
        WHERE s.time_created>=?1 AND s.model IS NOT NULL
          AND NOT EXISTS (SELECT 1 FROM session_message m WHERE m.session_id=s.id AND m.type='assistant')
        UNION ALL
        SELECT coalesce(json_extract(m.data,'$.model'),s.model,'{}'),coalesce(s.title LIKE 'hand-out %',0),
        json_extract(m.data,'$.tokens.input'),coalesce(json_extract(m.data,'$.tokens.output'),0)+coalesce(json_extract(m.data,'$.tokens.reasoning'),0),
        json_extract(m.data,'$.tokens.cache.read'),json_extract(m.data,'$.tokens.cache.write')
        FROM session_message m JOIN session_v2 s ON s.id=m.session_id
        WHERE m.time_created>=?1 AND m.type='assistant'").or_else(|_| db.prepare("SELECT coalesce(json_extract(m.data,'$.model'),'{}'),coalesce(s.title LIKE 'hand-out %',0),
        json_extract(m.data,'$.tokens.input'),coalesce(json_extract(m.data,'$.tokens.output'),0)+coalesce(json_extract(m.data,'$.tokens.reasoning'),0),
        json_extract(m.data,'$.tokens.cache.read'),json_extract(m.data,'$.tokens.cache.write')
        FROM session_message m JOIN session_v2 s ON s.id=m.session_id
        WHERE m.time_created>=?1 AND m.type='assistant'"))?;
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

#[derive(Clone, PartialEq)]
struct ConnectionPlan {
    provider: String,
    id: String,
    key_id: String,
    fallback: Option<String>,
}

fn connections_memo() -> &'static Memo<Vec<ConnectionPlan>> {
    static MEMO: OnceLock<Memo<Vec<ConnectionPlan>>> = OnceLock::new();
    MEMO.get_or_init(|| Memo::new("omniroute connections"))
}

fn connections() -> Option<Vec<ConnectionPlan>> {
    let file = path("OMNIROUTE_HOME", ".omniroute", "storage.sqlite")?;
    connections_memo()
        .get(
            "connections",
            &sqlite_files(&file),
            read_cache::settings_period("omnirouteStore", "reconcileSeconds", 1800, 60, 86400),
            Instant::now(),
            || {
                let db = Connection::open_with_flags(&file, OpenFlags::SQLITE_OPEN_READ_ONLY)
                    .map_err(|_| ())?;
                let mut stmt=db.prepare("SELECT provider,id,coalesce(nullif(access_token,''),api_key,''),
                    CASE WHEN json_valid(provider_specific_data) THEN json_extract(provider_specific_data,'$.workspacePlanType') END
                    FROM provider_connections WHERE is_active=1 AND provider IN ('codex','glm','minimax','claude') LIMIT 64").map_err(|_| ())?;
                stmt.query_map([], |r| {
                    Ok(ConnectionPlan {
                        provider: r.get(0)?,
                        id: r.get(1)?,
                        key_id: backend_id("key", &r.get::<_, String>(2)?),
                        fallback: r.get(3)?,
                    })
                })
                .map_err(|_| ())?
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| ())
            },
        )
        .ok()
}

fn router_client() -> Option<(reqwest::Client, u16, String)> {
    let file = path("OMNIROUTE_HOME", ".omniroute", ".env")?;
    let (port, key) = super::omniroute_credits::settings(
        &super::opencodex_live_quota::read_small(&file, 256 * 1024)?,
    )?;
    let client = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(3))
        .build()
        .ok()?;
    Some((client, port, key))
}

pub(crate) async fn router_plans() -> BTreeMap<String, String> {
    let mut plans = BTreeMap::new();
    let mut requests = tokio::task::JoinSet::new();
    let client = router_client();
    for row in connections().unwrap_or_default() {
        let omni = backend_id("omni", &row.id);
        if let Some(plan) = row.fallback.as_deref().and_then(|n| tier(&row.provider, n)) {
            plans.insert(omni.clone(), plan.clone());
            plans.insert(row.key_id.clone(), plan);
        }
        let Some((client, port, key)) = client.clone() else {
            continue;
        };
        requests.spawn(async move {
            let mut url =
                reqwest::Url::parse(&format!("http://127.0.0.1:{port}/api/usage/")).ok()?;
            url.path_segments_mut().ok()?.push(&row.id);
            let response = client
                .get(url)
                .bearer_auth(key)
                .send()
                .await
                .ok()?
                .error_for_status()
                .ok()?;
            let data = super::opencodex_live_quota::response_json(response)
                .await
                .ok()?;
            let name = tier(&row.provider, data["plan"].as_str()?)?;
            Some((omni, row.key_id, name))
        });
    }
    while let Some(result) = requests.join_next().await {
        if let Ok(Some((omni, key, name))) = result {
            plans.insert(omni, name.clone());
            plans.insert(key, name);
        }
    }
    plans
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

#[test]
fn switched_session_usage_is_charged_to_the_recorded_assistant_model() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        r#"CREATE TABLE session_v2(
            id,title,model,time_created,tokens_input,tokens_output,tokens_reasoning,
            tokens_cache_read,tokens_cache_write
        );
        CREATE TABLE session_message(session_id,type,data,time_created);
        INSERT INTO session_v2 VALUES(
            1,'hand-out item','{"providerID":"deepseek","id":"v4.1-flash-free"}',
            1000,99,99,0,0,0
        );
        INSERT INTO session_message VALUES
            (1,'model-switched','{"type":"model-switched","previous":{"providerID":"deepseek","id":"v4.1-flash-free"},"model":{"providerID":"zai-coding-plan","id":"glm-5.3-flash"}}',1500),
            (1,'assistant','{"model":{"providerID":"zai-coding-plan","id":"glm-5.3-flash"},"tokens":{"input":5,"output":7}}',2000);"#,
    )
    .unwrap();

    let rows = opencode(&db, 1).unwrap();

    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].model, "zai-coding-plan/glm-5.3-flash");
    assert_eq!(rows[0].tokens, [5., 7., 0., 0.]);
    assert!(rows[0].item);
}

#[test]
fn message_usage_with_metadata_only_sessions() {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(r#"CREATE TABLE session_v2(id,title,time_created);
        CREATE TABLE session_message(session_id,type,data,time_created);
        INSERT INTO session_v2 VALUES(1,'hand-out item',1000);
        INSERT INTO session_message VALUES(1,'assistant','{"model":{"providerID":"fixture","id":"a"},"tokens":{"input":5}}',2000);"#).unwrap();
    let rows = opencode(&db, 1).unwrap();
    assert_eq!(rows[0].model, "fixture/a");
    assert!(rows[0].item);
    assert_eq!(rows[0].tokens[0], 5.);
}
