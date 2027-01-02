//! Shared wait for SQLite-backed loops. Filesystem events are hints, not
//! receipts: only the consumer's validated SQLite read can authorize work.
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};
use std::{
    collections::HashSet,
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

fn touches(_topic: Option<Topic>, db: &Path, kind: EventKind, path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    if matches!(kind, EventKind::Access(notify::event::AccessKind::Open(_))) {
        return _topic.is_some_and(|topic| pulse::marker(db, topic).as_path() == path);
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
}

pub(crate) struct Signal {
    topic: Option<Topic>,
    state: Mutex<State>,
    ready: Notify,
}

impl Signal {
    pub(crate) fn new(topic: Topic) -> Self {
        Self {
            topic: Some(topic),
            ..Self::journal_only()
        }
    }

    /// Use generic journal hints when work depends on several different stores
    /// or write paths rather than a single queue's commit marker.
    pub(crate) fn journal_only() -> Self {
        Self {
            topic: None,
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
            if self
                .topic
                .is_some_and(|topic| pulse::prepare(path, topic).is_err())
            {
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
        wanted.is_subset(directories)
    }

    /// Wait without consuming readiness, so another owner or the periodic
    /// coordinator tick can cancel this wait without losing a store hint.
    pub(crate) async fn wait_for_change(&self) {
        loop {
            let notified = self.ready.notified();
            let changed = {
                let state = self.state.lock().unwrap_or_else(|e| e.into_inner());
                state.uncertain || state.roster || !state.dirty.is_empty()
            };
            if changed {
                // Inotify can report the WAL write before readers see the commit.
                tokio::time::sleep(Duration::from_millis(50)).await;
                return;
            }
            notified.await;
        }
    }

    /// Consume the coalesced hints without touching SQLite. For a consumer
    /// already dispatched by a shared coordinator rather than its own waiter.
    pub(crate) fn take_changes(&self) -> Option<Wake> {
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        if std::mem::take(&mut state.uncertain) | std::mem::take(&mut state.roster) {
            state.dirty.clear();
            Some(Wake::Roster)
        } else if !state.dirty.is_empty() {
            Some(Wake::Changed(std::mem::take(&mut state.dirty)))
        } else {
            None
        }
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
                    if let Some(wake) = self.take_changes() {
                        return wake;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests;
