//! Edge: one pass. Under a file lock (never two processes at once) it notes
//! the plan readings and reads only new rollout lines, new Claude Code lines
//! and new OpenCode messages from cursors kept in the same database; rows
//! and cursors are written in one transaction, so a crash or restart in the
//! middle neither loses nor doubles anything.
use super::{
    BACKFILL_MS, REQUESTS_KEPT_MS, Spent, hourly_before, note,
    driver::Selection,
    parse::{self, ClaudeFile, CodexFile, ProxyLine, Route},
    sources::{Sources, files, new_lines},
    store::{self, Batch, Cursors},
};
use crate::adapters::worker_usage::Routes;
use crate::application::account_use::Request;
use rusqlite::{Connection, OpenFlags};
use serde::{Serialize, de::DeserializeOwned};
use serde_json::{Value, json};
use std::{
    io,
    path::{Path, PathBuf},
    time::Duration,
};

/// What one pass did.
#[derive(Debug, Default, PartialEq)]
pub struct Pass {
    /// Another pass held the lock.
    pub skipped: bool,
    pub readings: usize,
    pub spent: usize,
    pub codex_event_files: usize,
    pub codex_reconcile_only_files: usize,
}

/// One pass over this user's home with the live OpenCode settings.
pub fn run_once(state_dir: &Path, plans: &Value) -> io::Result<Pass> {
    let home = std::env::var_os("HOME").map(PathBuf::from).ok_or_else(|| io::Error::other("no HOME"))?;
    let now = chrono::Utc::now().timestamp_millis();
    let sources = live_sources(&home, state_dir);
    pass(&store::path(state_dir), &sources, plans, None, now)
}

pub(super) fn live_sources(home: &Path, state_dir: &Path) -> Sources {
    let mut sources = Sources::under(home);
    if let Some(moved) = std::env::var_os("OPENCODE_DB_PATH").filter(|p| !p.is_empty()) {
        sources.opencode = Some(PathBuf::from(moved));
    }
    sources.proxy = Some(state_dir.join("limit-readings/requests"));
    sources
}

fn lock(db: &Path) -> io::Result<Option<std::fs::File>> {
    if let Some(dir) = db.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let file = std::fs::File::create(db.with_extension("lock"))?;
    match file.try_lock() {
        Ok(()) => Ok(Some(file)),
        Err(std::fs::TryLockError::WouldBlock) => Ok(None),
        Err(std::fs::TryLockError::Error(error)) => Err(error),
    }
}

/// One pass at `now_ms`. `opencode_config` stands in for the OpenCode
/// settings file (tests); `None` reads the live one.
pub fn pass(db_path: &Path, sources: &Sources, plans: &Value, opencode_config: Option<&Value>, now_ms: i64) -> io::Result<Pass> {
    selected_pass(db_path, sources, plans, opencode_config, now_ms, None)
}

pub(super) fn selected_pass(db_path: &Path, sources: &Sources, plans: &Value, opencode_config: Option<&Value>, now_ms: i64, selection: Option<&Selection>) -> io::Result<Pass> {
    let Some(_lock) = lock(db_path)? else {
        return Ok(Pass { skipped: true, ..Pass::default() });
    };
    let routes = opencode_config.map_or_else(Routes::read, |config| Routes::from_config(config.clone()));
    let mut db = store::open(db_path).map_err(io::Error::other)?;
    let periodic = selection.is_none_or(|s| s.periodic);
    let cursors = match selection {
        Some(s) if !periodic => store::cursors_for(&db, s.paths.iter().map(|p| format!("file:{}", p.display()))),
        _ => store::cursors(&db),
    }.map_err(io::Error::other)?;
    let since = now_ms - BACKFILL_MS;
    let mut batch = Batch { retention: periodic.then(|| (hourly_before(now_ms), now_ms - REQUESTS_KEPT_MS)), ..Batch::default() };
    let mut observations = parse::plan_observations(plans, now_ms);
    let mut spent: Vec<Spent> = Vec::new();

    let mut done = Pass::default();
    let paths = match selection {
        Some(selection) => selection.paths.clone(),
        None => sources.codex.iter().flat_map(|dir| files(dir, &|name| name.starts_with("rollout-"))).collect(),
    };
    for path in paths {
        let wanted = |text: &str| ["token_count", "turn_context", "session_meta"].iter().any(|w| text.contains(w));
        let cursor = scan(&path, &cursors, since, wanted, |state: &mut CodexFile, row| {
            batch.sessions.extend(parse::codex_session(state, row));
            let (looks, used) = parse::codex_line(state, row, since);
            observations.extend(looks);
            batch.requests.extend(used.as_ref().map(|s| request("codex", &state.session, s)));
            spent.extend(used);
        });
        if let (Some(_), Some(selection)) = (&cursor, selection) {
            if selection.events.contains(&path) {
                done.codex_event_files += 1;
            } else {
                done.codex_reconcile_only_files += 1;
            }
        }
        batch.cursors.extend(cursor);
    }
    for (account, dir) in &sources.claude {
        for path in files(dir, &|_: &str| true) {
            let wanted = |text: &str| text.contains("\"assistant\"");
            let cursor = scan(&path, &cursors, since, wanted, |state: &mut ClaudeFile, row| {
                if let Some(used) = parse::claude_line(state, row, account, since) {
                    let session = parse::claude_session(row);
                    let id = session.as_ref().map_or("", |(id, _)| id);
                    batch.requests.push(request("claude code", id, &used));
                    batch.sessions.extend(session);
                    spent.push(used);
                }
            });
            batch.cursors.extend(cursor);
        }
    }
    if let Some(file) = sources.opencode.as_deref().filter(|p| p.is_file()) {
        // An unreadable OpenCode store writes nothing and is read again next pass.
        if let Ok(found) = opencode(file, &db, &cursors, since, now_ms, &routes) {
            batch.requests.extend(found.spent.iter().map(|(session, s)| request("opencode", session, s)));
            spent.extend(found.spent.into_iter().map(|(_, s)| s));
            batch.cursors.push(found.cursor);
            batch.seen = found.seen;
            batch.seen_before = Some(found.seen_before);
        }
    }

    for path in sources.proxy.iter().flat_map(|dir| files(dir, &|_: &str| true)) {
        let cursor = scan(&path, &cursors, since, |_: &str| true, |_: &mut (), row| match parse::proxy_line(row, since) {
            Some(ProxyLine::Request(p)) => batch.proxied.push(p),
            Some(ProxyLine::Name(n)) => batch.names.push(n),
            None => {}
        });
        batch.cursors.extend(cursor);
    }

    if !observations.is_empty() {
        let last = store::last_readings(&db).map_err(io::Error::other)?;
        batch.readings = note::fold(last, observations);
    }
    batch.spent = super::aggregate(spent);
    done.readings = batch.readings.len();
    done.spent = batch.spent.len();
    if periodic || !batch.cursors.is_empty() {
        store::commit(&mut db, batch).map_err(io::Error::other)?;
    }
    Ok(done)
}

