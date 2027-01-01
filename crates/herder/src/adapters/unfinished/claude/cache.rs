//! Shared by the panel and goal listing. A warm read only drains hook hints;
//! a due read checks the inventory and opens only new or changed transcripts.
use super::{events, session};
use crate::{
    adapters::unfinished::{Read, sqlite},
    domain::unfinished::Evidence,
    workflows::autopilot::settings,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, HashMap},
    fs, io,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, PoisonError},
    time::{Duration, Instant, SystemTime},
};

const NEWEST: usize = 300;
const DEFAULT_SECONDS: u64 = 300;
const SETTINGS_SECTION: &str = "claudeTranscriptReconcile";

#[derive(Clone, Copy, PartialEq, Eq)]
struct Revision {
    modified: SystemTime,
    len: u64,
    dev: u64,
    ino: u64,
    ctime: (i64, i64),
}

struct Cached {
    revision: Revision,
    evidence: Option<Evidence>,
}

type Inventory = BTreeMap<PathBuf, Revision>;
type Rows = BTreeMap<PathBuf, Cached>;

#[derive(Default)]
struct Cache {
    rows: Rows,
    reconciled: Option<Instant>,
    last_run: Option<Report>,
    event_changes: u64,
    events_at_reconcile: u64,
    retry: bool,
}

#[derive(Serialize)]
struct Report {
    at_ms: i64,
    /// None on baseline or failure, never an apparent zero.
    missed_changes: Option<usize>,
    event_changes: u64,
    transcripts_read: usize,
    bytes_read: u64,
    failed: bool,
}

fn shared(home: &Path) -> Arc<Mutex<Cache>> {
    type Shelves = Mutex<HashMap<PathBuf, Arc<Mutex<Cache>>>>;
    static SHELVES: OnceLock<Shelves> = OnceLock::new();
    SHELVES
        .get_or_init(Shelves::default)
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entry(home.to_owned())
        .or_default()
        .clone()
}

fn seconds(section: &Value) -> u64 {
    section["periodSeconds"]
        .as_u64()
        .filter(|n| (60..=3600).contains(n))
        .unwrap_or(DEFAULT_SECONDS)
}

fn period() -> Duration {
    let section = settings::document_path()
        .and_then(|path| settings::read_section(&path, SETTINGS_SECTION).ok());
    Duration::from_secs(seconds(section.as_ref().unwrap_or(&Value::Null)))
}

pub fn diagnostics(home: &Path) -> Value {
    let period_seconds = period().as_secs();
    let shelf = shared(home);
    let Ok(cache) = shelf.try_lock() else {
        return json!({"status":"reading","period_seconds":period_seconds});
    };
    json!({
        "status": if cache.retry { "retry_pending" } else if cache.reconciled.is_some() { "observed" } else { "not_yet_observed" },
        "period_seconds": period_seconds,
        "event_changes_since_start": cache.event_changes,
        "last_reconcile": cache.last_run
    })
}

pub(in crate::adapters::unfinished) fn read(home: &Path) -> Read {
    let shelf = shared(home);
    let mut cache = shelf.lock().unwrap_or_else(PoisonError::into_inner);
    cache
        .refresh(home, Instant::now(), SystemTime::now(), period())
        .map_err(sqlite::unreadable)?;
    Ok(cache
        .rows
        .values()
        .filter_map(|row| row.evidence.clone())
        .collect())
}

fn due(last: Option<Instant>, now: Instant, period: Duration, retry: bool) -> bool {
    retry || last.is_none_or(|last| now.saturating_duration_since(last) >= period)
}

impl Cache {
    fn refresh(
        &mut self,
        home: &Path,
        now: Instant,
        wall: SystemTime,
        period: Duration,
    ) -> io::Result<()> {
        // Drain before a scheduled inventory check so already signalled changes
        // are not attributed to the fallback. Leave fresh hints for the next
        // read if the transcript writer has not had time to flush yet.
        if self.reconciled.is_some()
            && let Err(error) = self.refresh_events(home, wall)
        {
            eprintln!("claude unfinished: event refresh failed, reconciling: {error}");
            self.retry = true;
        }
        if !due(self.reconciled, now, period, self.retry) {
            return Ok(());
        }
        let mut report = Report {
            at_ms: chrono::DateTime::<chrono::Utc>::from(wall).timestamp_millis(),
            missed_changes: None,
            event_changes: self.event_changes - self.events_at_reconcile,
            transcripts_read: 0,
            bytes_read: 0,
            failed: false,
        };
        let result = self.reconcile(home, &mut report);
        report.failed = result.is_err();
        self.retry = report.failed;
        if !report.failed {
            self.reconciled = Some(now);
            self.events_at_reconcile = self.event_changes;
        }
        if let Ok(line) = serde_json::to_string(&report) {
            eprintln!("claude_transcript_reconcile {line}");
        }
        self.last_run = Some(report);
        result
    }

