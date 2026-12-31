//! Memo for readings of local stores. A reading is reused while its files keep
//! the same stamps; a file change, an event or the rare runtime-set reconcile
//! reads again. The decision is pure; the lock and file stamps are the edge.
use crate::file_stamp::{stamp, Stamp};
use crate::workflows::autopilot::settings::{document_path, read_section};
use serde_json::Value;
use std::{
    collections::HashMap,
    fs,
    path::{Path, PathBuf},
    sync::{Mutex, PoisonError},
    time::{Duration, Instant},
};

pub struct Memo<V> {
    label: &'static str,
    state: Mutex<State<V>>,
}

struct State<V> {
    generation: u64,
    entries: HashMap<String, Entry<V>>,
    event_changes: u64,
    reconcile_changes: u64,
}

struct Entry<V> {
    stamps: Vec<Option<Stamp>>,
    generation: u64,
    probe: Option<String>,
    value: V,
    last_full: Instant,
}

impl<V> Default for Memo<V> {
    fn default() -> Self {
        Self {
            label: "",
            state: Mutex::new(State {
                generation: 0,
                entries: HashMap::new(),
                event_changes: 0,
                reconcile_changes: 0,
            }),
        }
    }
}

impl<V> Memo<V> {
    pub fn new(label: &'static str) -> Self {
        Self {
            label,
            state: Mutex::new(State {
                generation: 0,
                entries: HashMap::new(),
                event_changes: 0,
                reconcile_changes: 0,
            }),
        }
    }

    /// All entries read again on their next use.
    pub fn invalidate_all(&self) {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .generation += 1;
    }

    /// One entry read again on its next use.
    pub fn forget(&self, key: &str) {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.entries.remove(key).is_some() {
            state.event_changes += 1;
        }
    }
}

impl<V: Clone> Memo<V> {
    pub fn reconcile_changes(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reconcile_changes
    }

    pub fn event_changes(&self) -> u64 {
        self.state
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .event_changes
    }
}

/// The database file and, when present, its WAL: SQLite writes there before a
/// checkpoint reaches the main file.
pub fn sqlite_files(path: &Path) -> Vec<PathBuf> {
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    vec![path.to_owned(), PathBuf::from(wal)]
}

fn stamps(files: &[PathBuf]) -> Vec<Option<Stamp>> {
    files
        .iter()
        .map(|path| fs::metadata(path).ok().and_then(|meta| stamp(&meta)))
        .collect()
}

/// Pure: a value from the runtime settings section, in seconds. A missing or
/// out-of-range value means the default.
pub fn period_seconds(section: &Value, key: &str, default: u64, min: u64, max: u64) -> u64 {
    section
        .get(key)
        .and_then(Value::as_u64)
        .filter(|n| *n > 0)
        .map_or(default, |n| n.clamp(min, max))
}

/// Effect: the configured period of a reconcile section of the runtime
/// settings document. Re-read on each use so the owner can set it at runtime.
pub fn settings_period(section: &str, key: &str, default: u64, min: u64, max: u64) -> Duration {
    let section = document_path()
        .and_then(|path| read_section(&path, section).ok())
        .unwrap_or(Value::Null);
    Duration::from_secs(period_seconds(&section, key, default, min, max))
}

/// Whether a changed file can be cheaply reconciled by comparing its probe.
/// Periodic and event-driven refreshes always perform the complete read.
fn should_probe(same_file: bool, event: bool, due: bool) -> bool {
    !same_file && !event && !due
}

impl<V: Clone + PartialEq> Memo<V> {
    /// Read `key` through `read` only when its files changed, an event
    /// invalidated it, or `period` passed since its last full read.
    pub fn get<E>(
        &self,
        key: &str,
        files: &[PathBuf],
        period: Duration,
        now: Instant,
        read: impl FnOnce() -> Result<V, E>,
    ) -> Result<V, E> {
        self.get_with_probe(key, files, period, now, None, read)
    }