fn request(source: &str, session: &str, spent: &Spent) -> Request {
    Request {
        source: source.to_owned(),
        session: session.to_owned(),
        account: spent.account.clone(),
        model: spent.model.clone(),
        at_ms: spent.minute_ms,
        tokens: spent.tokens,
    }
}

/// New complete lines of one file from its cursor; `None` when nothing is new.
fn scan<S: Default + Serialize + DeserializeOwned>(
    path: &Path,
    cursors: &Cursors,
    since: i64,
    wanted: impl Fn(&str) -> bool,
    mut each: impl FnMut(&mut S, &Value),
) -> Option<(String, u64, String)> {
    let key = format!("file:{}", path.display());
    let meta = path.metadata().ok()?;
    let known = cursors.get(&key);
    let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as i64;
    if known.is_none() && modified < since {
        return None;
    }
    let (offset, state) = known.cloned().unwrap_or_default();
    if meta.len() == offset {
        return None;
    }
    // A shorter file was replaced: read it again from the start.
    let (offset, mut state) = if meta.len() < offset {
        (0, S::default())
    } else {
        (offset, serde_json::from_str(&state).unwrap_or_default())
    };
    let end = new_lines(path, offset, |text| {
        if wanted(text)
            && let Ok(row) = serde_json::from_str::<Value>(text)
        {
            each(&mut state, &row);
        }
    })
    .ok()?;
    (end != offset).then(|| (key, end, serde_json::to_string(&state).unwrap_or_default()))
}

/// Where an OpenCode model name leads.
fn route(routes: &Routes, model: &str) -> Route {
    let (prefix, real) = routes.resolve(model);
    let provider = model.split('/').next().unwrap_or_default().split("-herder-").next().unwrap_or_default();
    let account = if prefix.is_empty() { format!("opencode:{provider}") } else { format!("opencode:{provider}:{prefix}") };
    let model_id = real.split_once('/').map_or(real.as_str(), |(_, id)| id).to_owned();
    Route { account, model: model_id, effort: routes.effort(model).unwrap_or_default() }
}

struct OpenCode {
    /// With the session of each message.
    spent: Vec<(String, Spent)>,
    cursor: (String, u64, String),
    seen: Vec<(String, i64)>,
    seen_before: i64,
}

/// New assistant messages of opencode.db. Only the time, model and token
/// fields are read, never the content.
fn opencode(file: &Path, db: &Connection, cursors: &Cursors, since: i64, now_ms: i64, routes: &Routes) -> rusqlite::Result<OpenCode> {
    let key = "opencode".to_owned();
    let old = cursors.get(&key).map_or(since, |(at, _)| *at as i64);
    let source = Connection::open_with_flags(file, OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX)?;
    source.busy_timeout(Duration::from_secs(2))?;
    let mut query = source.prepare(
        "SELECT id, time_created, json_extract(data,'$.time.completed'), json_extract(data,'$.model'), json_extract(data,'$.tokens'), session_id
         FROM session_message WHERE time_created>=?1 AND type='assistant' ORDER BY time_created",
    )?;
    let rows: Vec<(String, i64, Option<i64>, Option<String>, Option<String>, String)> = query
        .query_map([old], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))?
        .collect::<rusqlite::Result<_>>()?;
    let ids: Vec<String> = rows.iter().filter(|r| r.2.is_some()).map(|r| r.0.clone()).collect();
    let counted = store::seen(db, &ids)?;
    let parse_json = |text: &Option<String>| text.as_deref().and_then(|t| serde_json::from_str::<Value>(t).ok()).unwrap_or_default();
    let mut out = OpenCode { spent: vec![], cursor: (key, 0, String::new()), seen: vec![], seen_before: 0 };
    let mut marks = Vec::with_capacity(rows.len());
    for (id, created, completed, model, tokens, session) in &rows {
        marks.push((*created, completed.is_some()));
        if completed.is_none() || counted.contains(id) {
            continue;
        }
        let data = json!({"time":{"completed":completed},"model":parse_json(model),"tokens":parse_json(tokens)});
        out.spent.extend(parse::opencode_message(&data, |name| route(routes, name)).map(|s| (session.clone(), s)));
        out.seen.push((id.clone(), *created));
    }
    let next = parse::opencode_cursor(old, &marks, now_ms);
    out.cursor.1 = next as u64;
    out.seen_before = next;
    Ok(out)
}
