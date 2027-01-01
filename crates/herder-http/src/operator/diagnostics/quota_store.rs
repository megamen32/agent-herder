use super::configured_path;
use herder::application::read_cache::{self, Memo, sqlite_files};
use herder::application::scoped_stop::migration_quarantine::digest;
use rusqlite::{
    Connection, OpenFlags, functions::FunctionFlags, params_from_iter, types::ValueRef,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::Read,
    path::{Path, PathBuf},
    sync::OnceLock,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

#[derive(Default, Deserialize)]
pub(super) struct Filter {
    days: Option<f64>,
    limit: Option<i64>,
    model: Option<String>,
    key: Option<String>,
}
impl Filter {
    fn limit(&self, default: i64) -> usize {
        self.limit.filter(|v| *v > 0).unwrap_or(default).min(2000) as usize
    }
}
fn alias(key: &str) -> String {
    format!("key-{}", &digest(key.as_bytes())[..20])
}
type Result<T> = std::result::Result<T, &'static str>;
pub(super) fn read(home: &Path, view: &str, f: &Filter) -> Result<Value> {
    match view {
        "summary" | "keys" | "rows" => sql(
            &configured_path(home, "QUOTA_LENS_DB", ".omniroute/storage.sqlite"),
            view,
            f,
        )
        .map_err(|_| "database_unavailable"),
        "fastagent" => sessions(&configured_path(
            home,
            "QUOTA_LENS_FAST_AGENT_HOME",
            ".fast-agent/sessions",
        )),
        _ => Err("unknown_view"),
    }
}
fn sql_memo() -> &'static Memo<Value> {
    static MEMO: OnceLock<Memo<Value>> = OnceLock::new();
    MEMO.get_or_init(|| Memo::bounded("omniroute quota lens", 32usize.try_into().unwrap()))
}

fn query_key(path: &Path, view: &str, f: &Filter, wall_period: u64) -> String {
    let days = f.days.filter(|d| *d > 0. && *d <= 90.).unwrap_or(7.);
    let rows = (view == "rows").then(|| {
        (
            f.limit(400),
            f.model.as_deref().filter(|s| !s.is_empty()),
            f.key.as_deref().filter(|s| !s.is_empty()),
        )
    });
    // SQL uses a moving window even if SQLite doesn't receive a write.
    json!([
        path.as_os_str().as_encoded_bytes(),
        view,
        days,
        rows,
        wall_period
    ])
    .to_string()
}

fn sql(path: &Path, view: &str, f: &Filter) -> std::result::Result<Value, ()> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let period = read_cache::settings_period("omnirouteStore", "reconcileSeconds", 1800, 60, 86400);
    let key = query_key(path, view, f, seconds / period.as_secs());
    let files = sqlite_files(path);
    let path: PathBuf = path.to_owned();
    sql_memo()
        .get(&key, &files, period, Instant::now(), || {
            sql_uncached(&path, view, f).map_err(|_| ())
        })
        .map_err(|_| ())
}

