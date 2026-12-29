//! What the agents of this machine did in the last days, for the page "Статистика".
//!
//! The stores of the harnesses are read directly. `codex` and `native` turn one session into a
//! [`session::Session`], `summary` folds sessions into the numbers of the page; the decisions of both
//! are pure. A session is read again only when its store says it changed (`store`), so only the first
//! count of a period is long.
mod codex;
mod native;
mod session;
mod store;
mod summary;

#[cfg(test)]
mod summary_tests;
#[cfg(test)]
mod tests;

pub use summary::{Progress, Report, Source, State, empty};

use std::{
    fs, io,
    path::{Path, PathBuf},
};
use summary::Window;

/// Raised whenever the numbers change their meaning: an older snapshot is not shown.
const COMPUTATION: u32 = 4;
const DAY_MS: i64 = 86_400_000;

#[derive(Clone, Debug)]
pub struct Places {
    /// The Codex home: `sessions` and `archived_sessions` are inside.
    pub codex: PathBuf,
    pub opencode: PathBuf,
    pub zcode: PathBuf,
    /// Snapshots and the store of read sessions.
    pub cache: PathBuf,
}

#[derive(serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
struct Snapshot {
    computation_version: u32,
    #[serde(flatten)]
    report: Report,
}

fn snapshot_path(cache: &Path, days: u32) -> PathBuf {
    cache.join(format!("activity-statistics-{days}d.json"))
}

/// The last counted report of a period. A snapshot of another computation is none.
pub fn snapshot(cache: &Path, days: u32) -> Option<Report> {
    let bytes = fs::read(snapshot_path(cache, days)).ok()?;
    let found: Snapshot = serde_json::from_slice(&bytes).ok()?;
    (found.computation_version == COMPUTATION && found.report.window_days == days).then_some(found.report)
}

/// Reads the stores and replaces the snapshot of one period.
pub fn refresh(places: &Places, days: u32, now_ms: i64, progress: &dyn Fn(Progress)) -> io::Result<()> {
    fs::create_dir_all(&places.cache)?;
    let mut window = Window::new(days, now_ms);
    let since_ms = window.since_ms;
    let mut store = store::Store::open(&places.cache)?;

    let seen = codex::read(&places.codex, since_ms, &mut store, progress, &mut |session| window.add(Source::Codex, session));
    window.source(Source::Codex, &seen);
    for (source, path) in [(Source::Opencode, &places.opencode), (Source::Zcode, &places.zcode)] {
        let seen = native::read(source, path, since_ms, &mut store, progress, &mut |session| window.add(source, session));
        window.source(source, &seen);
    }
    store.forget_before(now_ms - 366 * DAY_MS);

    let snapshot = Snapshot { computation_version: COMPUTATION, report: window.report() };
    write(&snapshot_path(&places.cache, days), &serde_json::to_vec(&snapshot)?)
}

fn write(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let mut file = tempfile::NamedTempFile::new_in(path.parent().unwrap_or(Path::new(".")))?;
    io::Write::write_all(&mut file, bytes)?;
    file.persist(path).map_err(|failed| failed.error)?;
    Ok(())
}
