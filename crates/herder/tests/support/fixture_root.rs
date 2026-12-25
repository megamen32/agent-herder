//! The folder of one release-bridge fixture.
use std::{
    path::PathBuf,
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

/// Pure: the folder name of one fixture. The clock alone is not unique: two tests running in parallel can read the
/// same nanosecond, so the number of the fixture in this process is part of the name.
fn name(pid: u32, nanos: u128, fixture: u64) -> String {
    format!("herder-release-bridge-{pid}-{nanos}-{fixture}")
}

/// Edge: a path nobody else has, from the process, the clock and a counter.
pub fn fresh() -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos();
    std::env::temp_dir().join(name(std::process::id(), nanos, NEXT.fetch_add(1, Ordering::Relaxed)))
}

#[test]
fn fixtures_made_in_the_same_nanosecond_get_different_folders() {
    assert_ne!(name(7, 1_798_160_000_000_000_000, 0), name(7, 1_798_160_000_000_000_000, 1));
}
