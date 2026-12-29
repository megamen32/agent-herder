//! Edge: the SQLite file `limit-history.sqlite` (mode 600, WAL). One pass
//! writes its rows and cursors in one transaction; WAL with normal sync
//! waits for the disk only when the journal moves into the file.
use super::{Reading, Spent, Step, Tokens, steps};
use crate::application::account_use::{Facts, Name, Proxied, Request, Session};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    collections::BTreeMap,
    path::{Path, PathBuf},
};

const VERSION: i64 = 1;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS reading(
    id INTEGER PRIMARY KEY,
    account TEXT NOT NULL,
    provider TEXT NOT NULL,
    plan TEXT NOT NULL,
    window_kind TEXT NOT NULL,
    period_s INTEGER NOT NULL,
    reset_at INTEGER NOT NULL,
    used_percent REAL NOT NULL,
    first_seen_ms INTEGER NOT NULL,
    last_seen_ms INTEGER NOT NULL,
    prev_last_seen_ms INTEGER);
CREATE INDEX IF NOT EXISTS reading_account ON reading(account, window_kind, last_seen_ms);
CREATE TABLE IF NOT EXISTS spent(
    account TEXT NOT NULL,
    model TEXT NOT NULL,
    effort TEXT NOT NULL,
    minute_ms INTEGER NOT NULL,
    bucket_s INTEGER NOT NULL,
    input INTEGER NOT NULL,
    output INTEGER NOT NULL,
    cache_read INTEGER NOT NULL,
    cache_write INTEGER NOT NULL,
    PRIMARY KEY(account, model, effort, minute_ms, bucket_s)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS spent_minute ON spent(bucket_s, minute_ms);
CREATE TABLE IF NOT EXISTS cursor(
    source TEXT PRIMARY KEY,
    byte_offset INTEGER NOT NULL,
    state TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS opencode_seen(
    id TEXT PRIMARY KEY,
    created_ms INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS request(
    source TEXT NOT NULL,
    session TEXT NOT NULL,
    account TEXT NOT NULL,
    model TEXT NOT NULL,
    at_ms INTEGER NOT NULL,
    input INTEGER NOT NULL,
    output INTEGER NOT NULL,
    cache_read INTEGER NOT NULL,
    cache_write INTEGER NOT NULL);
CREATE INDEX IF NOT EXISTS request_at ON request(at_ms);
CREATE TABLE IF NOT EXISTS proxied(
    account TEXT NOT NULL,
    client TEXT NOT NULL,
    conversation TEXT NOT NULL,
    model TEXT NOT NULL,
    at_ms INTEGER NOT NULL,
    input INTEGER NOT NULL,
    output INTEGER NOT NULL,
    cache_read INTEGER NOT NULL,
    cache_write INTEGER NOT NULL,
    refused TEXT NOT NULL);
CREATE INDEX IF NOT EXISTS proxied_at ON proxied(at_ms);
CREATE TABLE IF NOT EXISTS session(
    id TEXT PRIMARY KEY,
    parent TEXT,
    directory TEXT NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS account_name(
    name TEXT PRIMARY KEY,
    label TEXT NOT NULL,
    reset_at INTEGER NOT NULL) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS fit(
    account TEXT NOT NULL,
    calculated_ms INTEGER NOT NULL,
    from_ms INTEGER NOT NULL,
    days INTEGER NOT NULL,
    steps INTEGER NOT NULL,
    result TEXT NOT NULL,
    PRIMARY KEY(account, calculated_ms));
CREATE INDEX IF NOT EXISTS fit_latest ON fit(account, calculated_ms);
";

/// `$AGENT_HERDER_LIMIT_HISTORY_FILE`, else beside `channels/` in the state folder.
pub fn path(state_dir: &Path) -> PathBuf {
    std::env::var_os("AGENT_HERDER_LIMIT_HISTORY_FILE")
        .map(PathBuf::from)
        .unwrap_or_else(|| state_dir.join("limit-history.sqlite"))
}

pub(super) fn open(path: &Path) -> rusqlite::Result<Connection> {
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    {
        use std::os::unix::fs::OpenOptionsExt;
        let _ = std::fs::OpenOptions::new().create(true).append(true).mode(0o600).open(path);
    }
    let db = Connection::open(path)?;
    db.busy_timeout(std::time::Duration::from_secs(5))?;
    let _mode: String = db.query_row("PRAGMA journal_mode=WAL", [], |r| r.get(0))?;
    db.execute_batch("PRAGMA synchronous=NORMAL")?;
    let version: i64 = db.pragma_query_value(None, "user_version", |r| r.get(0))?;
    if version < VERSION {
        db.execute_batch(&format!("BEGIN; {SCHEMA} PRAGMA user_version={VERSION}; COMMIT;"))?;
    } else {
        db.execute_batch("CREATE TABLE IF NOT EXISTS fit(account TEXT NOT NULL, calculated_ms INTEGER NOT NULL, from_ms INTEGER NOT NULL, days INTEGER NOT NULL, steps INTEGER NOT NULL, result TEXT NOT NULL, PRIMARY KEY(account, calculated_ms)); CREATE INDEX IF NOT EXISTS fit_latest ON fit(account, calculated_ms);")?;
    }
    Ok(db)
}

#[derive(Clone, Debug)]
pub(crate) struct StoredFit {
    pub account: String,
    pub calculated_ms: i64,
    pub from_ms: i64,
    pub days: i64,
    pub steps: usize,
    pub result: serde_json::Value,
}

pub(crate) fn latest_fit(path: &Path, account: &str) -> rusqlite::Result<Option<StoredFit>> {
    let db = open(path)?;
    db.query_row("SELECT account, calculated_ms, from_ms, days, steps, result FROM fit WHERE account=?1 ORDER BY calculated_ms DESC LIMIT 1", [account], |row| {
        let result: String = row.get(5)?;
        Ok(StoredFit { account: row.get(0)?, calculated_ms: row.get(1)?, from_ms: row.get(2)?, days: row.get(3)?, steps: row.get::<_, i64>(4)? as usize, result: serde_json::from_str(&result).unwrap_or_default() })
    }).optional()
}

pub(crate) fn latest_fits(path: &Path) -> rusqlite::Result<Vec<StoredFit>> {
    let db = open(path)?;
    let mut query = db.prepare("SELECT f.account, f.calculated_ms, f.from_ms, f.days, f.steps, f.result FROM fit f JOIN (SELECT account, max(calculated_ms) calculated_ms FROM fit GROUP BY account) latest ON latest.account=f.account AND latest.calculated_ms=f.calculated_ms ORDER BY f.account")?;
    query.query_map([], |row| {
        let result: String = row.get(5)?;
        Ok(StoredFit { account: row.get(0)?, calculated_ms: row.get(1)?, from_ms: row.get(2)?, days: row.get(3)?, steps: row.get::<_, i64>(4)? as usize, result: serde_json::from_str(&result).unwrap_or_default() })
    })?.collect()
}

pub(crate) fn save_fit(path: &Path, fit: &StoredFit) -> rusqlite::Result<()> {
    let db = open(path)?;
    let result = serde_json::to_string(&fit.result).map_err(|_| rusqlite::Error::InvalidQuery)?;
    db.execute("INSERT INTO fit(account, calculated_ms, from_ms, days, steps, result) VALUES(?1, ?2, ?3, ?4, ?5, ?6)", params![fit.account, fit.calculated_ms, fit.from_ms, fit.days, fit.steps as i64, result])?;
    Ok(())
}

pub(super) type Cursors = BTreeMap<String, (u64, String)>;

pub(super) fn cursors(db: &Connection) -> rusqlite::Result<Cursors> {
    let mut query = db.prepare("SELECT source, byte_offset, state FROM cursor")?;
    let rows = query.query_map([], |r| Ok((r.get(0)?, (r.get::<_, i64>(1)? as u64, r.get(2)?))))?;
    rows.collect()
}

pub(super) fn seen(db: &Connection, ids: &[String]) -> rusqlite::Result<std::collections::BTreeSet<String>> {
    let mut query = db.prepare_cached("SELECT 1 FROM opencode_seen WHERE id=?1")?;
    let mut out = std::collections::BTreeSet::new();
    for id in ids {
        if query.query_row([id], |_| Ok(())).optional()?.is_some() {
            out.insert(id.clone());
        }
    }
    Ok(out)
}

fn reading(r: &rusqlite::Row) -> rusqlite::Result<Reading> {
    Ok(Reading {
        account: r.get("account")?,
        provider: r.get("provider")?,
        plan: r.get("plan")?,
        window: r.get("window_kind")?,
        period_s: r.get("period_s")?,
        reset_at: r.get("reset_at")?,
        percent: r.get("used_percent")?,
        first_ms: r.get("first_seen_ms")?,
        last_ms: r.get("last_seen_ms")?,
        prev_last_ms: r.get("prev_last_seen_ms")?,
    })
}

/// The latest row of every account window.
pub(super) fn last_readings(db: &Connection) -> rusqlite::Result<Vec<(i64, Reading)>> {
    let mut query = db.prepare(
        "SELECT r.* FROM reading r JOIN (SELECT account a, window_kind w, max(last_seen_ms) m FROM reading GROUP BY 1, 2) l
         ON r.account=l.a AND r.window_kind=l.w AND r.last_seen_ms=l.m ORDER BY r.id",
    )?;
    let rows = query.query_map([], |r| Ok((r.get::<_, i64>("id")?, reading(r)?)))?;
    // Two rows may share the latest moment; the newer row wins.
    let mut last = BTreeMap::new();
    for row in rows {
        let (id, row) = row?;
        last.insert((row.account.clone(), row.window.clone()), (id, row));
    }
    Ok(last.into_values().collect())
}

/// Everything one pass found, written at once.
#[derive(Default)]
pub(super) struct Batch {
    pub readings: Vec<(Option<i64>, Reading)>,
    pub spent: Vec<Spent>,
    pub cursors: Vec<(String, u64, String)>,
    pub seen: Vec<(String, i64)>,
    pub seen_before: Option<i64>,
    pub hourly_before: i64,
    pub requests: Vec<Request>,
    pub proxied: Vec<Proxied>,
    pub sessions: BTreeMap<String, Session>,
    pub names: Vec<Name>,
    pub requests_before: i64,
}

pub(super) fn commit(db: &mut Connection, batch: Batch) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    {
        let mut update = tx.prepare_cached(
            "UPDATE reading SET plan=?2, first_seen_ms=?3, last_seen_ms=?4 WHERE id=?1",
        )?;
        let mut insert = tx.prepare_cached(
            "INSERT INTO reading(account, provider, plan, window_kind, period_s, reset_at, used_percent, first_seen_ms, last_seen_ms, prev_last_seen_ms)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
        )?;
        for (id, r) in &batch.readings {
            match id {
                Some(id) => update.execute(params![id, r.plan, r.first_ms, r.last_ms])?,
                None => insert.execute(params![
                    r.account, r.provider, r.plan, r.window, r.period_s, r.reset_at, r.percent, r.first_ms, r.last_ms, r.prev_last_ms
                ])?,
            };
        }
        let mut spent = tx.prepare_cached(
            "INSERT INTO spent(account, model, effort, minute_ms, bucket_s, input, output, cache_read, cache_write)
             VALUES(?1, ?2, ?3, ?4, 60, ?5, ?6, ?7, ?8)
             ON CONFLICT DO UPDATE SET input=input+excluded.input, output=output+excluded.output,
             cache_read=cache_read+excluded.cache_read, cache_write=cache_write+excluded.cache_write",
        )?;
        for s in &batch.spent {
            let [a, b, c, d] = s.tokens.map(|x| x as i64);
            spent.execute(params![s.account, s.model, s.effort, s.minute_ms, a, b, c, d])?;
        }
        let mut cursor = tx.prepare_cached(
            "INSERT INTO cursor(source, byte_offset, state) VALUES(?1, ?2, ?3)
             ON CONFLICT(source) DO UPDATE SET byte_offset=excluded.byte_offset, state=excluded.state",
        )?;
        for (source, offset, state) in &batch.cursors {
            cursor.execute(params![source, *offset as i64, state])?;
        }
        let mut seen = tx.prepare_cached("INSERT OR IGNORE INTO opencode_seen(id, created_ms) VALUES(?1, ?2)")?;
        for (id, created) in &batch.seen {
            seen.execute(params![id, created])?;
        }
        let mut request = tx.prepare_cached("INSERT INTO request VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)")?;
        for r in &batch.requests {
            let [a, b, c, d] = r.tokens.map(|x| x as i64);
            request.execute(params![r.source, r.session, r.account, r.model, r.at_ms, a, b, c, d])?;
        }
        let mut proxied = tx.prepare_cached("INSERT INTO proxied VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)")?;
        for p in &batch.proxied {
            let [a, b, c, d] = p.tokens.map(|x| x as i64);
            proxied.execute(params![p.account, p.client, p.conversation, p.model, p.at_ms, a, b, c, d, p.refused])?;
        }
        let mut session = tx.prepare_cached("INSERT OR IGNORE INTO session VALUES(?1, ?2, ?3)")?;
        for (id, s) in &batch.sessions {
            session.execute(params![id, s.parent, s.directory])?;
        }
        let mut name = tx.prepare_cached("INSERT OR REPLACE INTO account_name VALUES(?1, ?2, ?3)")?;
        for n in &batch.names {
            name.execute(params![n.name, n.label, n.reset_at])?;
        }
    }
    for table in ["request", "proxied"] {
        tx.execute(&format!("DELETE FROM {table} WHERE at_ms < ?1"), [batch.requests_before])?;
    }
    if let Some(edge) = batch.seen_before {
        tx.execute("DELETE FROM opencode_seen WHERE created_ms < ?1", [edge])?;
    }
    tx.execute(
        "INSERT INTO spent(account, model, effort, minute_ms, bucket_s, input, output, cache_read, cache_write)
         SELECT account, model, effort, minute_ms - minute_ms % 3600000, 3600, sum(input), sum(output), sum(cache_read), sum(cache_write)
         FROM spent WHERE bucket_s=60 AND minute_ms < ?1 GROUP BY 1, 2, 3, 4
         ON CONFLICT DO UPDATE SET input=input+excluded.input, output=output+excluded.output,
         cache_read=cache_read+excluded.cache_read, cache_write=cache_write+excluded.cache_write",
        [batch.hourly_before],
    )?;
    tx.execute("DELETE FROM spent WHERE bucket_s=60 AND minute_ms < ?1", [batch.hourly_before])?;
    tx.commit()
}

/// Read: the steps of `account` that begin at or after `from_ms`, with the
/// readings and tokens of every account that belongs to it (see
/// `steps::members`; `links` maps an OpenCode route or a Claude Code folder
/// to its plan account).
pub fn steps_for(path: &Path, account: &str, from_ms: i64, links: &BTreeMap<String, String>) -> rusqlite::Result<Vec<Step>> {
    let db = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let readings_of = |who: &str| -> rusqlite::Result<Vec<Reading>> {
        let mut query = db.prepare_cached("SELECT * FROM reading WHERE account=?1")?;
        let rows = query.query_map([who], reading)?;
        rows.collect()
    };
    let own = readings_of(account)?;
    let mut candidates: Vec<String> = db
        .prepare("SELECT DISTINCT account FROM spent UNION SELECT DISTINCT account FROM reading")?
        .query_map([], |r| r.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    candidates.sort();
    let members = steps::members(account, &own, &candidates, links);
    let mut readings = Vec::new();
    let mut spent = Vec::new();
    let mut query = db.prepare_cached(
        "SELECT model, effort, minute_ms, input, output, cache_read, cache_write FROM spent WHERE account=?1 AND minute_ms>=?2",
    )?;
    for member in &members {
        readings.extend(readings_of(member)?);
        let rows = query.query_map(params![member, from_ms - from_ms.rem_euclid(3_600_000)], |r| {
            Ok(Spent {
                account: member.clone(),
                model: r.get(0)?,
                effort: r.get(1)?,
                minute_ms: r.get(2)?,
                tokens: [r.get::<_, i64>(3)? as u64, r.get::<_, i64>(4)? as u64, r.get::<_, i64>(5)? as u64, r.get::<_, i64>(6)? as u64],
            })
        })?;
        for row in rows {
            spent.push(row?);
        }
    }
    Ok(steps::steps(&readings, &spent, from_ms))
}

pub(crate) fn readings_for(path: &Path, account: &str, links: &BTreeMap<String, String>) -> rusqlite::Result<Vec<Reading>> {
    let db = read_only(path)?;
    let own = db.prepare("SELECT * FROM reading WHERE account=?1")?.query_map([account], reading)?.collect::<rusqlite::Result<Vec<_>>>()?;
    let mut candidates: Vec<String> = db.prepare("SELECT DISTINCT account FROM spent UNION SELECT DISTINCT account FROM reading")?.query_map([], |r| r.get(0))?.collect::<rusqlite::Result<_>>()?;
    candidates.sort();
    let members = steps::members(account, &own, &candidates, links);
    let mut out = Vec::new();
    for member in members {
        out.extend(db.prepare("SELECT * FROM reading WHERE account=?1")?.query_map([member], reading)?.collect::<rusqlite::Result<Vec<_>>>()?);
    }
    Ok(out)
}

fn read_only(path: &Path) -> rusqlite::Result<Connection> {
    Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
}

fn tokens(r: &rusqlite::Row) -> rusqlite::Result<Tokens> {
    Ok([
        r.get::<_, i64>("input")? as u64,
        r.get::<_, i64>("output")? as u64,
        r.get::<_, i64>("cache_read")? as u64,
        r.get::<_, i64>("cache_write")? as u64,
    ])
}

/// Read: the latest reading of every account window.
pub(crate) fn last_readings_at(path: &Path) -> rusqlite::Result<Vec<Reading>> {
    Ok(last_readings(&read_only(path)?)?.into_iter().map(|(_, r)| r).collect())
}

fn names(db: &Connection) -> rusqlite::Result<Vec<Name>> {
    db.prepare("SELECT name, label, reset_at FROM account_name")?
        .query_map([], |r| Ok(Name { name: r.get(0)?, label: r.get(1)?, reset_at: r.get(2)? }))?
        .collect()
}

/// The owner's names of the accounts, each with an end of its week. None
/// without a history.
pub fn account_names(state_dir: &Path) -> Vec<(String, i64)> {
    names_in(&path(state_dir))
}

pub(crate) fn names_in(history: &Path) -> Vec<(String, i64)> {
    let read = || names(&read_only(history)?);
    read().unwrap_or_default().into_iter().map(|n| (n.name, n.reset_at)).collect()
}

/// Read: the single requests since `from_ms`, what proxies say about them,
/// the known sessions (without titles) and account names.
pub(crate) fn account_facts(path: &Path, from_ms: i64) -> rusqlite::Result<Facts> {
    let db = read_only(path)?;
    let requests = db
        .prepare("SELECT * FROM request WHERE at_ms>=?1")?
        .query_map([from_ms], |r| {
            Ok(Request { source: r.get("source")?, session: r.get("session")?, account: r.get("account")?, model: r.get("model")?, at_ms: r.get("at_ms")?, tokens: tokens(r)? })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let proxied = db
        .prepare("SELECT * FROM proxied WHERE at_ms>=?1")?
        .query_map([from_ms], |r| {
            Ok(Proxied {
                account: r.get("account")?,
                client: r.get("client")?,
                conversation: r.get("conversation")?,
                model: r.get("model")?,
                at_ms: r.get("at_ms")?,
                tokens: tokens(r)?,
                refused: r.get("refused")?,
            })
        })?
        .collect::<rusqlite::Result<_>>()?;
    let sessions = db
        .prepare("SELECT id, parent, directory FROM session")?
        .query_map([], |r| Ok((r.get(0)?, Session { parent: r.get(1)?, directory: r.get(2)?, title: String::new() })))?
        .collect::<rusqlite::Result<_>>()?;
    let names = names(&db)?;
    Ok(Facts { requests, proxied, names, sessions })
}