    fn refresh_events(&mut self, home: &Path, wall: SystemTime) -> io::Result<()> {
        // Coalesced hints may refer to two aliases of one transcript.
        let mut observed = Inventory::new();
        for path in events::drain(home, wall)? {
            if let Some(revision) = stat(&path)? {
                observed.insert(path, revision);
            }
        }
        let kept = newest(
            self.rows
                .iter()
                .filter(|(path, _)| !observed.contains_key(*path))
                .map(|(path, row)| (path, row.revision))
                .chain(observed.iter().map(|(path, rev)| (path, *rev))),
        );
        let mut read = IoCounts::default();
        for (path, revision) in observed {
            if kept.contains_key(&path)
                && differs(&self.rows, &path, revision)
                && let Some(row) = load(&path, revision, &mut read)?
            {
                self.rows.insert(path, row);
                self.event_changes += 1;
            }
        }
        self.rows.retain(|path, _| kept.contains_key(path));
        Ok(())
    }

    fn reconcile(&mut self, home: &Path, report: &mut Report) -> io::Result<()> {
        let all = inventory(home)?;
        let kept = newest(all.iter().map(|(path, revision)| (path, *revision)));
        let mut changed = Rows::new();
        let mut read = IoCounts::default();
        for (path, revision) in &kept {
            if differs(&self.rows, path, *revision) {
                let row = load(path, *revision, &mut read);
                report.transcripts_read = read.transcripts;
                report.bytes_read = read.bytes;
                if let Some(row) = row? {
                    changed.insert(path.clone(), row);
                }
            }
        }
        if self.reconciled.is_some() {
            report.missed_changes = Some(changed.len() + disappeared(&self.rows, &all));
        }
        self.rows
            .retain(|path, row| kept.get(path) == Some(&row.revision));
        self.rows.append(&mut changed);
        Ok(())
    }
}

fn differs(rows: &Rows, path: &Path, revision: Revision) -> bool {
    rows.get(path).is_none_or(|row| row.revision != revision)
}

fn disappeared(rows: &Rows, all: &Inventory) -> usize {
    rows.keys().filter(|path| !all.contains_key(*path)).count()
}

fn newest<'a>(rows: impl Iterator<Item = (&'a PathBuf, Revision)>) -> Inventory {
    let mut ranked: Vec<_> = rows.collect();
    ranked.sort_unstable_by_key(|(path, rev)| std::cmp::Reverse((rev.modified, *path)));
    ranked
        .into_iter()
        .take(NEWEST)
        .map(|(path, rev)| (path.clone(), rev))
        .collect()
}

fn entries(folder: &Path) -> io::Result<Vec<PathBuf>> {
    match fs::read_dir(folder) {
        Ok(entries) => entries.map(|e| e.map(|e| e.path())).collect(),
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(vec![])
        }
        Err(e) => Err(e),
    }
}

fn inventory(home: &Path) -> io::Result<Inventory> {
    let mut found = Inventory::new();
    for profile in entries(home)? {
        if profile
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(events::profile)
        {
            for project in entries(&profile.join("projects"))? {
                for file in entries(&project)?
                    .into_iter()
                    .filter(|p| p.extension().is_some_and(|ext| ext == "jsonl"))
                {
                    let Some(revision) = stat(&file)? else {
                        continue;
                    };
                    match file.canonicalize() {
                        Ok(real) => {
                            found.insert(real, revision);
                        }
                        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                        Err(e) => return Err(e),
                    }
                }
            }
        }
    }
    Ok(found)
}

fn stat(path: &Path) -> io::Result<Option<Revision>> {
    let m = match fs::metadata(path) {
        Ok(m) if m.is_file() => m,
        Ok(_) => return Ok(None),
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    Ok(Some(Revision {
        modified: m.modified()?,
        len: m.len(),
        dev: m.dev(),
        ino: m.ino(),
        ctime: (m.ctime(), m.ctime_nsec()),
    }))
}

#[derive(Default)]
struct IoCounts {
    transcripts: usize,
    bytes: u64,
}

fn load(path: &Path, revision: Revision, reads: &mut IoCounts) -> io::Result<Option<Cached>> {
    let content = match fs::read(path) {
        Ok(content) => content,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e),
    };
    reads.transcripts += 1;
    reads.bytes += content.len() as u64;
    Ok(Some(Cached {
        revision,
        evidence: session(&String::from_utf8_lossy(&content)),
    }))
}

#[cfg(test)]
mod tests;