    /// Like `get`, with a cheap `probe` of the relevant data. When a file
    /// changed but the probe still has the stored value (an unrelated table
    /// was written), the full read is skipped.
    pub fn get_with_probe<E>(
        &self,
        key: &str,
        files: &[PathBuf],
        period: Duration,
        now: Instant,
        probe: Option<&dyn Fn() -> Option<String>>,
        read: impl FnOnce() -> Result<V, E>,
    ) -> Result<V, E> {
        let observed = stamps(files);
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let old = state.entries.get(key).map(|entry| {
            (
                entry.value.clone(),
                entry.stamps.clone(),
                entry.generation,
                entry.probe.clone(),
                entry.last_full,
            )
        });
        let Some((previous, before, generation, stored_probe, last_full)) = old else {
            let probe_value = probe.and_then(|probe| probe());
            let value = read()?;
            let generation = state.generation;
            state.entries.insert(
                key.to_owned(),
                Entry {
                    stamps: observed,
                    generation,
                    probe: probe_value,
                    value: value.clone(),
                    last_full: now,
                },
            );
            return Ok(value);
        };
        let same_file = before == observed;
        let event = generation != state.generation;
        let due = now.saturating_duration_since(last_full) >= period;
        if same_file && !event && !due {
            return Ok(previous);
        }
        if same_file && !event && due {
            let value = read()?;
            let changed = value != previous;
            if changed {
                state.reconcile_changes += 1;
            }
            crate::qlog!(
                "{} reconcile: missed_changes={} missed_total={} event_changes={}",
                self.label,
                usize::from(changed),
                state.reconcile_changes,
                state.event_changes
            );
            let generation = state.generation;
            state.entries.insert(
                key.to_owned(),
                Entry {
                    stamps: observed,
                    generation,
                    probe: stored_probe.or_else(|| probe.and_then(|probe| probe())),
                    value: value.clone(),
                    last_full: now,
                },
            );
            return Ok(value);
        }
        if event {
            state.event_changes += 1;
        }
        let mut probed = None;
        if should_probe(same_file, event, due)
            && let Some(probe) = probe
        {
            probed = probe();
            if probed.is_some() && probed == stored_probe {
                if let Some(entry) = state.entries.get_mut(key) {
                    entry.stamps = observed;
                }
                return Ok(previous);
            }
        }
        let probe_value = probed.or_else(|| probe.and_then(|probe| probe()));
        let value = read()?;
        let generation = state.generation;
        state.entries.insert(
            key.to_owned(),
            Entry {
                stamps: observed,
                generation,
                probe: probe_value,
                value: value.clone(),
                last_full: now,
            },
        );
        Ok(value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn probe_decision_requires_changed_file_without_event_or_due_reconcile() {
        for (same_file, event, due, expected) in [
            (false, false, false, true), (true, false, false, false),
            (false, true, false, false), (false, false, true, false),
            (true, true, true, false),
        ] {
            assert_eq!(should_probe(same_file, event, due), expected);
        }
    }

    #[test]
    fn period_uses_section_or_default_and_stays_in_range() {
        for (section, expected) in [
            (serde_json::json!({}), 1800),
            (serde_json::json!({"reconcileSeconds": 0}), 1800),
            (serde_json::json!({"reconcileSeconds": "120"}), 1800),
            (serde_json::json!({"reconcileSeconds": 1}), 60),
            (serde_json::json!({"reconcileSeconds": 600}), 600),
            (serde_json::json!({"reconcileSeconds": 999999}), 86400),
        ] {
            assert_eq!(
                period_seconds(&section, "reconcileSeconds", 1800, 60, 86400),
                expected
            );
        }
    }

    #[test]
    fn unchanged_file_is_read_once_and_a_change_reads_again() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.sqlite");
        fs::write(&path, "one").unwrap();
        let files = sqlite_files(&path);
        let memo = Memo::new("test");
        let now = Instant::now();
        let reads = std::cell::Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            Ok::<_, ()>(fs::read_to_string(&path).unwrap())
        };
        let period = Duration::from_secs(1800);
        assert_eq!(memo.get("k", &files, period, now, &read).unwrap(), "one");
        assert_eq!(memo.get("k", &files, period, now, &read).unwrap(), "one");
        assert_eq!(reads.get(), 1);
        fs::write(&path, "three").unwrap();
        assert_eq!(memo.get("k", &files, period, now, &read).unwrap(), "three");
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn an_event_reads_again_without_a_file_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.sqlite");
        fs::write(&path, "one").unwrap();
        let files = sqlite_files(&path);
        let memo = Memo::new("test");
        let now = Instant::now();
        let reads = std::cell::Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            Ok::<_, ()>(reads.get())
        };
        let period = Duration::from_secs(1800);
        assert_eq!(memo.get("k", &files, period, now, &read).unwrap(), 1);
        memo.invalidate_all();
        assert_eq!(memo.get("k", &files, period, now, &read).unwrap(), 2);
        assert_eq!(memo.event_changes(), 1);
    }

    #[test]
    fn the_rare_reconcile_reads_without_a_file_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.sqlite");
        fs::write(&path, "one").unwrap();
        let files = sqlite_files(&path);
        let memo = Memo::new("test");
        let now = Instant::now();
        let period = Duration::from_secs(60);
        let reads = std::cell::Cell::new(0);
        let read = || {
            reads.set(reads.get() + 1);
            Ok::<_, ()>(reads.get())
        };
        assert_eq!(memo.get("k", &files, period, now, &read).unwrap(), 1);
        assert_eq!(memo.get("k", &files, period, now, &read).unwrap(), 1);
        assert_eq!(
            memo.get("k", &files, period, now + period, &read).unwrap(),
            2
        );
        assert_eq!(memo.reconcile_changes(), 1);
        assert_eq!(reads.get(), 2);
    }

    #[test]
    fn busy_wal_does_not_hide_a_reconcile_only_change() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.sqlite");
        let files = sqlite_files(&path);
        let memo = Memo::new("test");
        let now = Instant::now();
        let period = Duration::from_secs(60);
        let reads = std::cell::Cell::new(0);
        let value = std::cell::Cell::new(1);
        let probe = || Some("same".to_owned());
        let read = || {
            reads.set(reads.get() + 1);
            Ok::<_, ()>(value.get())
        };
        let get = |at| memo.get_with_probe("k", &files, period, at, Some(&probe), &read).unwrap();
        assert_eq!(get(now), 1);
        value.set(2);
        for seconds in 1..60 {
            fs::write(&files[1], vec![0; seconds]).unwrap();
            assert_eq!(get(now + Duration::from_secs(seconds as u64)), 1);
        }
        assert_eq!(reads.get(), 1);
        fs::write(&files[1], vec![0; 60]).unwrap();
        assert_eq!(get(now + period), 2);
        assert_eq!(reads.get(), 2);
        assert_eq!(memo.reconcile_changes(), 1);
    }

    #[test]
    fn a_matching_probe_skips_the_full_read_after_an_unrelated_write() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("store.sqlite");
        fs::write(&path, "one").unwrap();
        let files = sqlite_files(&path);
        let memo = Memo::new("test");
        let now = Instant::now();
        let period = Duration::from_secs(1800);
        let reads = std::cell::Cell::new(0);
        let probed = std::cell::Cell::new("same");
        let probe = || Some(probed.get().to_owned());
        let read = || {
            reads.set(reads.get() + 1);
            Ok::<_, ()>(reads.get())
        };
        assert_eq!(
            memo.get_with_probe("k", &files, period, now, Some(&probe), &read)
                .unwrap(),
            1
        );
        fs::write(&path, "unrelated write").unwrap();
        assert_eq!(
            memo.get_with_probe("k", &files, period, now, Some(&probe), &read)
                .unwrap(),
            1
        );
        assert_eq!(reads.get(), 1);
        probed.set("changed");
        fs::write(&path, "another unrelated write").unwrap();
        assert_eq!(
            memo.get_with_probe("k", &files, period, now, Some(&probe), &read)
                .unwrap(),
            2
        );
        assert_eq!(reads.get(), 2);
    }
}
