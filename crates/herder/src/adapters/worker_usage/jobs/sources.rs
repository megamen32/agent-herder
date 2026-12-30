use super::{BTreeMap, Cursor, Nodes, Path, Value, fs};
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use std::io::{BufRead, BufReader, Seek, SeekFrom};

const MAX_ROWS: usize = 4096;
const MAX_BYTES: u64 = 8 * 1024 * 1024;
fn opencode(
    db: &Connection,
    id: &str,
    c: &mut Cursor,
    start: i64,
    count: &mut usize,
) -> rusqlite::Result<()> {
    let Some((parent, model)) = db
        .prepare_cached("SELECT parent_id,model FROM session_v2 WHERE id=?1")?
        .query_row([id], |r| {
            Ok((
                r.get::<_, Option<String>>(0)?,
                r.get::<_, Option<String>>(1)?,
            ))
        })
        .optional()?
    else {
        return Ok(());
    };
    c.parent = parent;
    // Seek by creation time once, then advance on the per-session sequence index.
    if c.offset == 0 {
        let first = db.prepare_cached("SELECT seq FROM session_message WHERE session_id=?1 AND time_created>=?2 ORDER BY time_created LIMIT 1")?
            .query_row(rusqlite::params![id,start*1000],|r|r.get::<_,u64>(0)).optional()?;
        let Some(seq) = first else { return Ok(()) };
        c.offset = seq;
    }
    let mut stmt=db.prepare_cached("SELECT seq,time_created,json_extract(data,'$.model'),json_extract(data,'$.tokens'),json_extract(data,'$.time.completed') IS NOT NULL FROM session_message WHERE session_id=?1 AND type='assistant' AND seq>=?2 AND time_created>=?3 ORDER BY seq LIMIT ?4")?;
    let mut rows = stmt.query(rusqlite::params![
        id,
        c.offset,
        start * 1000,
        MAX_ROWS - *count
    ])?;
    while let Some(row) = rows.next()? {
        *count += 1;
        let raw = row
            .get::<_, Option<String>>(2)?
            .or_else(|| model.clone())
            .unwrap_or_default();
        let m: Value = serde_json::from_str(&raw).unwrap_or_default();
        let Some(raw) = row.get::<_, Option<String>>(3)? else {
            if !row.get::<_, bool>(4)? {
                break;
            }
            c.offset = row.get::<_, u64>(0)? + 1;
            continue;
        };
        let t: Value = serde_json::from_str(&raw).unwrap_or_default();
        let name = format!(
            "{}/{}",
            m["providerID"].as_str().unwrap_or_default(),
            m["id"]
                .as_str()
                .or(m["modelID"].as_str())
                .unwrap_or("unknown")
        );
        let n = |key: &str| t.pointer(key).and_then(Value::as_f64).unwrap_or_default();
        c.add(
            row.get::<_, i64>(1)? / 1000,
            name,
            [
                n("/input"),
                n("/output") + n("/reasoning"),
                n("/cache/read"),
                n("/cache/write"),
            ],
        );
        c.offset = row.get::<_, u64>(0)? + 1;
    }
    Ok(())
}
fn event(c: &mut Cursor, v: &Value, start: i64) {
    let p = &v["payload"];
    if v["type"] == "session_meta" {
        c.parent = p
            .pointer("/source/subagent/thread_spawn/parent_thread_id")
            .and_then(Value::as_str)
            .map(str::to_owned);
    }
    if v["type"] == "turn_context" {
        c.model = p["model"].as_str().unwrap_or("unknown").to_owned();
    }
    if p["type"] != "token_count" {
        return;
    }
    let info = &p["info"];
    let Some(total) = info["total_token_usage"]["total_tokens"].as_u64() else {
        return;
    };
    if c.total.replace(total) == Some(total) {
        return;
    }
    let Some(t) = v["timestamp"]
        .as_str()
        .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
    else {
        return;
    };
    if t.timestamp() >= start {
        c.add(
            t.timestamp(),
            format!("codex/{}", c.model),
            super::super::codex::delta(info),
        );
    }
}
pub(super) fn append(
    path: &Path,
    c: &mut Cursor,
    start: i64,
    count: &mut usize,
    bytes: &mut u64,
    consume: fn(&mut Cursor, &Value, i64),
) -> std::io::Result<()> {
    let mut f = fs::File::open(path)?;
    let size = f.metadata()?.len();
    if size < c.offset {
        let worker = c.claude.worker;
        *c = Cursor::default();
        c.claude.worker = worker;
    }
    if size == c.offset {
        return Ok(());
    }
    f.seek(SeekFrom::Start(c.offset))?;
    let mut r = BufReader::new(f);
    let mut line = String::new();
    while *count < MAX_ROWS && *bytes < MAX_BYTES {
        line.clear();
        let n = r.read_line(&mut line)?;
        if n == 0 || !line.ends_with('\n') {
            break;
        }
        if (line.contains("\"assistant\"")
            || line.contains("modelUsage")
            || line.contains("token_count")
            || line.contains("turn_context")
            || line.contains("session_meta"))
            && let Ok(v) = serde_json::from_str(&line)
        {
            consume(c, &v, start);
        }
        c.offset += n as u64;
        *bytes += n as u64;
        *count += 1;
    }
    Ok(())
}
pub(super) fn files(p: &Path) -> impl Iterator<Item = std::path::PathBuf> + use<> {
    fs::read_dir(p)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
}
pub(super) fn update(
    home: &Path,
    nodes: &mut Nodes,
    cache: &mut BTreeMap<String, Cursor>,
    today: i64,
) -> (usize, Vec<&'static str>) {
    let start = (today - 7) * 86400;
    let mut count = 0;
    let mut bytes = 0;
    let mut issues = vec![];
    let path = home.join(".local/share/opencode/opencode.db");
    if let Ok(db) = Connection::open_with_flags(path, OpenFlags::SQLITE_OPEN_READ_ONLY) {
        for id in nodes.keys() {
            if count >= MAX_ROWS {
                break;
            }
            if id.starts_with("session_") {
                continue;
            }
            let mut c = cache.remove(id).unwrap_or_default();
            let read = opencode(&db, id, &mut c, start, &mut count);
            if c.offset != 0 || c.parent.is_some() || !c.days.is_empty() {
                cache.insert(id.clone(), c);
            }
            if read.is_err() {
                issues.push("OpenCode unavailable");
                break;
            }
        }
    } else {
        issues.push("OpenCode unavailable");
    }
    let mut seen = std::collections::BTreeSet::new();
    for dir in files(home).filter(|d| {
        d.file_name()
            .is_some_and(|s| s.to_string_lossy().starts_with(".codex"))
    }) {
        let Ok(profile) = dir.canonicalize() else {
            continue;
        };
        let Ok(state) = crate::adapters::codex::inventory::open_state(&profile) else {
            continue;
        };
        let Ok(mut stmt) = state.prepare("SELECT rollout_path FROM threads WHERE id=?1") else {
            issues.push("Codex index unavailable");
            continue;
        };
        for id in nodes.keys() {
            if count >= MAX_ROWS || bytes >= MAX_BYTES {
                break;
            }
            if seen.contains(id) {
                continue;
            }
            let Ok(raw) = stmt.query_row([id], |r| r.get::<_, String>(0)) else {
                continue;
            };
            let Ok(path) = Path::new(&raw).canonicalize() else {
                issues.push("Codex rollout missing");
                continue;
            };
            if !["sessions", "archived_sessions", "archived_threads"]
                .iter()
                .any(|d| path.starts_with(profile.join(d)))
            {
                continue;
            }
            seen.insert(id.clone());
            if path
                .metadata()
                .ok()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .is_some_and(|t| t.as_secs() < start as u64)
            {
                continue;
            }
            if append(
                &path,
                cache.entry(id.clone()).or_default(),
                start,
                &mut count,
                &mut bytes,
                event,
            )
            .is_err()
            {
                issues.push("Codex unavailable");
            }
        }
    }
    if count >= MAX_ROWS || bytes >= MAX_BYTES {
        issues.push("partial: more records pending");
    }
    (count, issues)
}

pub(super) fn listing(rows: &[Value]) -> Nodes {
    let mut nodes = Nodes::new();
    for row in rows {
        let Some(id) = row["id"].as_str().or(row["nativeSessionId"].as_str()) else {
            continue;
        };
        let node = nodes.entry(id.into()).or_default();
        node.link = crate::session_link::inventory_link(row);
        node.title = row["title"].as_str().filter(|title| *title != id
            && node.link.as_ref().is_none_or(|link| *title != link.label))
            .unwrap_or("Без названия").to_owned();
        if let Some(parent) = row["parent"]
            .as_str()
            .or(row["parentSession"]["nativeSessionId"].as_str())
            .or(row["meta"]["parentSessionId"].as_str())
        {
            node.parent = Some(parent.into());
        }
    }
    nodes
}
