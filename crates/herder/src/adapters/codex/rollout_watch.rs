//! Native watcher for persisted CLI/app-server rollouts, including other Codex processes.
use notify::{
    Config, Event, EventKind, RecommendedWatcher, RecursiveMode, Watcher,
    event::{AccessKind, AccessMode, ModifyKind},
};
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::Notify;

const SECTION: &str = "codexRollouts";
pub(crate) const DEFAULT_PERIOD: Duration = Duration::from_secs(1800);

fn period(section: &serde_json::Value) -> Duration {
    section["reconcileSeconds"]
        .as_u64()
        .filter(|n| *n > 0)
        .map_or(DEFAULT_PERIOD, |n| Duration::from_secs(n.clamp(60, 86400)))
}

pub(crate) fn reconcile_period() -> Duration {
    use crate::workflows::autopilot::settings::{document_path, read_section};
    let section = document_path().and_then(|path| match read_section(&path, SECTION) {
        Ok(section) => Some(section),
        Err(_) => {
            crate::qlog!("codex rollout settings unreadable; using the default reconcile period");
            None
        }
    });
    period(&section.unwrap_or_default())
}

fn profile(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with(".codex"))
}

fn rollout(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "jsonl")
        && path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with("rollout-"))
}

// Relative to the user's home. Reject paths outside the watched trees before opening them.
fn route(home: &Path, path: &Path, topology: bool) -> bool {
    let Ok(relative) = path.strip_prefix(home) else {
        return false;
    };
    let parts: Vec<_> = relative.components().collect();
    if !parts
        .iter()
        .all(|p| matches!(p, std::path::Component::Normal(_)))
    {
        return false;
    }
    match parts.as_slice() {
        [first] => topology && profile(Path::new(first.as_os_str())),
        [first, second, tail @ ..]
            if profile(Path::new(first.as_os_str())) && second.as_os_str() == "sessions" =>
        {
            topology || (!tail.is_empty() && rollout(path))
        }
        _ => false,
    }
}

fn notification(home: &Path, event: Event) -> (bool, Vec<PathBuf>) {
    if event.need_rescan() {
        return (true, vec![]);
    }
    let topology = matches!(
        event.kind,
        EventKind::Create(_) | EventKind::Remove(_) | EventKind::Modify(ModifyKind::Name(_))
    );
    let change = matches!(
        event.kind,
        EventKind::Modify(ModifyKind::Data(_) | ModifyKind::Any)
            | EventKind::Access(AccessKind::Close(AccessMode::Write))
    );
    (
        false,
        event
            .paths
            .into_iter()
            .filter(|p| (topology || change) && route(home, p, topology))
            .collect(),
    )
}

fn directory(path: &Path) -> bool {
    path.symlink_metadata().is_ok_and(|m| m.is_dir())
}

fn profiles(home: &Path) -> impl Iterator<Item = PathBuf> + use<> {
    fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .map(|e| e.path())
        .filter(|p| profile(p) && directory(p))
}

/// Caller passes an already checked root (no symlink).
fn walk(dir: &Path, out: &mut BTreeSet<PathBuf>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        let path = entry.path();
        if let Ok(ty) = entry.file_type() {
            if ty.is_dir() {
                walk(&path, out);
            } else if ty.is_file() && rollout(&path) {
                out.insert(path);
            }
        }
    }
}

pub(crate) fn list(home: &Path) -> BTreeSet<PathBuf> {
    let mut out = BTreeSet::new();
    for dir in profiles(home)
        .map(|p| p.join("sessions"))
        .filter(|p| directory(p))
    {
        walk(&dir, &mut out);
    }
    out
}

#[derive(Default)]
struct Pending {
    lost: bool,
    paths: BTreeSet<PathBuf>,
}

pub(crate) struct RolloutWatch {
    home: PathBuf,
    pending: Arc<Mutex<Pending>>,
    pub(crate) wake: Arc<Notify>,
    watcher: Option<RecommendedWatcher>,
}

impl RolloutWatch {
    pub(crate) fn new(home: PathBuf) -> Self {
        let mut this = Self {
            home,
            pending: Arc::default(),
            wake: Arc::default(),
            watcher: None,
        };
        this.arm();
        this
    }

