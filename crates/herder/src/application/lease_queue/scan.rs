//! Which resources a periodic scan has to open at all.
//!
//! A resource keeps its files after the last release, so a node collects
//! thousands of empty ones. Every write replaces a file by rename, which
//! changes the directory's mtime: while that stands still, so does the list.
use super::storage::{unused, resources};
use std::{
    path::Path,
    time::{Duration, Instant, SystemTime},
};

/// A foreign writer may append in place; look at every file this often anyway.
const RELIST: Duration = Duration::from_secs(30);
/// A directory changed this recently can change again within one clock tick.
const SETTLED: Duration = Duration::from_secs(1);

struct Listed {
    changed: SystemTime,
    at: Instant,
    live: Vec<String>,
}

#[derive(Default)]
pub struct LiveScan(Option<Listed>);

fn reusable(listed: SystemTime, age: Duration, changed: SystemTime) -> bool {
    listed == changed && age < RELIST
}

fn settled(changed: SystemTime, now: SystemTime) -> bool {
    now.duration_since(changed).is_ok_and(|age| age > SETTLED)
}

impl LiveScan {
    /// The resources with a holder or a queue.
    pub fn resources(&mut self, dir: &Path) -> std::io::Result<Vec<String>> {
        let changed = std::fs::metadata(dir)?.modified()?;
        if let Some(listed) = &self.0
            && reusable(listed.changed, listed.at.elapsed(), changed)
        {
            return Ok(listed.live.clone());
        }
        let live: Vec<String> = resources(dir)?.into_iter().filter(|resource| !unused(dir, resource)).collect();
        self.0 = settled(changed, SystemTime::now()).then(|| Listed { changed, at: Instant::now(), live: live.clone() });
        Ok(live)
    }
}

#[cfg(test)]
mod tests {
    use super::super::*;
    use super::*;

    fn acquire(dir: &Path, resource: &str, session: &str) {
        let entry = Entry::new(session.into(), format!("q-{resource}-{session}"), 600, 1);
        apply(dir, resource, Operation::Acquire(entry), 1);
    }

    /// Production keeps thousands of resources nobody holds any more.
    #[test]
    fn a_scan_skips_resources_without_holder_and_queue() {
        let dir = tempfile::tempdir().unwrap();
        for n in 0..50 {
            acquire(dir.path(), &format!("done/{n}"), "s");
            apply(dir.path(), &format!("done/{n}"), Operation::Release("s".into()), 1);
        }
        let mut scan = LiveScan::default();
        assert!(scan.resources(dir.path()).unwrap().is_empty());
        acquire(dir.path(), "held", "s");
        acquire(dir.path(), "done/3", "a");
        let mut live = scan.resources(dir.path()).unwrap();
        live.sort();
        assert_eq!(live, ["done/3", "held"]);
        apply(dir.path(), "held", Operation::Release("s".into()), 1);
        assert_eq!(scan.resources(dir.path()).unwrap(), ["done/3"]);
    }

    #[test]
    fn a_list_is_reused_only_while_the_directory_stands_still() {
        let at = |secs| SystemTime::UNIX_EPOCH + Duration::from_secs(secs);
        assert!(reusable(at(5), Duration::from_secs(29), at(5)));
        assert!(!reusable(at(5), Duration::from_secs(29), at(6)));
        assert!(!reusable(at(5), RELIST, at(5)));
        assert!(settled(at(5), at(7)));
        assert!(!settled(at(5), at(6)));
        assert!(!settled(at(5), at(4)));
    }

    #[test]
    fn tests_never_write_into_the_home_lease_directory() {
        if std::env::var_os("HERDER_LEASE_DIR").is_none() {
            assert!(!directory().starts_with(std::env::home_dir().unwrap()));
        }
    }
}
