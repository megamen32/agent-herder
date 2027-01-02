//! Which transcripts a search reads before it answers.
use super::types::{REFRESH_LIMIT, REFRESH_TIME};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
    time::{Duration, Instant},
};

/// The first is always read, or a slow account would never get into the index.
fn may_refresh(tried: usize, spent: Duration) -> bool {
    tried == 0 || (tried < REFRESH_LIMIT && spent < REFRESH_TIME)
}

/// The newest come first. A search cut short by a slow account leaves the rest
/// to the next one, so repeated searches reach every session.
fn next_start(start: usize, tried: usize, len: usize) -> usize {
    if tried >= len.min(REFRESH_LIMIT) { 0 } else { (start + tried) % len }
}

type Key = (PathBuf, String);
static STARTS: LazyLock<Mutex<HashMap<Key, usize>>> = LazyLock::new(Mutex::default);

/// Positions to refresh now, out of `len`.
pub(super) struct RefreshTurn {
    key: Key,
    start: usize,
    tried: usize,
    len: usize,
    clock: Instant,
}

impl RefreshTurn {
    pub(super) fn new(store: &Path, instance: &str, len: usize) -> Self {
        let key = (store.to_owned(), instance.to_owned());
        let start = STARTS.lock().unwrap_or_else(|e| e.into_inner()).get(&key).copied().unwrap_or(0);
        Self { key, start: if start < len { start } else { 0 }, tried: 0, len, clock: Instant::now() }
    }
}

impl Iterator for RefreshTurn {
    type Item = usize;

    fn next(&mut self) -> Option<usize> {
        if self.tried < self.len && may_refresh(self.tried, self.clock.elapsed()) {
            self.tried += 1;
            return Some((self.start + self.tried - 1) % self.len);
        }
        None
    }
}

impl Drop for RefreshTurn {
    fn drop(&mut self) {
        let next = next_start(self.start, self.tried, self.len);
        STARTS.lock().unwrap_or_else(|e| e.into_inner()).insert(self.key.clone(), next);
    }
}

#[test]
fn a_search_reads_transcripts_only_while_there_is_time() {
    assert!(may_refresh(0, REFRESH_TIME) && may_refresh(REFRESH_LIMIT - 1, Duration::ZERO));
    assert!(!may_refresh(1, REFRESH_TIME) && !may_refresh(REFRESH_LIMIT, Duration::ZERO));
}

#[test]
fn a_search_cut_short_hands_the_rest_to_the_next() {
    assert_eq!(next_start(0, 1, 3), 1);
    assert_eq!(next_start(2, 1, 3), 0, "it goes round");
    assert_eq!(next_start(5, REFRESH_LIMIT, 100), 0, "a quick account keeps to its newest");
    assert_eq!(next_start(0, 2, 2), 0);
    assert_eq!(next_start(0, 0, 0), 0);
}
