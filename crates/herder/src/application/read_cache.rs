//! Memo for readings of local stores. A reading is reused while its files keep
//! the same stamps; a file change, an event or the rare runtime-set reconcile
//! reads again. The decision is pure; the lock and file stamps are the edge.
use crate::file_stamp::{Stamp, stamp};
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
    capacity: Option<std::num::NonZeroUsize>,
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
            capacity: None,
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
            capacity: None,
            state: Mutex::new(State {
                generation: 0,
                entries: HashMap::new(),
                event_changes: 0,
                reconcile_changes: 0,
            }),
        }
    }

    pub fn bounded(label: &'static str, capacity: std::num::NonZeroUsize) -> Self {
        Self {
            capacity: Some(capacity),
            ..Self::new(label)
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Refresh {
    Cached,
    Initial,
    Event,
    File,
    Deadline { same_file: bool },
}

fn refresh(same_file: bool, event: bool, due: bool) -> Refresh {
    match (same_file, event, due) {
        (_, true, _) => Refresh::Event,
        (_, false, true) => Refresh::Deadline { same_file },
        (false, false, false) => Refresh::File,
        (true, false, false) => Refresh::Cached,
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadAction {
    Reuse,
    Read,
    Reconcile { had_signal: bool },
}

fn after_probe(refresh: Refresh, stored: Option<&str>, current: Option<&str>) -> ReadAction {
    let matching = current.is_some() && current == stored;
    match refresh {
        Refresh::Cached => ReadAction::Reuse,
        Refresh::File if matching => ReadAction::Reuse,
        Refresh::Deadline { same_file } => ReadAction::Reconcile {
            had_signal: !same_file && !matching,
        },
        _ => ReadAction::Read,
    }
}

fn eviction_key<'a, V>(
    entries: &'a HashMap<String, Entry<V>>,
    key: &str,
    capacity: Option<std::num::NonZeroUsize>,
) -> Option<&'a str> {
    let capacity = capacity?;
    if entries.len() < capacity.get() || entries.contains_key(key) {
        return None;
    }
    entries
        .iter()
        .min_by_key(|(key, entry)| (entry.last_full, *key))
        .map(|(key, _)| key.as_str())
}

impl<V: Clone + PartialEq> Memo<V> {
    /// Read \`key\` through \`read\` only when its files changed, an event
    /// invalidated it, or \`period\` passed since its last full read.
    pub fn get<E>(
        &self,
        key: &str,
        files: &[PathBuf],
        period: Duration,
        now: Instant,
        read: impl FnOnce() -> Result<V, E>,
    ) -> Result<V, E> {
        self.get_with_probe(
            key,
            files,
            period,
            now,
            || Ok(()),
            (|_: &()| None, |_: &()| read()),
        )
    }

    /// The cheap probe and full read use the same source. For SQLite, open a
    /// read transaction here so the probe can never describe a different
    /// snapshot than the cached value.
    pub fn get_with_probe<E, S>(
        &self,
        key: &str,
        files: &[PathBuf],
        period: Duration,
        now: Instant,
        open: impl FnOnce() -> Result<S, E>,
        (probe, read): (
            impl FnOnce(&S) -> Option<String>,
            impl FnOnce(&S) -> Result<V, E>,
        ),
    ) -> Result<V, E> {
        let mut state = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let observed = stamps(files);
        let old = state.entries.get(key);
        let reason = old.map_or(Refresh::Initial, |entry| {
            refresh(
                entry.stamps == observed,
                entry.generation != state.generation,
                now.saturating_duration_since(entry.last_full) >= period,
            )
        });
        if reason == Refresh::Cached {
            return Ok(old.expect("cached entry").value.clone());
        }
        let source = open()?;
        let probed = probe(&source);
        let action = after_probe(
            reason,
            old.and_then(|entry| entry.probe.as_deref()),
            probed.as_deref(),
        );
        if action == ReadAction::Reuse {
            let entry = state.entries.get_mut(key).expect("probed entry");
            entry.stamps = observed;
            return Ok(entry.value.clone());
        }
        let value = read(&source)?;
        drop(source);
        if let ReadAction::Reconcile { had_signal } = action {
            let changed = old.is_some_and(|entry| entry.value != value);
            let missed = changed && !had_signal;
            state.reconcile_changes += u64::from(missed);
            crate::qlog!(
                "{} reconcile: missed_changes={} missed_total={} event_changes={} had_signal={} changed={}",
                self.label,
                usize::from(missed),
                state.reconcile_changes,
                state.event_changes,
                had_signal,
                changed
            );
        }
        if reason == Refresh::Event {
            state.event_changes += 1;
        }
        if let Some(oldest) = eviction_key(&state.entries, key, self.capacity).map(str::to_owned) {
            state.entries.remove(&oldest);
        }
        let generation = state.generation;
        state.entries.insert(
            key.to_owned(),
            Entry {
                stamps: observed,
                generation,
                probe: probed,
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
    fn sqlite_files_include_wal_without_io() {
        assert_eq!(
            sqlite_files(Path::new("/tmp/store.sqlite")),
            vec![
                PathBuf::from("/tmp/store.sqlite"),
                PathBuf::from("/tmp/store.sqlite-wal"),
            ]
        );
    }

    #[test]
    fn refresh_decision_covers_file_event_and_deadline() {
        for (same_file, event, due, expected) in [
            (true, false, false, Refresh::Cached),
            (false, false, false, Refresh::File),
            (true, true, false, Refresh::Event),
            (false, true, false, Refresh::Event),
            (true, false, true, Refresh::Deadline { same_file: true }),
            (false, false, true, Refresh::Deadline { same_file: false }),
            (true, true, true, Refresh::Event),
            (false, true, true, Refresh::Event),
        ] {
            assert_eq!(refresh(same_file, event, due), expected);
        }
    }

    #[test]
    fn probe_decision_preserves_attribution_and_only_skips_pre_deadline_reads() {
        let same = Some("same");
        let changed = Some("changed");
        let quiet = Refresh::Deadline { same_file: true };
        let busy = Refresh::Deadline { same_file: false };
        let missed = ReadAction::Reconcile { had_signal: false };
        let signalled = ReadAction::Reconcile { had_signal: true };
        for (reason, previous, current, expected) in [
            (Refresh::Cached, None, None, ReadAction::Reuse),
            (Refresh::Initial, None, None, ReadAction::Read),
            (Refresh::Event, same, same, ReadAction::Read),
            (Refresh::File, same, same, ReadAction::Reuse),
            (Refresh::File, same, changed, ReadAction::Read),
            (Refresh::File, None, None, ReadAction::Read),
            (quiet, same, changed, missed),
            (busy, same, same, missed),
            (busy, same, changed, signalled),
            (busy, None, None, signalled),
        ] {
            assert_eq!(after_probe(reason, previous, current), expected);
        }
    }

    #[test]
    fn bounded_cache_evicts_only_for_a_new_key_when_full() {
        let now = Instant::now();
        let entry = |last_full| Entry {
            stamps: vec![],
            generation: 0,
            probe: None,
            value: (),
            last_full,
        };
        let entries = HashMap::from([
            ("older".to_owned(), entry(now)),
            ("newer".to_owned(), entry(now + Duration::from_secs(1))),
        ]);
        assert_eq!(eviction_key(&entries, "incoming", None), None);
        assert_eq!(
            eviction_key(&entries, "incoming", std::num::NonZeroUsize::new(3)),
            None
        );
        assert_eq!(
            eviction_key(&entries, "newer", std::num::NonZeroUsize::new(2)),
            None
        );
        assert_eq!(
            eviction_key(&entries, "incoming", std::num::NonZeroUsize::new(2)),
            Some("older")
        );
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
        let probe = |_: &()| Some("same".to_owned());
        let read = |_: &()| {
            reads.set(reads.get() + 1);
            Ok::<_, ()>(value.get())
        };
        let get = |at| {
            memo.get_with_probe("k", &files, period, at, || Ok(()), (&probe, &read))
                .unwrap()
        };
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
        let probe = |_: &()| Some(probed.get().to_owned());
        let read = |_: &()| {
            reads.set(reads.get() + 1);
            Ok::<_, ()>(reads.get())
        };
        assert_eq!(
            memo.get_with_probe("k", &files, period, now, || Ok(()), (&probe, &read))
                .unwrap(),
            1
        );
        fs::write(&path, "unrelated write").unwrap();
        assert_eq!(
            memo.get_with_probe("k", &files, period, now, || Ok(()), (&probe, &read))
                .unwrap(),
            1
        );
        assert_eq!(reads.get(), 1);
        probed.set("changed");
        fs::write(&path, "another unrelated write").unwrap();
        assert_eq!(
            memo.get_with_probe("k", &files, period, now, || Ok(()), (&probe, &read))
                .unwrap(),
            2
        );
        assert_eq!(reads.get(), 2);
    }
}