    /// Re-arm at the backstop as inotify can lose a watch when its root is replaced.
    /// Both generations send to the same queue during the swap.
    pub(crate) fn arm(&mut self) {
        let (home, pending, wake) = (self.home.clone(), self.pending.clone(), self.wake.clone());
        let watcher = RecommendedWatcher::new(
            move |result: notify::Result<Event>| {
                let (lost, paths) =
                    result.map_or((true, vec![]), |event| notification(&home, event));
                if lost || !paths.is_empty() {
                    let mut queue = pending.lock().unwrap_or_else(|e| e.into_inner());
                    // Bound memory if a consumer is paused. The next backstop catches dropped paths.
                    queue.lost |= lost;
                    for path in paths {
                        if queue.paths.len() >= 32768 {
                            queue.lost = true;
                            break;
                        }
                        queue.paths.insert(path);
                    }
                    wake.notify_one();
                }
            },
            Config::default().with_follow_symlinks(false),
        );
        match watcher {
            Ok(mut watcher) => {
                watch(&mut watcher, &self.home, RecursiveMode::NonRecursive);
                for profile in profiles(&self.home) {
                    watch(&mut watcher, &profile, RecursiveMode::NonRecursive);
                    watch_sessions(&mut watcher, &profile.join("sessions"));
                }
                self.watcher = Some(watcher);
            }
            Err(_) => crate::qlog!("codex rollout watch unavailable; using scheduled reconcile"),
        }
    }

    /// Returns exact files plus the contents of any newly appeared subtree.
    /// `roots` includes deleted paths so a catalog consumer can evict descendants.
    pub(crate) fn changes(&mut self) -> (BTreeSet<PathBuf>, BTreeSet<PathBuf>) {
        let pending = std::mem::take(&mut *self.pending.lock().unwrap_or_else(|e| e.into_inner()));
        if pending.lost {
            crate::qlog!(
                "codex rollout watch lost events; using scheduled reconcile for missed paths"
            );
        }
        let mut files = BTreeSet::new();
        for path in &pending.paths {
            // Validate ancestors as well: a watched subtree could have been replaced by a link.
            if path
                .ancestors()
                .skip(1)
                .take_while(|p| *p != self.home.as_path())
                .any(|p| !directory(p))
            {
                continue;
            }
            if directory(path) {
                let is_profile = path.parent() == Some(self.home.as_path());
                if is_profile && let Some(watcher) = &mut self.watcher {
                    watch(watcher, path, RecursiveMode::NonRecursive);
                }
                let dir = if is_profile {
                    path.join("sessions")
                } else {
                    path.clone()
                };
                if directory(&dir) {
                    if path.parent().and_then(Path::parent) == Some(self.home.as_path())
                        || is_profile
                    {
                        if let Some(watcher) = &mut self.watcher {
                            watch_sessions(watcher, &dir);
                        }
                    }
                    walk(&dir, &mut files);
                }
            } else if rollout(path) && path.symlink_metadata().is_ok_and(|m| m.is_file()) {
                files.insert(path.clone());
            }
        }
        (pending.paths, files)
    }
}

fn watch(watcher: &mut RecommendedWatcher, path: &Path, mode: RecursiveMode) {
    if watcher.watch(path, mode).is_err() {
        crate::qlog!("codex rollout watch incomplete; using scheduled reconcile for missed paths");
    }
}

fn watch_sessions(watcher: &mut RecommendedWatcher, sessions: &Path) {
    if directory(sessions) {
        watch(watcher, sessions, RecursiveMode::Recursive);
    }
}

const SETTINGS_REFRESH: Duration = Duration::from_secs(120);

#[derive(Clone, Copy)]
struct CatalogSchedule {
    last: Instant,
    next_settings: Instant,
    interval: Duration,
}

#[derive(Debug, PartialEq, Eq)]
enum CatalogAction {
    ReadSettings,
    Reconcile,
    ApplyEvents,
}

impl CatalogSchedule {
    fn new(now: Instant, interval: Duration) -> Self {
        Self {
            last: now,
            next_settings: now + SETTINGS_REFRESH,
            interval,
        }
    }

    fn plan(mut self, now: Instant, setting: Option<Duration>) -> (Self, CatalogAction) {
        if let Some(interval) = setting {
            self.interval = interval;
            self.next_settings = now + SETTINGS_REFRESH;
        } else if now >= self.next_settings {
            return (self, CatalogAction::ReadSettings);
        }

        let action = if now >= self.last + self.interval {
            CatalogAction::Reconcile
        } else {
            CatalogAction::ApplyEvents
        };
        (self, action)
    }

    fn reconciled(mut self, finished: Instant) -> Self {
        self.last = finished;
        self
    }
}

/// For request-time consumers: no directory walk on cache hits except for
/// a subtree that appeared in an event. File metadata and content remain live.
pub(crate) struct Catalog {
    watch: RolloutWatch,
    schedule: CatalogSchedule,
    files: BTreeSet<PathBuf>,
}

impl Catalog {
    pub(crate) fn new(home: &Path) -> Self {
        let watch = RolloutWatch::new(home.to_owned());
        let files = list(home);
        Self {
            watch,
            schedule: CatalogSchedule::new(Instant::now(), reconcile_period()),
            files,
        }
    }

