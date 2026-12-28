//! The owners of one running process, growable at runtime. A reader takes one
//! snapshot and uses it for the whole request or pass; a push copies the list,
//! so snapshots already taken never change and existing indexes never move.
use std::sync::{Arc, RwLock, Weak};

pub(crate) struct Roster<T> {
    owners: RwLock<Arc<Vec<Arc<T>>>>,
}

impl<T> Roster<T> {
    pub(crate) fn new(owners: Vec<T>) -> Self {
        Self {
            owners: RwLock::new(Arc::new(owners.into_iter().map(Arc::new).collect())),
        }
    }

    pub(crate) fn owners(&self) -> Arc<Vec<Arc<T>>> {
        // A poisoned lock still holds a complete list: only pushes write it, and they replace it whole.
        self.owners
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    pub(crate) fn len(&self) -> usize {
        self.owners().len()
    }

    /// Puts `owner` in the seat at `index`, copying the list as `push` does.
    /// An index past the end changes nothing.
    pub(crate) fn replace_at(&self, index: usize, owner: T) {
        let mut guard = self
            .owners
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        if index >= guard.len() {
            return;
        }
        let mut next: Vec<Arc<T>> = guard.iter().cloned().collect();
        next[index] = Arc::new(owner);
        *guard = Arc::new(next);
    }

    /// Appends one owner after the existing ones. Callers check admission first.
    pub(crate) fn push(&self, owner: T) {
        let mut guard = self
            .owners
            .write()
            .unwrap_or_else(|poison| poison.into_inner());
        let mut next = Vec::with_capacity(guard.len() + 1);
        next.extend(guard.iter().cloned());
        next.push(Arc::new(owner));
        *guard = Arc::new(next);
    }
}

/// One snapshot of the owners behind a background loop. None once the process
/// has dropped its roster, which is the loop's signal to stop.
pub(crate) fn snapshot<T>(roster: &Weak<Roster<T>>) -> Option<Arc<Vec<Arc<T>>>> {
    roster.upgrade().map(|roster| roster.owners())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_appends_and_keeps_earlier_indexes_and_snapshots() {
        let roster = Roster::new(vec!["a", "b"]);
        let before = roster.owners();
        roster.push("c");
        let after = roster.owners();
        assert_eq!(before.iter().map(|v| **v).collect::<Vec<_>>(), ["a", "b"]);
        assert_eq!(after.iter().map(|v| **v).collect::<Vec<_>>(), ["a", "b", "c"]);
        assert_eq!(roster.len(), 3);
    }

    #[test]
    fn empty_roster_grows_from_nothing() {
        let roster: Roster<u8> = Roster::new(Vec::new());
        assert_eq!(roster.len(), 0);
        roster.push(7);
        assert_eq!(*roster.owners()[0], 7);
    }
}
