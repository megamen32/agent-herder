//! Names for the temporary folders and files of test fixtures.
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// Pure: the name of one fixture. The clock alone is not unique: two tests running in parallel can read the same
/// nanosecond, so the number of the fixture in this process is part of the name.
fn name(prefix: &str, pid: u32, nanos: u128, fixture: u64) -> String {
    format!("{prefix}-{pid}-{nanos}-{fixture}")
}

/// Edge: a name nobody else has, from the process, the clock and a counter.
pub fn unique(prefix: &str) -> String {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    name(prefix, std::process::id(), nanos, NEXT.fetch_add(1, Ordering::Relaxed))
}

/// Edge: a path in the temporary folder that nobody else has.
#[allow(dead_code)]
pub fn fresh(prefix: &str) -> PathBuf {
    std::env::temp_dir().join(unique(prefix))
}

#[test]
fn fixtures_made_in_the_same_nanosecond_get_different_names() {
    assert_ne!(name("herder", 7, 1_798_160_000_000_000_000, 0), name("herder", 7, 1_798_160_000_000_000_000, 1));
}