    pub(crate) fn snapshot(&mut self, home: &Path) -> &BTreeSet<PathBuf> {
        if self.watch.home != home {
            *self = Self::new(home);
        }
        let now = Instant::now();
        let mut setting = None;
        loop {
            let (schedule, action) = self.schedule.plan(now, setting.take());
            self.schedule = schedule;
            match action {
                CatalogAction::ReadSettings => setting = Some(reconcile_period()),
                CatalogAction::Reconcile => {
                    self.watch.arm();
                    self.files = list(home);
                    self.schedule = self.schedule.reconciled(Instant::now());
                    break;
                }
                CatalogAction::ApplyEvents => break,
            }
        }
        let (roots, changes) = self.watch.changes();
        if !roots.is_empty() {
            self.files
                .retain(|file| !file.ancestors().any(|parent| roots.contains(parent)));
        }
        self.files.extend(changes);
        &self.files
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use notify::event::{CreateKind, DataChange, Flag};

    #[test]
    fn only_relevant_writes_and_topology_changes_wake_the_reader() {
        let home = Path::new("/owner");
        let file = home.join(".codex/sessions/2026/12/31/rollout-a.jsonl");
        let dir = home.join(".codex-alt/sessions");
        for (kind, path, count) in [
            (EventKind::Access(AccessKind::Any), file.clone(), 0),
            (
                EventKind::Modify(ModifyKind::Data(DataChange::Any)),
                file,
                1,
            ),
            (EventKind::Create(CreateKind::Folder), dir, 1),
            (
                EventKind::Create(CreateKind::Folder),
                home.join(".codex/tmp"),
                0,
            ),
            (
                EventKind::Create(CreateKind::File),
                home.join(".codex/sessions/../config.toml"),
                0,
            ),
            (
                EventKind::Create(CreateKind::File),
                PathBuf::from("/other/.codex/sessions/rollout-a.jsonl"),
                0,
            ),
        ] {
            let (lost, paths) = notification(home, Event::new(kind).add_path(path));
            assert_eq!((lost, paths.len()), (false, count));
        }
        assert!(notification(home, Event::new(EventKind::Other).set_flag(Flag::Rescan)).0);
    }

    #[test]
    fn catalog_schedule_applies_live_settings_before_choosing_reconcile() {
        use CatalogAction::{ApplyEvents, ReadSettings, Reconcile};

        let start = Instant::now();
        let refresh_at = start + SETTINGS_REFRESH;
        for (initial, updated, expected) in [
            (DEFAULT_PERIOD, Duration::from_secs(60), Reconcile),
            (Duration::from_secs(120), DEFAULT_PERIOD, ApplyEvents),
        ] {
            let schedule = CatalogSchedule::new(start, initial);
            assert_eq!(
                schedule.plan(refresh_at - Duration::from_secs(1), None).1,
                ApplyEvents
            );
            let (schedule, action) = schedule.plan(refresh_at, None);
            assert_eq!(action, ReadSettings);
            let (schedule, action) = schedule.plan(refresh_at, Some(updated));
            assert_eq!(action, expected);
            assert_eq!(schedule.next_settings, refresh_at + SETTINGS_REFRESH);
            assert_eq!(schedule.plan(refresh_at, None).1, expected);
        }
    }

    #[test]
    fn catalog_schedule_measures_the_interval_from_reconcile_completion() {
        use CatalogAction::{ApplyEvents, ReadSettings, Reconcile};

        let start = Instant::now();
        let interval = Duration::from_secs(60);
        let due = start + interval;
        let finished = due + Duration::from_secs(15);
        let schedule = CatalogSchedule::new(start, interval);
        assert_eq!(schedule.plan(due, None).1, Reconcile);
        let schedule = schedule.reconciled(finished);
        assert_eq!(
            schedule
                .plan(due + interval - Duration::from_secs(1), None)
                .1,
            ApplyEvents
        );
        assert_eq!(schedule.plan(due + interval, None).1, ReadSettings);
        assert_eq!(schedule.plan(due + interval, Some(interval)).1, ApplyEvents);
        assert_eq!(
            schedule.plan(finished + interval, Some(interval)).1,
            Reconcile
        );
    }

    #[test]
    fn reconcile_period_is_configurable_and_bounded() {
        use serde_json::json;
        for (value, seconds) in [
            (json!(null), 1800),
            (json!("bad"), 1800),
            (json!(0), 1800),
            (json!(1), 60),
            (json!(600), 600),
            (json!(999999), 86400),
        ] {
            assert_eq!(
                period(&json!({"reconcileSeconds": value})),
                Duration::from_secs(seconds)
            );
        }
    }
}
