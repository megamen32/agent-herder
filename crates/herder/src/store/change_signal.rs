//! Shared wait for SQLite-backed loops. Filesystem events are hints, not
//! receipts: only the consumer's validated SQLite read can authorize work.
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::Notify;
#[cfg(target_os = "linux")]
pub(super) mod pulse;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Topic {
    Callbacks,
    CodexCloud,
}

impl Topic {
    #[cfg(target_os = "linux")]
    fn setting_scope(self) -> &'static str {
        match self {
            Self::Callbacks => "completion-outbox-v1",
            Self::CodexCloud => "codex-cloud-v1",
        }
    }

    #[cfg(target_os = "linux")]
    pub(in crate::store) fn for_setting(scope: &str) -> Option<Self> {
        [Self::Callbacks, Self::CodexCloud]
            .into_iter()
            .find(|topic| topic.setting_scope() == scope)
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Wake {
    Full,
    Due,
    Changed(HashSet<PathBuf>),
    Roster,
}

fn deadline(now: u64, full: u64, due: Option<u64>) -> (u64, Wake) {
    match due {
        Some(due) if due < full && now < full => (due.max(now), Wake::Due),
        _ => (full.max(now), Wake::Full),
    }
}

fn matching(db: &Path, touched: &Path) -> bool {
    if db.parent() != touched.parent() {
        return false;
    }
    let Some(name) = db.file_name() else {
        return false;
    };
    if touched.file_name() == Some(name) {
        return true;
    }
    ["-wal", "-journal"].into_iter().any(|suffix| {
        let mut sidecar = name.to_os_string();
        sidecar.push(suffix);
        touched.file_name() == Some(sidecar.as_os_str())
    })
}

fn touches(_topic: Topic, db: &Path, kind: EventKind, path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    if matches!(kind, EventKind::Access(notify::event::AccessKind::Open(_))) {
        return pulse::marker(db, _topic).as_path() == path;
    }
    matches!(
        kind,
        EventKind::Create(_) | EventKind::Modify(_) | EventKind::Remove(_)
    ) && matching(db, path)
}

#[derive(Default)]
struct State {
    paths: HashSet<PathBuf>,
    dirty: HashSet<PathBuf>,
    roster: bool,
    uncertain: bool,
    // Only paths with a live directory subscription can serve cached reads.
    revisions: HashMap<PathBuf, u64>,
    revision: u64,
}

impl State {
    fn next_revision(&mut self) -> u64 {
        self.revision += 1;
        self.revision
    }

    fn settle(&mut self) -> Option<Wake> {
        if std::mem::take(&mut self.uncertain) | std::mem::take(&mut self.roster) {
            self.dirty.clear();
            let revision = self.next_revision();
            self.revisions.values_mut().for_each(|old| *old = revision);
            return Some(Wake::Roster);
        }
        if self.dirty.is_empty() {
            return None;
        }
        let dirty = std::mem::take(&mut self.dirty);
        let revision = self.next_revision();
        for path in &dirty {
            if let Some(old) = self.revisions.get_mut(path) {
                *old = revision;
            }
        }
        Some(Wake::Changed(dirty))
    }
}

pub(crate) struct Signal {
    topic: Topic,
    state: Mutex<State>,
    ready: Notify,
}

impl Signal {
    pub(crate) fn new(topic: Topic) -> Self {
        Self {
            topic,
            state: Mutex::default(),
            ready: Notify::new(),
        }
    }

    pub(crate) fn roster_changed(&self) {
        self.state.lock().unwrap_or_else(|e| e.into_inner()).roster = true;
        self.ready.notify_one();
    }

    pub(crate) fn watch(self: &Arc<Self>) -> notify::Result<RecommendedWatcher> {
        let signal = self.clone();
        notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            let mut state = signal.state.lock().unwrap_or_else(|e| e.into_inner());
            match event {
                Ok(event) if !event.need_rescan() => {
                    let State { paths, dirty, .. } = &mut *state;
                    dirty.extend(
                        paths
                            .iter()
                            .filter(|db| {
                                event
                                    .paths
                                    .iter()
                                    .any(|p| touches(signal.topic, db, event.kind, p))
                            })
                            .cloned(),
                    );
                    if dirty.is_empty() {
                        return;
                    }
                }
                _ => state.uncertain = true,
            }
            signal.ready.notify_one();
        })
    }

    /// None means consumers must read through: there is no live watch or
    /// a possible commit has not passed the WAL notification debounce yet.
    pub(crate) fn revision(&self, db: &Path) -> Option<u64> {
        let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if state.uncertain || state.roster || state.dirty.contains(db) {
            return None;
        }
        state.revisions.get(db).copied()
    }

    /// Watch the directory, not the WAL inode: SQLite may replace the WAL.
    pub(crate) fn watch_paths(
        &self,
        paths: HashSet<PathBuf>,
        directories: &mut HashSet<PathBuf>,
        mut watcher: Option<&mut RecommendedWatcher>,
    ) -> bool {
        let added = {
            let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
            let previous = std::mem::replace(&mut state.paths, paths.clone());
            paths.difference(&previous).cloned().collect::<Vec<_>>()
        };
        #[cfg(target_os = "linux")]
        for path in &added {
            if pulse::prepare(path, self.topic).is_err() {
                crate::application::log_queue::line(
                    "SQLite commit marker unavailable; using journal events and timed reconciliation",
                );
            }
        }
        #[cfg(not(target_os = "linux"))]
        let _ = added;
        let wanted: HashSet<_> = paths
            .iter()
            .filter_map(|path| path.parent())
            .map(Path::to_owned)
            .collect();
        let Some(watcher) = watcher.as_mut() else {
            self.state
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .revisions
                .clear();
            return wanted.is_empty();
        };
        directories.retain(|dir| {
            if wanted.contains(dir) {
                return true;
            }
            let _ = watcher.unwatch(dir);
            false
        });
        for dir in wanted.difference(directories).cloned().collect::<Vec<_>>() {
            if watcher.watch(&dir, RecursiveMode::NonRecursive).is_ok() {
                directories.insert(dir);
            }
        }
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        state.revisions.retain(|path, _| {
            paths.contains(path)
                && path
                    .parent()
                    .is_some_and(|parent| directories.contains(parent))
        });
        let revision = state.next_revision();
        for path in paths {
            if path
                .parent()
                .is_some_and(|parent| directories.contains(parent))
            {
                state.revisions.entry(path).or_insert(revision);
            }
        }
        wanted.is_subset(directories)
    }

    /// The caller supplies both wall-clock deadlines.
    /// The timer wins when due even under a continuous stream of writes.
    pub(crate) async fn wait(&self, now: u64, full: u64, due: Option<u64>) -> Wake {
        let (at, timer) = deadline(now, full, due);
        let sleep = tokio::time::sleep(Duration::from_millis(at - now));
        tokio::pin!(sleep);
        loop {
            let notified = self.ready.notified();
            if at == now {
                return timer;
            }
            tokio::select! {
                biased;
                _ = &mut sleep => return timer,
                _ = notified => {
                    // A WAL write notification can precede publication of the
                    // transaction to readers. Coalesce bursts before probing.
                    tokio::select! {
                        biased;
                        _ = &mut sleep => {
                            // We consumed the notification, not its payload.
                            self.ready.notify_one();
                            return timer;
                        }
                        _ = tokio::time::sleep(Duration::from_millis(50)) => {}
                    }
                    let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    if let Some(wake) = state.settle() {
                        return wake;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