fn sql_uncached(path: &Path, view: &str, f: &Filter) -> rusqlite::Result<Value> {
    let db = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    db.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")?;
    db.create_scalar_function("key_alias", 1, FunctionFlags::SQLITE_DETERMINISTIC, |ctx| {
        Ok(ctx.get::<Option<String>>(0)?.map(|s| alias(&s)))
    })?;
    let days = f.days.filter(|d| *d > 0. && *d <= 90.).unwrap_or(7.);
    let mut args = vec![format!("-{days} days")];
    let mut query = String::from(match view {
        "summary" => {
            "SELECT model, provider, count(*) calls, sum(tokens_in+tokens_out) tokens, count(DISTINCT api_key_name) keys,max(timestamp) last_call,sum(status>=400) errors FROM call_logs WHERE timestamp>=datetime('now',?) AND model NOT IN ('','connection-test','model-sync') GROUP BY model,provider ORDER BY tokens DESC LIMIT 200"
        }
        "keys" => {
            "SELECT coalesce(key_alias(api_key_name),'(internal)') key,count(*) calls,sum(tokens_in+tokens_out) tokens,max(timestamp) last_call FROM call_logs WHERE timestamp>=datetime('now',?) AND model NOT IN ('','connection-test','model-sync') GROUP BY api_key_name ORDER BY tokens DESC LIMIT 50"
        }
        _ => {
            "SELECT timestamp,provider,model,key_alias(api_key_name) api_key_name,status,tokens_in+tokens_out tokens,request_type, path FROM call_logs WHERE timestamp>=datetime('now',?)"
        }
    });
    if view == "rows" {
        if let Some(m) = f.model.as_ref().filter(|s| !s.is_empty()) {
            query.push_str(" AND model=?");
            args.push(m.clone());
        }
        if let Some(k) = f.key.as_ref().filter(|s| !s.is_empty()) {
            query.push_str(" AND coalesce(key_alias(api_key_name),'(internal)')=?");
            args.push(k.clone());
        }
        query.push_str(" ORDER BY timestamp DESC LIMIT ?");
        args.push(f.limit(400).to_string());
    }
    let mut stmt = db.prepare(&query)?;
    let names: Vec<String> = stmt.column_names().into_iter().map(str::to_owned).collect();
    let mut cursor = stmt.query(params_from_iter(args))?;
    let mut result = Vec::new();
    while let Some(row) = cursor.next()? {
        let mut item = json!({});
        for (i, name) in names.iter().enumerate() {
            item[name] = match row.get_ref(i)? {
                ValueRef::Integer(v) => json!(v),
                ValueRef::Real(v) => json!(v),
                ValueRef::Text(bytes) => {
                    let s = std::str::from_utf8(bytes).unwrap_or("");
                    match name.as_str() {
                        "path" => json!(match s.split(['?', '#']).next().unwrap_or("") {
                            p @ ("/v1/chat/completions"
                            | "/v1/messages"
                            | "/v1/responses"
                            | "/v1/embeddings"
                            | "/chat/completions"
                            | "/responses"
                            | "/v1/models") => p,
                            _ => "(other)",
                        }),
                        "timestamp" | "last_call" => date(s),
                        "model" | "provider" | "request_type" => label(s),
                        "key" | "api_key_name" => json!(s),
                        _ => Value::Null,
                    }
                }
                _ => Value::Null,
            };
        }
        result.push(item);
    }
    Ok(json!(result))
}
fn label(s: &str) -> Value {
    if !s.is_empty()
        && s.len() <= 160
        && s.bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/.:_-".contains(&c))
        && !["sk-", "ghp_", "eyJ", "Bearer"]
            .iter()
            .any(|prefix| s.contains(prefix))
    {
        json!(s)
    } else {
        json!("(other)")
    }
}
fn date(s: &str) -> Value {
    if !s.is_empty()
        && s.len() <= 36
        && s.bytes()
            .all(|c| c.is_ascii_digit() || b" -+:TZ.".contains(&c))
    {
        json!(s)
    } else {
        Value::Null
    }
}
fn json_file(path: &Path) -> Option<Value> {
    let meta = fs::symlink_metadata(path).ok()?;
    if !meta.is_file() || meta.len() > 16 * 1024 * 1024 {
        return None;
    }
    let mut bytes = Vec::new();
    File::open(path)
        .ok()?
        .take(16 * 1024 * 1024 + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}
fn sessions(path: &Path) -> Result<Value> {
    let entries = fs::read_dir(path).map_err(|_| "sessions_unavailable")?;
    let mut out = Vec::new();
    for entry in entries
        .flatten()
        .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
        .take(60)
    {
        let dir = entry.path();
        let Some(v) = json_file(&dir.join("session.json")) else {
            continue;
        };
        let agent = v
            .pointer("/continuation/active_agent")
            .and_then(Value::as_str)
            .unwrap_or("dev");
        if agent.len() > 128
            || !agent
                .bytes()
                .all(|c| c.is_ascii_alphanumeric() || b"_-.".contains(&c))
        {
            continue;
        }
        let history = dir.join(format!("history_{agent}.json"));
        let messages = if history.exists() {
            let Some(raw) = json_file(&history) else {
                continue;
            };
            let rows = raw.get("messages").unwrap_or(&raw);
            rows.as_array()
                .map(Vec::len)
                .or_else(|| rows.as_object().map(|m| m.len()))
                .unwrap_or(0)
        } else {
            0
        };
        let name = entry.file_name();
        let id = v["session_id"]
            .as_str()
            .unwrap_or(name.to_str().unwrap_or(""));
        out.push(json!({"id":format!("session-{}",&digest(id.as_bytes())[..20]),"created":date(v["created_at"].as_str().unwrap_or("")),"last_activity":date(v["last_activity"].as_str().unwrap_or("")),"first_user":"","messages":messages}));
    }
    Ok(json!(out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quota_lens_keys_track_actual_filters_and_clock_window() {
        let path = Path::new("store.sqlite");
        let a = Filter {
            model: Some("m:".into()),
            ..Filter::default()
        };
        let b = Filter {
            model: Some("m".into()),
            key: Some(":".into()),
            ..Filter::default()
        };
        assert_ne!(
            query_key(path, "rows", &a, 59),
            query_key(path, "rows", &b, 59)
        );
        assert_eq!(
            query_key(path, "summary", &a, 59),
            query_key(path, "summary", &b, 59)
        );
        assert_ne!(
            query_key(path, "summary", &a, 0),
            query_key(path, "summary", &a, 1)
        );
        let limited = Filter {
            limit: Some(3000),
            ..Filter::default()
        };
        let cap = Filter {
            limit: Some(2000),
            ..Filter::default()
        };
        assert_eq!(
            query_key(path, "rows", &limited, 60),
            query_key(path, "rows", &cap, 60)
        );
    }
}
