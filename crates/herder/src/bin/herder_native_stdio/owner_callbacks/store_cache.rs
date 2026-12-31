//! Advisory per-owner SQLite snapshots. Fresh grant checks and native status
//! observations stay on their original paths; neither is cached here.
use super::{evidence::Evidence, tracked_children, BoundOwner, TrackedChild};
use herder::store::change_signal::Signal;
use serde_json::Value;
use std::{
    borrow::Borrow,
    collections::HashMap,
    hash::Hash,
    path::Path,
    sync::{Arc, Mutex, OnceLock, Weak},
    time::{Duration, Instant},
};

type Result<T> = std::result::Result<T, &'static str>;

struct Watch {
    signal: Weak<Signal>,
    interval: Duration,
}

struct Entry<T> {
    revision: u64,
    expires: Instant,
    value: T,
}

impl<T> Entry<T> {
    fn fresh(&self, revision: u64, now: Instant) -> bool {
        self.revision == revision && now < self.expires
    }
}

struct Cache<K, T, const LIMIT: usize>(Mutex<HashMap<K, Entry<T>>>);

impl<K, T, const LIMIT: usize> Default for Cache<K, T, LIMIT> {
    fn default() -> Self {
        Self(Mutex::default())
    }
}

impl<K: Clone + Eq + Hash, T: Clone, const LIMIT: usize> Cache<K, T, LIMIT> {
    fn read<Q: Eq + Hash + ToOwned<Owned = K> + ?Sized>(
        &self,
        key: &Q,
        stamp: impl Fn() -> Option<(u64, Duration)>,
        at: Instant,
        force: bool,
        load: impl FnOnce() -> Result<(T, bool)>,
    ) -> Result<T>
    where
        K: Borrow<Q>,
    {
        let Some((revision, interval)) = stamp() else {
            // Startup, a failed watcher, or a commit still being published.
            return load().map(|(value, _)| value);
        };
        if !force
            && let Ok(entries) = self.0.lock()
            && let Some(entry) = entries.get(key)
            && entry.fresh(revision, at)
        {
            return Ok(entry.value.clone());
        }
        let (value, complete) = load()?;
        if complete
            && let Ok(mut entries) = self.0.lock()
            && stamp() == Some((revision, interval))
        {
            if entries.len() >= LIMIT
                && !entries.contains_key(key)
                && let Some((oldest, _)) = entries.iter().min_by_key(|(_, entry)| entry.expires)
            {
                let oldest = K::clone(oldest);
                entries.remove::<K>(&oldest);
            }
            entries.insert(
                key.to_owned(),
                Entry {
                    revision,
                    expires: at + interval,
                    value: value.clone(),
                },
            );
        }
        Ok(value)
    }
}

pub(super) struct ScanSnapshot {
    pub(super) children: Vec<TrackedChild>,
    pub(super) evidence: Evidence,
}

#[derive(Default)]
pub(in super::super) struct CallbackCache {
    watch: OnceLock<Watch>,
    discovery: Cache<(), Arc<ScanSnapshot>, 1>,
    status: Cache<String, Vec<Value>, 128>,
}

impl CallbackCache {
    pub(in super::super) fn attach(&self, signal: &Arc<Signal>, interval: Duration) {
        let _ = self.watch.set(Watch {
            signal: Arc::downgrade(signal),
            interval,
        });
    }

    fn stamp(&self, db: &Path) -> Option<(u64, Duration)> {
        let watch = self.watch.get()?;
        let revision = watch.signal.upgrade()?.revision(db)?;
        Some((revision, watch.interval))
    }

    pub(super) fn scan(&self, owner: &BoundOwner, full: bool) -> Result<Arc<ScanSnapshot>> {
        self.discovery.read(
            &(),
            || self.stamp(&owner.policy.db),
            Instant::now(),
            full,
            || {
                let children = tracked_children(owner)?;
                let evidence = Evidence::load(owner, &children);
                let complete = evidence.is_ok();
                // Keep the existing best-effort scan, but do not cache partial evidence.
                Ok((
                    Arc::new(ScanSnapshot {
                        children,
                        evidence: evidence.unwrap_or_default(),
                    }),
                    complete,
                ))
            },
        )
    }

    pub(in super::super) fn receipts(
        &self,
        db: &Path,
        child: &str,
        load: impl FnOnce() -> Result<Vec<Value>>,
    ) -> Result<Vec<Value>> {
        self.status.read(
            child,
            || self.stamp(db),
            Instant::now(),
            false,
            || load().map(|rows| (rows, true)),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_same_revision_before_the_backstop_is_fresh() {
        let at = Instant::now();
        let entry = Entry {
            revision: 1,
            expires: at + Duration::from_secs(5),
            value: (),
        };
        assert!(entry.fresh(1, at));
        assert!(!entry.fresh(2, at));
        assert!(!entry.fresh(1, entry.expires));
    }

    #[test]
    fn idle_reads_are_reused_but_changes_full_passes_and_expiry_read_again() {
        let cache = Cache::<String, &str, 3>::default();
        let at = Instant::now();
        let interval = Duration::from_secs(5);
        let read = |key: &str, revision, at, full, value| {
            cache.read(
                key,
                || Some((revision, interval)),
                at,
                full,
                || Ok((value, true)),
            )
        };
        assert_eq!(read("a", 1, at, false, "queued"), Ok("queued"));
        assert_eq!(read("a", 1, at, false, "not read"), Ok("queued"));
        assert_eq!(read("b", 1, at, false, "other child"), Ok("other child"));
        assert_eq!(read("a", 2, at, false, "acked"), Ok("acked"));
        assert_eq!(read("a", 2, at, true, "full"), Ok("full"));
        assert_eq!(read("a", 2, at + interval, false, "expired"), Ok("expired"));
    }

    #[test]
    fn a_commit_during_a_load_cannot_publish_the_old_snapshot_as_current() {
        let cache = Cache::<(), &str, 1>::default();
        let at = Instant::now();
        let interval = Duration::from_secs(5);
        let revision = std::cell::Cell::new(1);
        let stamp = || Some((revision.get(), interval));
        let read = cache.read(&(), stamp, at, false, || {
            revision.set(2);
            Ok(("old", true))
        });
        assert_eq!(read, Ok("old"));
        assert_eq!(
            cache.read(&(), stamp, at, false, || Ok(("new", true))),
            Ok("new")
        );
    }

    #[test]
    fn before_watch_registration_receipts_always_read_through_and_report_errors() {
        let cache = CallbackCache::default();
        let db = Path::new("/test/state.db");
        let read = |result| cache.receipts(db, "child", || result);
        assert_eq!(
            read(Ok(vec![Value::from("queued")])),
            Ok(vec![Value::from("queued")])
        );
        assert_eq!(read(Err("scope_unavailable")), Err("scope_unavailable"));
    }
}
