//! Read local OpenCode transcript parts through its existing SQLite tables.
//! Use a read-only connection; never export message bodies or execute their text.
use super::{
    Coverage, DAY, MAX_BYTES, QUIET_DAYS, SOURCE_TAIL, policy::value_paths, real_dir, source,
};
use rusqlite::{Connection, OpenFlags, params};
use serde_json::Value;
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::{Duration, SystemTime},
};

const SESSIONS: usize = 192;
const PARTS: usize = 256;

pub(super) fn observe(
    home: &Path,
    now: SystemTime,
    loose: &BTreeMap<PathBuf, u64>,
    history: &mut BTreeMap<PathBuf, String>,
    referenced: &mut BTreeSet<PathBuf>,
    coverage: &mut Coverage,
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(dir) = real_dir(home, ".local/share/opencode")? else {
        return Ok(());
    };
    let path = dir.join("opencode.db");
    if !path.try_exists()? {
        return Ok(());
    }
    if source(path.clone(), unsafe { libc::geteuid() }).is_none() {
        coverage.incomplete = true;
        return Ok(());
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    let cutoff = (now - Duration::from_secs(QUIET_DAYS * DAY))
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_millis() as i64;
    let v2 = db.query_row(
        "SELECT count(*) = 3 FROM sqlite_master WHERE type = 'table'
         AND name IN ('session_v2', 'session_message', 'session_part')",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    let sessions = if v2 { "session_v2" } else { "session" };
    let mut before = db.prepare(&format!(
        "SELECT id, directory FROM {sessions} WHERE time_updated <= ?1 ORDER BY time_updated DESC, id LIMIT ?2"
    ))?;
    let mut after = db.prepare(&format!(
        "SELECT id, directory FROM {sessions} WHERE time_updated > ?1 ORDER BY time_updated DESC, id LIMIT ?2"
    ))?;
    let mut parts = db.prepare(if v2 {
        // Older v2 messages embed parts in data; newer ones store each part separately.
        "SELECT CASE WHEN length(CAST(data AS BLOB)) <= ?2 THEN data END, role
         FROM (
            SELECT m.data, m.type AS role, m.seq, -1 AS ordinal
            FROM session_message m WHERE m.session_id = ?1
            UNION ALL
            SELECT p.data, m.type, m.seq, p.ordinal
            FROM session_part p JOIN session_message m ON m.session_id = p.session_id AND m.id = p.message_id
            WHERE p.session_id = ?1
         ) ORDER BY seq DESC, ordinal DESC LIMIT ?3"
    } else {
        "SELECT CASE WHEN length(CAST(p.data AS BLOB)) <= ?2 THEN p.data END,
            json_extract(m.data,'$.role')
         FROM part p JOIN message m ON m.session_id = p.session_id AND m.id = p.message_id
         WHERE p.session_id = ?1 ORDER BY p.id DESC LIMIT ?3"
    })?;
    for (recent, query) in [(true, &mut after), (false, &mut before)] {
        let mut budget = MAX_BYTES;
        let mut sessions = query.query(params![cutoff, SESSIONS as i64 + 1])?;
        let mut sessions_read = 0;
        while let Some(session) = sessions.next()? {
            if sessions_read == SESSIONS || budget == 0 {
                coverage.incomplete = true;
                break;
            }
            sessions_read += 1;
            coverage.read += 1;
            let id: String = session.get(0)?;
            let dir: String = session.get(1)?;
            let cwd = Path::new(&dir);
            let mut rows = parts.query(params![id, SOURCE_TAIL as i64, PARTS as i64 + 1])?;
            let mut paths = BTreeSet::new();
            let mut seen = 0;
            while let Some(row) = rows.next()? {
                if seen == PARTS || budget == 0 {
                    coverage.incomplete = true;
                    break;
                }
                seen += 1;
                let data: Option<String> = row.get(0)?;
                let role: Option<String> = row.get(1)?;
                if !recent && role.as_deref() != Some("assistant") {
                    continue;
                }
                let Some(data) = data.filter(|data| data.len() <= budget) else {
                    coverage.incomplete = true;
                    continue;
                };
                budget -= data.len();
                match serde_json::from_str::<Value>(&data) {
                    Ok(value) => value_paths(&value, cwd, home, loose, &mut paths),
                    Err(_) => coverage.incomplete = true,
                }
            }
            if recent {
                referenced.extend(paths);
            } else {
                for path in paths {
                    history
                        .entry(path)
                        .or_insert_with(|| format!("OpenCode {id}"));
                }
            }
        }
    }
    Ok(())
}
