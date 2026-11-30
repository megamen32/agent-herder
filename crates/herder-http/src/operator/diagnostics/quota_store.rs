use super::configured_path;
use herder::application::scoped_stop::migration_quarantine::digest;
use rusqlite::{
    Connection, OpenFlags, functions::FunctionFlags, params_from_iter, types::ValueRef,
};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::{Read, Seek, SeekFrom},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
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
        "timeline" | "forecast" => {
            let rows = timeline(
                &configured_path(
                    home,
                    "QUOTA_LENS_HISTORY",
                    ".local/share/quota-lens/history.jsonl",
                ),
                if view == "forecast" {
                    500
                } else {
                    f.limit(288)
                },
            )?;
            Ok(if view == "forecast" {
                forecast(&rows)
            } else {
                json!(rows)
            })
        }
        _ => Err("unknown_view"),
    }
}
fn sql(path: &Path, view: &str, f: &Filter) -> rusqlite::Result<Value> {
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
fn timeline(path: &Path, limit: usize) -> Result<Vec<Value>> {
    let mut file = File::open(path).map_err(|_| "history_unavailable")?;
    let len = file.metadata().map_err(|_| "history_unavailable")?.len();
    let start = len.saturating_sub(16 * 1024 * 1024);
    file.seek(SeekFrom::Start(start))
        .map_err(|_| "history_unavailable")?;
    let mut bytes = Vec::new();
    file.take(len - start)
        .read_to_end(&mut bytes)
        .map_err(|_| "history_unavailable")?;
    let mut lines = bytes.split(|b| *b == b'\n');
    if start > 0 {
        lines.next();
    }
    let mut rows = Vec::new();
    for line in lines.rev().filter(|l| !l.is_empty()).take(limit) {
        let Ok(v) = serde_json::from_slice::<Value>(line) else {
            continue;
        };
        let Some(mut ts) = v["ts"].as_f64().filter(|n| *n > 0.) else {
            continue;
        };
        if ts > 1e12 {
            ts = (ts / 1000.).floor();
        }
        let q = &v["quota"];
        let mut quota = json!({});
        for (key, alt) in [
            ("primary", "primary_used"),
            ("secondary", "secondary_used"),
            ("reset_s", "primary_reset_s"),
        ] {
            if let Some(n) = q[key].as_f64().or_else(|| q[alt].as_f64()) {
                quota[key] = json!(n);
            }
        }
        if let Some(b) = q["limit_reached"].as_bool() {
            quota["limit_reached"] = json!(b);
        }
        let deltas:Vec<_>=v["deltas"].as_array().into_iter().flatten().take(10).map(|d|{
            let key=d["key"].as_str().unwrap_or("(internal)");
            json!({"key":if key=="(internal)"{key.to_owned()}else{alias(key)},"model":label(d["model"].as_str().unwrap_or("")),"calls":d["calls"].as_u64(),"tokens":d["tokens"].as_u64()})
        }).collect();
        rows.push(json!({"ts":ts,"quota":quota,"deltas":deltas}));
    }
    rows.reverse();
    if rows.is_empty() {
        return Err("history_unavailable");
    }
    Ok(rows)
}
fn forecast(rows: &[Value]) -> Value {
    let sigma = std::env::var("QUOTA_LENS_FORECAST_SIGMA_MIN")
        .ok()
        .and_then(|s| s.parse::<f64>().ok())
        .filter(|n| n.is_finite() && *n != 0.)
        .unwrap_or(30.)
        .max(5.);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs_f64();
    let mut clean: Vec<_> = rows
        .iter()
        .filter_map(|r| {
            Some((
                r["ts"].as_f64()?,
                r["quota"]["primary"].as_f64()?,
                &r["quota"],
            ))
        })
        .collect();
    clean.sort_by(|a, b| a.0.total_cmp(&b.0));
    let (mut pairs, mut weight, mut rate, mut secondary_weight, mut secondary_rate) =
        (0, 0., 0., 0., 0.);
    for pair in clean.windows(2) {
        let ((a, p, q), (b, n, r)) = (pair[0], pair[1]);
        let dt = (b - a) / 60.;
        let delta = n - p;
        if dt <= 0.5 || dt > 60. || delta <= 0.05 {
            continue;
        }
        let age = ((now - b) / 60.).max(0.);
        let w = (-0.5 * (age / sigma).powi(2)).exp();
        pairs += 1;
        weight += w;
        rate += w * delta / dt;
        if let (Some(first), Some(last)) = (q["secondary"].as_f64(), r["secondary"].as_f64())
            && last - first > 0.05
        {
            secondary_weight += w;
            secondary_rate += w * (last - first) / dt;
        }
    }
    let Some(&(_, primary, q)) = clean.last().filter(|_| weight > 0.) else {
        return json!({"available":false,"reason":"Недостаточно интервалов роста","pairs":pairs,"sigma_min":sigma});
    };
    rate /= weight;
    if secondary_weight > 0. {
        secondary_rate /= secondary_weight;
    }
    let secondary = q["secondary"].as_f64();
    let exhausted = primary >= 99.5 || q["limit_reached"] == true;
    json!({"available":true,"pairs":pairs,"sigma_min":sigma,"current_primary":primary,"rate_primary_per_min":(rate*10000.).round()/10000.,"exhausted":exhausted,"eta_primary_min":if exhausted{0.}else{((100.-primary)/rate).round()},"current_secondary":secondary,"rate_secondary_per_min":(secondary_rate*10000.).round()/10000.,"eta_secondary_min":secondary.filter(|_|secondary_rate>0.).map(|v|((100.-v)/secondary_rate).round()),"secondary_reset_s":q["reset_s"]})
}
