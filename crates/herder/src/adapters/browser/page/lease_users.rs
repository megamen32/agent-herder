//! How many connections of this runner use the lease of one tab. Since bezbrowser 0.8.4 a second claim by the same holder
//! extends the SAME lease (same id, same fence), so parallel operations share it: the one that finishes first must not
//! release what another (a send, a read, a hold) still uses. A user is counted from its claim until its connection is dropped;
//! a connection that is never closed leaves the lease to expire (never an early release).
use std::{collections::HashMap, sync::Mutex};

static USERS: Mutex<Option<HashMap<(String, u64), usize>>> = Mutex::new(None);

fn change(key: &(String, u64), up: bool) -> usize {
    let mut users = USERS.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
    let map = users.get_or_insert_with(HashMap::new);
    let count = map.entry(key.clone()).or_insert(0);
    *count = if up { *count + 1 } else { count.saturating_sub(1) };
    let now = *count;
    if now == 0 {
        map.remove(key);
    }
    now
}

fn count(key: &(String, u64)) -> usize {
    USERS.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).as_ref().and_then(|map| map.get(key).copied()).unwrap_or(0)
}

/// The key of a tab's users. The fakes of parallel tests share browser and tab ids but not tabs, so a test build
/// also keys by the test's own thread: otherwise one test looks like a second user of another test's lease.
fn key(browser: &str, tab: u64) -> (String, u64) {
    if cfg!(test) {
        return (format!("{browser}@{:?}", std::thread::current().id()), tab);
    }
    (browser.to_owned(), tab)
}

/// One counted user of a tab's lease; dropping it ends the use.
pub(crate) struct LeaseUser(Option<(String, u64)>);

impl LeaseUser {
    pub(super) fn join(browser: &str, tab: u64) -> Self {
        let key = key(browser, tab);
        change(&key, true);
        Self(Some(key))
    }

    /// A lease copy that is not a user (the hold keeps its own copy to renew and release).
    pub(super) fn none() -> Self {
        Self(None)
    }

    /// Whether another connection of the runner uses the same lease now.
    pub(super) fn shared(&self) -> bool {
        self.0.as_ref().is_some_and(|key| count(key) > 1)
    }
}

impl Drop for LeaseUser {
    fn drop(&mut self) {
        if let Some(key) = &self.0 {
            change(key, false);
        }
    }
}

/// Whether any connection of the runner uses the lease of this tab now.
pub(super) fn active(browser: &str, tab: u64) -> bool {
    count(&key(browser, tab)) > 0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_last_user_of_a_lease_is_the_one_that_may_release_it() {
        let first = LeaseUser::join("browser-users", 1);
        assert!(!first.shared(), "alone");
        let second = LeaseUser::join("browser-users", 1);
        assert!(first.shared() && second.shared());
        assert!(active("browser-users", 1));
        drop(second);
        assert!(!first.shared(), "the other one is gone");
        let other_tab = LeaseUser::join("browser-users", 2);
        assert!(!first.shared() && !other_tab.shared(), "another tab does not count");
        drop(first);
        drop(other_tab);
        assert!(!active("browser-users", 1) && !active("browser-users", 2));
        assert!(!LeaseUser::none().shared());
    }

    #[test]
    fn parallel_tests_with_the_same_ids_are_not_users_of_one_lease() {
        let mine = LeaseUser::join("browser-parallel", 9);
        std::thread::spawn(|| {
            let other = LeaseUser::join("browser-parallel", 9);
            assert!(!other.shared());
        }).join().unwrap();
        assert!(!mine.shared() && active("browser-parallel", 9));
    }
}
